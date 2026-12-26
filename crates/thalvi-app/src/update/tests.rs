//! Tests for the update driver, run against the repo's fakes under a paused clock.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use super::*;

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn v(text: &str) -> Version {
    Version::parse(text).unwrap()
}

/// What a fake feed answers to one check.
enum Answer {
    None,
    Offer(&'static str),
    Fail(Cause, &'static str),
    /// Never answers.
    Hang,
}

/// What a fake download does.
enum Fetch {
    Bytes(&'static [u8]),
    Fail(Cause, &'static str),
    Hang,
}

#[derive(Default)]
struct Script {
    answers: VecDeque<Answer>,
    fetches: VecDeque<Fetch>,
    installs: Vec<(String, Vec<u8>)>,
    install_error: Option<&'static str>,
    unsupported: Option<&'static str>,
    checks: usize,
    downloads: usize,
    asked: Vec<UpdateChannel>,
    running: usize,
    most_running: usize,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<Script>>);

impl Fake {
    fn script(&self) -> std::sync::MutexGuard<'_, Script> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct Overlap<'a>(&'a Fake);

impl<'a> Overlap<'a> {
    fn new(fake: &'a Fake) -> Self {
        let mut script = fake.script();
        script.running += 1;
        script.most_running = script.most_running.max(script.running);
        drop(script);
        Self(fake)
    }
}

impl Drop for Overlap<'_> {
    fn drop(&mut self) {
        self.0.script().running -= 1;
    }
}

impl Source for Fake {
    type Package = ();

    fn unsupported(&self) -> Option<String> {
        self.script().unsupported.map(str::to_owned)
    }

    async fn check(&self, channel: UpdateChannel) -> Result<Option<Found<()>>, UpdateError> {
        let _overlap = Overlap::new(self);
        let answer = {
            let mut script = self.script();
            script.checks += 1;
            script.asked.push(channel);
            script.answers.pop_front().unwrap_or(Answer::None)
        };
        // A real request takes time, during which other requests arrive.
        tokio::time::sleep(Duration::from_secs(1)).await;
        match answer {
            Answer::None => Ok(None),
            Answer::Offer(version) => Ok(Some(Found {
                version: v(version),
                notes: Some(
                    "https://github.com/NotPellew/Thalvi/releases/tag/desktop-v9".to_owned(),
                ),
                package: (),
            })),
            Answer::Fail(cause, message) => Err(UpdateError {
                cause,
                message: message.to_owned(),
            }),
            Answer::Hang => std::future::pending().await,
        }
    }

    async fn download(
        &self,
        _: &Found<()>,
        progress: &(dyn Fn(Progress) + Send + Sync),
    ) -> Result<Vec<u8>, UpdateError> {
        let fetch = {
            let mut script = self.script();
            script.downloads += 1;
            script
                .fetches
                .pop_front()
                .unwrap_or(Fetch::Bytes(b"package"))
        };
        tokio::time::sleep(Duration::from_secs(1)).await;
        match fetch {
            Fetch::Bytes(bytes) => {
                // A server may announce a length of zero; that shows no percentage.
                progress(Progress {
                    done: 0,
                    total: Some(0),
                });
                for done in [0, 50, 100] {
                    progress(Progress {
                        done,
                        total: Some(100),
                    });
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                Ok(bytes.to_vec())
            }
            Fetch::Fail(cause, message) => Err(UpdateError {
                cause,
                message: message.to_owned(),
            }),
            Fetch::Hang => std::future::pending().await,
        }
    }

    fn install(&self, found: &Found<()>, bytes: &[u8]) -> Result<(), UpdateError> {
        let mut script = self.script();
        script
            .installs
            .push((found.version.to_string(), bytes.to_vec()));
        match script.install_error {
            Some(message) => Err(UpdateError {
                cause: Cause::Install,
                message: message.to_owned(),
            }),
            None => Ok(()),
        }
    }
}

#[derive(Default)]
struct HostLog {
    stops: VecDeque<Stop>,
    asked: Vec<(String, String)>,
    relaunches: Vec<Option<String>>,
}

#[derive(Clone, Default)]
struct FakeHost(Arc<Mutex<HostLog>>);

impl FakeHost {
    fn log(&self) -> std::sync::MutexGuard<'_, HostLog> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Restarter for FakeHost {
    fn stop_if_idle(&self, from: &Version, to: &Version) -> impl Future<Output = Stop> + Send {
        let stop = {
            let mut log = self.log();
            log.asked.push((from.to_string(), to.to_string()));
            log.stops.pop_front().unwrap_or(Stop::Busy)
        };
        std::future::ready(stop)
    }

    fn relaunch(&self, failure: Option<&str>) {
        self.log().relaunches.push(failure.map(str::to_owned));
    }
}

/// A driver running under the paused clock, with the handles a test reads and steers.
struct Rig {
    updates: Updates,
    fake: Fake,
    host: FakeHost,
    channel: Arc<Mutex<UpdateChannel>>,
    usable: Arc<tokio::sync::Notify>,
    task: tokio::task::JoinHandle<()>,
    metrics: std::path::PathBuf,
}

impl Rig {
    fn start(running: &str) -> Self {
        Self::start_with(running, Snapshot::start(None), UpdateChannel::Stable)
    }

    fn start_with(running: &str, start: Snapshot, channel: UpdateChannel) -> Self {
        let (updates, inbox) = channel_pair(start);
        let fake = Fake::default();
        let host = FakeHost::default();
        let channel = Arc::new(Mutex::new(channel));
        let usable = Arc::new(tokio::sync::Notify::new());
        let metrics = std::env::temp_dir().join(format!(
            "thalvi-update-metrics-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&metrics);
        let recorder = Recorder::in_dir(
            thalvi_desktop::metrics::RecordKinds {
                metrics: true,
                ..Default::default()
            },
            &metrics,
        )
        .unwrap();
        let config = {
            let channel = Arc::clone(&channel);
            move || {
                let name = channel
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .name();
                DesktopConfig::from_json_str(&format!(
                    r#"{{"update_channel": "{name}", "recordings": {{"metrics": true}}}}"#
                ))
                .unwrap()
            }
        };
        let task = tokio::spawn(drive(
            inbox,
            fake.clone(),
            host.clone(),
            config,
            v(running),
            Some(recorder),
            {
                let usable = Arc::clone(&usable);
                async move { usable.notified().await }
            },
        ));
        Self {
            updates,
            fake,
            host,
            channel,
            usable,
            task,
            metrics,
        }
    }

    fn usable(&self) {
        self.usable.notify_one();
    }

    fn use_channel(&self, channel: UpdateChannel) {
        *self.channel.lock().unwrap_or_else(PoisonError::into_inner) = channel;
        self.updates.config_changed();
    }

    /// Lets the driver run for `seconds` of the paused clock.
    async fn pass(seconds: u64) {
        tokio::time::sleep(Duration::from_secs(seconds)).await;
    }

    fn phase(&self) -> Phase {
        self.updates.snapshot().phase
    }

    /// Waits until the update is in a phase `wanted` accepts, or fails after a virtual week.
    async fn until(&self, wanted: impl Fn(&Phase) -> bool) {
        let mut changes = self.updates.changes();
        tokio::time::timeout(
            Duration::from_hours(168),
            changes.wait_for(|snapshot| wanted(&snapshot.phase)),
        )
        .await
        .expect("the update never reached that phase")
        .unwrap();
    }

    fn metric_lines(&self) -> Vec<serde_json::Value> {
        std::fs::read_to_string(self.metrics.join("metrics.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_dir_all(&self.metrics);
    }
}

fn channel_pair(start: Snapshot) -> (Updates, Inbox) {
    channel(start)
}

#[tokio::test(start_paused = true)]
async fn the_first_check_follows_the_app_being_usable_and_later_ones_come_once_a_day() {
    let rig = Rig::start("0.1.0");
    Rig::pass(3600).await;
    assert_eq!(
        rig.fake.script().checks,
        0,
        "nothing runs before the app is usable"
    );
    assert_eq!(rig.phase(), Phase::Idle);

    rig.usable();
    Rig::pass(9).await;
    assert_eq!(
        rig.fake.script().checks,
        0,
        "the check waits a moment after that"
    );
    Rig::pass(3).await;
    assert_eq!(rig.fake.script().checks, 1);
    assert_eq!(rig.phase(), Phase::UpToDate);

    Rig::pass(CHECK_EVERY.as_secs() - 100).await;
    assert_eq!(rig.fake.script().checks, 1, "not before a day has passed");
    Rig::pass(200).await;
    assert_eq!(rig.fake.script().checks, 2);
    Rig::pass(CHECK_EVERY.as_secs()).await;
    assert_eq!(rig.fake.script().checks, 3);
}

#[tokio::test(start_paused = true)]
async fn a_failed_check_is_not_retried_before_the_next_one_is_due_but_the_button_retries() {
    let rig = Rig::start("0.1.0");
    rig.fake
        .script()
        .answers
        .extend([Answer::Fail(Cause::Network, "No connection."), Answer::None]);
    rig.usable();
    Rig::pass(60).await;
    assert_eq!(
        rig.phase(),
        Phase::Failed {
            message: "No connection.".to_owned()
        },
        "a failed check does not look like being up to date"
    );
    Rig::pass(CHECK_EVERY.as_secs() / 2).await;
    assert_eq!(rig.fake.script().checks, 1, "no retry storm");

    rig.updates.check_now();
    Rig::pass(5).await;
    assert_eq!(rig.fake.script().checks, 2);
    assert_eq!(rig.phase(), Phase::UpToDate);
}

#[tokio::test(start_paused = true)]
async fn requests_during_a_check_join_it() {
    let rig = Rig::start("0.1.0");
    rig.usable();
    rig.until(|phase| *phase == Phase::Checking).await;
    for _ in 0..3 {
        rig.updates.check_now();
    }
    rig.until(|phase| *phase == Phase::UpToDate).await;
    Rig::pass(60).await;
    let script = rig.fake.script();
    assert_eq!((script.checks, script.most_running), (1, 1));
}

#[tokio::test(start_paused = true)]
async fn a_check_or_download_that_never_answers_fails_in_plain_words_and_leaves_the_app_working() {
    let rig = Rig::start("0.1.0");
    let started = Instant::now();
    rig.fake.script().answers.push_back(Answer::Hang);
    rig.updates.check_now();
    rig.until(|phase| matches!(phase, Phase::Failed { .. }))
        .await;
    assert_eq!(
        started.elapsed(),
        CHECK_TIMEOUT,
        "the check is cut off at its limit"
    );
    let Phase::Failed { message } = rig.phase() else {
        panic!("{:?}", rig.phase());
    };
    assert!(
        message.starts_with("Checking for updates took too long."),
        "{message}"
    );

    rig.fake.script().answers.push_back(Answer::Offer("0.2.0"));
    rig.fake.script().fetches.push_back(Fetch::Hang);
    rig.updates.check_now();
    rig.until(|phase| matches!(phase, Phase::Downloading { .. }))
        .await;
    let started = Instant::now();
    rig.until(|phase| matches!(phase, Phase::Failed { .. }))
        .await;
    assert_eq!(
        started.elapsed(),
        DOWNLOAD_TIMEOUT,
        "the download is cut off at its limit"
    );
    let Phase::Failed { message } = rig.phase() else {
        panic!("{:?}", rig.phase());
    };
    assert!(
        message.starts_with("Downloading the update took too long."),
        "{message}"
    );
    assert_eq!(rig.fake.script().installs.len(), 0);
    assert!(
        rig.host.log().asked.is_empty(),
        "the engine was never touched"
    );
}

#[tokio::test(start_paused = true)]
async fn a_download_reports_its_progress_and_then_waits_for_an_idle_moment() {
    let rig = Rig::start("0.1.0");
    rig.fake.script().answers.push_back(Answer::Offer("0.2.0"));
    let mut seen = rig.updates.changes();
    rig.updates.check_now();
    let mut phases = Vec::new();
    for _ in 0..40 {
        phases.push(seen.borrow_and_update().phase.clone());
        if tokio::time::timeout(Duration::from_secs(10), seen.changed())
            .await
            .is_err()
        {
            break;
        }
    }
    phases.dedup();
    let downloading = |percent| Phase::Downloading {
        version: "0.2.0".to_owned(),
        percent,
    };
    assert_eq!(
        phases,
        [
            Phase::Idle,
            Phase::Checking,
            downloading(None),
            downloading(Some(0)),
            downloading(Some(50)),
            downloading(Some(100)),
            Phase::Ready {
                version: "0.2.0".to_owned()
            },
        ]
    );
    let snapshot = rig.updates.snapshot();
    assert_eq!(
        snapshot.notes.as_deref(),
        Some("https://github.com/NotPellew/Thalvi/releases/tag/desktop-v9")
    );
}

#[tokio::test(start_paused = true)]
async fn the_feed_is_checked_where_it_enters_and_only_a_newer_allowed_version_is_fetched() {
    // (channel, running, offered, phase after, fetched)
    let cases: [(UpdateChannel, &str, &str, &str, bool); 7] = [
        (UpdateChannel::Stable, "0.1.0", "0.2.0", "ready", true),
        (UpdateChannel::Stable, "0.1.0", "0.1.0", "up to date", false),
        (UpdateChannel::Stable, "0.2.0", "0.1.9", "up to date", false),
        (
            UpdateChannel::Stable,
            "0.1.0",
            "0.2.0-dev.3",
            "failed",
            false,
        ),
        (
            UpdateChannel::Stable,
            "0.2.0-dev.3",
            "0.1.9",
            "up to date",
            false,
        ),
        (
            UpdateChannel::Development,
            "0.1.0",
            "0.2.0-dev.3",
            "ready",
            true,
        ),
        (
            UpdateChannel::Development,
            "0.2.0-dev.3",
            "0.2.0-dev.2",
            "up to date",
            false,
        ),
    ];
    for (channel, running, offered, after, fetched) in cases {
        let rig = Rig::start_with(running, Snapshot::start(None), channel);
        rig.fake.script().answers.push_back(Answer::Offer(offered));
        rig.updates.check_now();
        Rig::pass(30).await;
        let label = match rig.phase() {
            Phase::Ready { .. } => "ready",
            Phase::UpToDate => "up to date",
            Phase::Failed { .. } => "failed",
            other => panic!("{other:?}"),
        };
        let case = format!("{channel:?} on {running} offered {offered}");
        assert_eq!(label, after, "{case}");
        assert_eq!(rig.fake.script().downloads == 1, fetched, "{case}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_feed_that_is_unusable_or_has_no_package_for_this_computer_is_a_failure() {
    let rig = Rig::start("0.1.0");
    for message in [
        "The update information was not valid.",
        "The latest release has no package for this computer.",
    ] {
        rig.fake
            .script()
            .answers
            .push_back(Answer::Fail(Cause::Feed, message));
        rig.updates.check_now();
        Rig::pass(5).await;
        assert_eq!(
            rig.phase(),
            Phase::Failed {
                message: message.to_owned()
            }
        );
    }
    assert_eq!(rig.fake.script().downloads, 0);
}

#[tokio::test(start_paused = true)]
async fn a_signature_that_does_not_verify_installs_nothing_and_says_so() {
    let rig = Rig::start("0.1.0");
    rig.fake.script().answers.push_back(Answer::Offer("0.2.0"));
    rig.fake.script().fetches.push_back(Fetch::Fail(
        Cause::Signature,
        "The update failed its signature check.",
    ));
    rig.host.log().stops.push_back(Stop::Stopped);
    rig.updates.check_now();
    Rig::pass(30).await;
    assert_eq!(
        rig.phase(),
        Phase::Failed {
            message: "The update failed its signature check.".to_owned()
        }
    );
    rig.updates.quiet();
    Rig::pass(120).await;
    assert_eq!(rig.fake.script().installs.len(), 0);
    assert!(
        rig.host.log().asked.is_empty(),
        "the engine was never asked to stop"
    );
    assert_eq!(rig.host.log().relaunches.len(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_ready_update_waits_while_busy_and_installs_at_the_next_idle_moment() {
    let rig = Rig::start("0.1.0");
    rig.fake.script().answers.push_back(Answer::Offer("0.2.0"));
    rig.fake
        .script()
        .fetches
        .push_back(Fetch::Bytes(b"signed package"));
    rig.host
        .log()
        .stops
        .extend([Stop::Busy, Stop::Busy, Stop::Busy, Stop::Stopped]);
    rig.updates.check_now();
    Rig::pass(10).await;
    let ready = Phase::Ready {
        version: "0.2.0".to_owned(),
    };
    assert_eq!(rig.phase(), ready);
    assert_eq!(
        rig.host.log().asked.len(),
        1,
        "asked once when the download ended"
    );
    assert!(
        rig.fake.script().installs.is_empty(),
        "busy: nothing installs"
    );

    rig.updates.quiet();
    Rig::pass(1).await;
    assert_eq!(rig.host.log().asked.len(), 2);
    assert_eq!(rig.fake.script().installs.len(), 0, "still busy");

    rig.updates.config_changed();
    Rig::pass(5).await;
    assert_eq!(
        rig.host.log().asked.len(),
        2,
        "the same channel asks nothing"
    );
    rig.updates.check_now();
    Rig::pass(5).await;
    assert_eq!(rig.phase(), ready);
    assert_eq!(
        rig.host.log().asked.len(),
        3,
        "a manual check asks the engine"
    );
    let fetched = {
        let script = rig.fake.script();
        (script.checks, script.downloads)
    };
    assert_eq!(fetched, (1, 1), "the waiting download is not fetched again");

    Rig::pass(INSTALL_RETRY.as_secs()).await;
    assert_eq!(
        rig.fake.script().installs,
        [("0.2.0".to_owned(), b"signed package".to_vec())]
    );
    assert_eq!(rig.host.log().relaunches, [None]);
    assert_eq!(
        rig.host.log().asked.last(),
        Some(&("0.1.0".to_owned(), "0.2.0".to_owned()))
    );
    assert!(rig.task.is_finished(), "the app is restarting");
}

#[tokio::test(start_paused = true)]
async fn an_installer_that_fails_restarts_the_old_version_with_the_reason() {
    let rig = Rig::start("0.1.0");
    rig.fake.script().answers.push_back(Answer::Offer("0.2.0"));
    rig.fake.script().install_error = Some("Thalvi cannot write to the folder.");
    rig.host.log().stops.push_back(Stop::Stopped);
    rig.updates.check_now();
    Rig::pass(10).await;
    assert_eq!(
        rig.host.log().relaunches,
        [Some("Thalvi cannot write to the folder.".to_owned())]
    );
}

/// A start after a failed install: the marker says what happened, and the driver must not
/// fetch that version again on its own.
fn restart_after_failed_install(error: &str) -> (Rig, String) {
    let arrival = Arrival::NotApplied {
        wanted: "0.2.0".to_owned(),
        still: "0.1.0".to_owned(),
        error: Some(error.to_owned()),
    };
    let message = not_applied("0.2.0", "0.1.0", Some(error));
    let rig = Rig::start_with(
        "0.1.0",
        Snapshot::start(Some(arrival)),
        UpdateChannel::Stable,
    );
    (rig, message)
}

#[tokio::test(start_paused = true)]
async fn a_failed_install_is_not_fetched_again_by_an_automatic_check() {
    let (rig, message) = restart_after_failed_install("No space left on device.");
    assert_eq!(
        rig.phase(),
        Phase::Failed {
            message: message.clone()
        },
        "the start shows the failure"
    );
    rig.fake
        .script()
        .answers
        .extend([Answer::Offer("0.2.0"), Answer::Offer("0.2.0")]);
    rig.usable();
    // The first automatic check comes shortly after the app is usable; later ones daily.
    Rig::pass(FIRST_CHECK_AFTER.as_secs() + 30).await;
    Rig::pass(CHECK_EVERY.as_secs()).await;
    let script = rig.fake.script();
    assert_eq!(script.checks, 2, "the feed was asked");
    assert_eq!(
        script.downloads, 0,
        "the version that failed to install is not downloaded again"
    );
    assert!(script.installs.is_empty(), "nothing is installed");
    assert!(
        rig.host.log().asked.is_empty(),
        "the engine was never asked to stop"
    );
    assert_eq!(
        rig.phase(),
        Phase::Failed { message },
        "the failure stays visible"
    );
}

#[tokio::test(start_paused = true)]
async fn a_manual_check_retries_a_failed_install() {
    let (rig, _) = restart_after_failed_install("No space left on device.");
    rig.fake
        .script()
        .answers
        .extend([Answer::Offer("0.2.0"), Answer::Offer("0.2.0")]);
    rig.host.log().stops.push_back(Stop::Stopped);
    rig.usable();
    Rig::pass(FIRST_CHECK_AFTER.as_secs() + 30).await;
    assert_eq!(
        rig.fake.script().downloads,
        0,
        "the automatic check skipped the failed version"
    );

    rig.updates.check_now();
    Rig::pass(30).await;
    let script = rig.fake.script();
    assert_eq!(script.downloads, 1, "the manual check downloads it again");
    assert_eq!(
        script.installs,
        [("0.2.0".to_owned(), b"package".to_vec())],
        "and installs it"
    );
    assert_eq!(rig.host.log().relaunches, [None], "the install succeeded");
}

#[tokio::test(start_paused = true)]
async fn a_newer_version_supersedes_a_failed_install() {
    let (rig, _) = restart_after_failed_install("No space left on device.");
    rig.fake
        .script()
        .answers
        .extend([Answer::Offer("0.2.0"), Answer::Offer("0.3.0")]);
    rig.host.log().stops.push_back(Stop::Stopped);
    rig.usable();
    // The first automatic check offers the version that failed: skipped.
    Rig::pass(FIRST_CHECK_AFTER.as_secs() + 30).await;
    assert_eq!(
        rig.fake.script().downloads,
        0,
        "the failed version is not downloaded"
    );
    // A day later the feed offers a newer version: downloaded as usual.
    Rig::pass(CHECK_EVERY.as_secs()).await;
    let script = rig.fake.script();
    assert_eq!(
        script.downloads, 1,
        "a newer version is downloaded as usual"
    );
    assert_eq!(script.installs, [("0.3.0".to_owned(), b"package".to_vec())]);
    assert_eq!(rig.host.log().relaunches, [None]);
}

#[tokio::test(start_paused = true)]
async fn an_automatic_check_keeps_the_install_failure_visible() {
    // The feed first offers nothing newer, then a network error, then the failed version
    // again. Every automatic outcome keeps the install failure showing.
    let (rig, message) = restart_after_failed_install("No space left on device.");
    let failed = Phase::Failed {
        message: message.clone(),
    };
    rig.fake.script().answers.extend([
        Answer::None,
        Answer::Fail(Cause::Network, "Thalvi could not reach the update server."),
        Answer::Offer("0.2.0"),
    ]);
    rig.usable();
    Rig::pass(FIRST_CHECK_AFTER.as_secs() + 30).await;
    assert_eq!(
        rig.phase(),
        failed,
        "no offer keeps the install failure, not UpToDate"
    );
    Rig::pass(CHECK_EVERY.as_secs()).await;
    assert_eq!(
        rig.phase(),
        failed,
        "a network error keeps the install failure, not the error message"
    );
    Rig::pass(CHECK_EVERY.as_secs()).await;
    assert_eq!(rig.phase(), failed, "a skip keeps the install failure");
    assert_eq!(rig.fake.script().downloads, 0, "nothing is downloaded");
}

#[tokio::test(start_paused = true)]
async fn a_retry_during_an_automatic_check_that_skipped_still_retries() {
    // The user clicks Retry while the first automatic check is still asking the feed.
    // That check skips the failed version; the Retry must still run as a manual check.
    let (rig, _) = restart_after_failed_install("No space left on device.");
    rig.fake
        .script()
        .answers
        .extend([Answer::Offer("0.2.0"), Answer::Offer("0.2.0")]);
    rig.host.log().stops.push_back(Stop::Stopped);
    rig.usable();
    rig.until(|phase| *phase == Phase::Checking).await;
    rig.updates.check_now();
    Rig::pass(60).await;
    let script = rig.fake.script();
    assert_eq!(
        script.downloads, 1,
        "a Retry that arrives during an automatic check still retries the failed version"
    );
    assert_eq!(
        script.installs,
        [("0.2.0".to_owned(), b"package".to_vec())],
        "and installs it"
    );
}

#[tokio::test(start_paused = true)]
async fn a_feed_rollback_to_the_failed_version_stays_skipped() {
    // A newer version is offered but its download fails; the feed then rolls back to the
    // version whose install failed. That version must still be skipped.
    let (rig, _) = restart_after_failed_install("No space left on device.");
    rig.fake
        .script()
        .answers
        .extend([Answer::Offer("0.3.0"), Answer::Offer("0.2.0")]);
    rig.fake
        .script()
        .fetches
        .extend([Fetch::Fail(Cause::Network, "The download failed.")]);
    rig.usable();
    Rig::pass(FIRST_CHECK_AFTER.as_secs() + 30).await;
    assert_eq!(
        rig.fake.script().downloads,
        1,
        "the newer version was fetched (and the fetch failed)"
    );
    Rig::pass(CHECK_EVERY.as_secs()).await;
    let script = rig.fake.script();
    assert_eq!(
        script.downloads, 1,
        "a version whose install failed is not downloaded again even after a newer version was offered"
    );
    assert!(script.installs.is_empty(), "and it is not installed");
}

#[tokio::test(start_paused = true)]
async fn an_engine_that_cannot_prepare_a_restart_keeps_the_app_running_and_says_why() {
    let rig = Rig::start("0.1.0");
    rig.fake.script().answers.push_back(Answer::Offer("0.2.0"));
    rig.host.log().stops.push_back(Stop::Refused(
        "The restart note could not be saved.".to_owned(),
    ));
    rig.updates.check_now();
    Rig::pass(10).await;
    let Phase::Failed { message } = rig.phase() else {
        panic!("{:?}", rig.phase());
    };
    assert!(
        message.contains("The restart note could not be saved."),
        "{message}"
    );
    assert_eq!(rig.fake.script().installs.len(), 0);
    assert_eq!(rig.host.log().relaunches.len(), 0);
}

#[tokio::test(start_paused = true)]
async fn an_install_that_cannot_update_itself_says_so_without_asking_the_network() {
    // Both channels, and both reasons an install cannot update itself on either OS: not the
    // AppImage, and a test build of a pull request.
    for channel in [UpdateChannel::Stable, UpdateChannel::Development] {
        for reason in [
            "Run Thalvi as the AppImage to update it.",
            "Test build of PR #1020. It doesn't update itself.",
        ] {
            let rig = Rig::start_with("0.1.0", Snapshot::start(None), channel);
            rig.fake.script().unsupported = Some(reason);
            rig.usable();
            Rig::pass(30).await;
            rig.updates.check_now();
            Rig::pass(5).await;
            let case = format!("{channel:?} {reason}");
            assert_eq!(
                rig.phase(),
                Phase::Unsupported {
                    message: reason.to_owned()
                },
                "{case}"
            );
            let script = rig.fake.script();
            assert_eq!(script.checks, 0, "{case}");
            assert_eq!(script.downloads, 0, "{case}");
            assert!(script.installs.is_empty(), "{case}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_waiting_update_is_dropped_without_stopping_the_app_once_the_install_cannot_update() {
    let rig = Rig::start("0.1.0");
    rig.fake.script().answers.push_back(Answer::Offer("0.2.0"));
    rig.host.log().stops.extend([Stop::Busy, Stop::Stopped]);
    rig.updates.check_now();
    rig.until(|phase| matches!(phase, Phase::Ready { .. }))
        .await;
    Rig::pass(1).await;
    assert_eq!(rig.host.log().asked.len(), 1, "busy, so the update waits");

    rig.fake.script().unsupported = Some("The AppImage was moved.");
    rig.updates.quiet();
    Rig::pass(INSTALL_RETRY.as_secs() * 2).await;
    assert_eq!(
        rig.phase(),
        Phase::Unsupported {
            message: "The AppImage was moved.".to_owned()
        }
    );
    assert_eq!(rig.host.log().asked.len(), 1, "the app is not stopped");
    assert_eq!(rig.fake.script().installs.len(), 0);
    assert_eq!(rig.host.log().relaunches.len(), 0);
    assert!(!rig.task.is_finished(), "the app keeps running");
}

#[tokio::test(start_paused = true)]
async fn switching_channels_drops_a_waiting_update_of_the_other_one_and_checks_again() {
    let quiet = Rig::start_with("0.1.0", Snapshot::start(None), UpdateChannel::Development);
    quiet
        .fake
        .script()
        .answers
        .push_back(Answer::Offer("0.2.0-dev.3"));
    quiet.updates.check_now();
    Rig::pass(10).await;
    assert!(matches!(quiet.phase(), Phase::Ready { .. }));
    let asked = quiet.host.log().asked.len();
    *quiet.channel.lock().unwrap() = UpdateChannel::Stable;
    quiet.host.log().stops.push_back(Stop::Stopped);
    quiet.updates.quiet();
    Rig::pass(60).await;
    assert_eq!(
        quiet.host.log().asked.len(),
        asked,
        "an update of a deselected channel is not offered to the engine"
    );
    assert!(
        quiet.fake.script().installs.is_empty(),
        "nothing is installed"
    );

    let rig = Rig::start_with("0.1.0", Snapshot::start(None), UpdateChannel::Development);
    rig.fake
        .script()
        .answers
        .extend([Answer::Offer("0.2.0-dev.3"), Answer::None]);
    rig.updates.check_now();
    Rig::pass(10).await;
    assert!(matches!(rig.phase(), Phase::Ready { .. }));

    rig.use_channel(UpdateChannel::Stable);
    Rig::pass(10).await;
    assert_eq!(
        rig.fake.script().asked,
        [UpdateChannel::Development, UpdateChannel::Stable]
    );
    assert_eq!(rig.phase(), Phase::UpToDate);
    rig.host.log().stops.push_back(Stop::Stopped);
    rig.updates.quiet();
    Rig::pass(60).await;
    assert!(
        rig.fake.script().installs.is_empty(),
        "the development build is gone"
    );
}

#[tokio::test(start_paused = true)]
async fn each_step_records_its_latency_and_outcome_without_config_or_payloads() {
    let rig = Rig::start("0.1.0");
    rig.fake.script().answers.extend([
        Answer::Fail(Cause::Network, "Offline."),
        Answer::Offer("0.2.0"),
    ]);
    rig.updates.check_now();
    rig.until(|phase| matches!(phase, Phase::Failed { .. }))
        .await;
    rig.updates.check_now();
    rig.until(|phase| matches!(phase, Phase::Ready { .. }))
        .await;
    // The writer thread is real, so give it a moment of wall time.
    let lines = {
        let started = std::time::Instant::now();
        loop {
            let lines = rig.metric_lines();
            if lines.len() >= 3 || started.elapsed() > Duration::from_secs(5) {
                break lines;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let summary: Vec<_> = lines
        .iter()
        .map(|line| {
            (
                line["event"].as_str().unwrap().to_owned(),
                line["step"].as_str().unwrap().to_owned(),
                line["outcome"].as_str().unwrap().to_owned(),
                line["channel"].as_str().unwrap().to_owned(),
                line["version"].as_str().map(str::to_owned),
                line["duration_ms"].as_f64().is_some(),
            )
        })
        .collect();
    let step = |step: &str, outcome: &str, version: Option<&str>| {
        (
            "desktop_update".to_owned(),
            step.to_owned(),
            outcome.to_owned(),
            "stable".to_owned(),
            version.map(str::to_owned),
            true,
        )
    };
    assert_eq!(
        summary,
        [
            step("check", "network", None),
            step("check", "ok", Some("0.2.0")),
            step("download", "ok", Some("0.2.0")),
        ],
    );
    for line in lines {
        let mut keys: Vec<_> = line.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "channel",
                "current",
                "duration_ms",
                "event",
                "outcome",
                "step",
                "ts_ms",
                "version"
            ],
            "{line}"
        );
    }
}

#[test]
fn the_marker_is_read_once_and_a_broken_one_counts_as_none() {
    let dir = std::env::temp_dir().join(format!("thalvi-update-marker-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("update.json");
    for paused in [false, true] {
        let marker = Marker::new(&v("0.1.0"), &v("0.2.0"), paused);
        marker.write(&path).unwrap();
        assert_eq!(Marker::take(&path), Some(marker), "paused {paused}");
        assert_eq!(Marker::take(&path), None, "paused {paused}: read once");
    }
    std::fs::write(&path, "{ not json").unwrap();
    assert_eq!(Marker::take(&path), None);
    assert!(!path.exists(), "a broken marker does not come back");

    let marker = Marker::new(&v("0.1.0"), &v("0.2.0"), true);
    marker.write(&path).unwrap();
    Marker::failed(&path, "Access is denied.");
    assert_eq!(
        Marker::take(&path),
        Some(Marker {
            error: Some("Access is denied.".to_owned()),
            ..marker
        }),
        "the reason is added and the paused state stays"
    );
    Marker::failed(&path, "Nothing to add it to.");
    assert!(!path.exists(), "no marker is made from a reason alone");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(start_paused = true)]
async fn a_failed_install_is_remembered_by_every_start_until_another_version_runs() {
    let dir = std::env::temp_dir().join(format!("thalvi-update-failed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (marker, failed) = (dir.join(Marker::FILE), dir.join(FailedInstall::FILE));
    let store = Store::new(
        Some(dir.join("desktop.json")),
        crate::settings::fakes::FakeKeyring::default().keyring(),
    )
    .unwrap();
    let start = |running| Start::read(&store, &v(running)).snapshot;
    let error = "No space left on device.";
    let failure = Phase::Failed {
        message: not_applied("0.3.0", "0.1.0", Some(error)),
    };

    // A lower version (a change of channel or a withdrawn release), the failed one and a newer one.
    for installed in ["0.2.0", "0.3.0", "0.4.0"] {
        let mut downloads = Vec::new();
        for _ in 0..3 {
            let rig = Rig::start_with("0.1.0", start("0.1.0"), UpdateChannel::Stable);
            rig.fake.script().answers.push_back(Answer::Offer("0.3.0"));
            rig.fake.script().install_error = Some(error);
            rig.host.log().stops.push_back(Stop::Stopped);
            rig.usable();
            Rig::pass(120).await;
            downloads.push(rig.fake.script().downloads);
            // What the app leaves behind when it restarts after a failed install.
            if rig.host.log().relaunches == [Some(error.to_owned())] {
                Marker::new(&v("0.1.0"), &v("0.3.0"), false)
                    .write(&marker)
                    .unwrap();
                Marker::failed(&marker, error);
            } else {
                assert_eq!(rig.phase(), failure, "the failure stays visible");
            }
        }
        assert_eq!(downloads, [1, 0, 0], "only the first start downloads it");

        Marker::new(&v("0.1.0"), &v(installed), false)
            .write(&marker)
            .unwrap();
        let updated = start(installed);
        assert_eq!(updated.phase, Phase::Idle, "{installed}");
        assert_eq!(updated.notice, Some(format!("Updated to {installed}.")));
        assert_eq!(start(installed), Snapshot::start(None), "{installed}");
        assert!(!failed.exists(), "{installed}: the failure is forgotten");
    }

    std::fs::write(&failed, "{ not json").unwrap();
    assert_eq!(start("0.1.0"), Snapshot::start(None), "a broken file");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_install_step_is_counted_at_the_next_start_with_versions_and_channel_only() {
    let updated = Arrival::Updated {
        version: "0.2.0".to_owned(),
    };
    let kept = Arrival::NotApplied {
        wanted: "0.2.0".to_owned(),
        still: "0.1.0".to_owned(),
        error: Some("Access is denied.".to_owned()),
    };
    assert_eq!(
        updated.metric(UpdateChannel::Stable),
        (
            "ok",
            json!({"step": "install", "channel": "stable", "version": "0.2.0", "current": "0.2.0"})
        )
    );
    assert_eq!(
        kept.metric(UpdateChannel::Development),
        (
            "not_applied",
            json!({"step": "install", "channel": "development", "version": "0.2.0", "current": "0.1.0"})
        ),
        "the reason the installer gave is not a field"
    );
}

#[test]
fn a_start_after_an_update_says_what_became_of_it() {
    let marker = |error: Option<&str>| Marker {
        from: "0.1.0".to_owned(),
        to: "0.2.0".to_owned(),
        paused: true,
        at_ms: now_ms(),
        error: error.map(str::to_owned),
    };
    let (arrival, _) = marker(None).arrival(&v("0.2.0"));
    assert_eq!(
        arrival,
        Arrival::Updated {
            version: "0.2.0".to_owned()
        }
    );
    let snapshot = Snapshot::start(Some(arrival));
    assert_eq!(snapshot.notice.as_deref(), Some("Updated to 0.2.0."));
    assert_eq!(snapshot.phase, Phase::Idle);
    assert_eq!(snapshot.remark().as_deref(), Some("updated to 0.2.0"));

    let (arrival, _) = marker(Some("Access is denied.")).arrival(&v("0.1.0"));
    let Phase::Failed { message } = Snapshot::start(Some(arrival)).phase else {
        panic!("an update that did not happen is a failure");
    };
    assert_eq!(
        message,
        format!(
            "The update to 0.2.0 did not finish, so Thalvi is still 0.1.0. Access is denied. Install 0.2.0 from {RELEASES_PAGE}."
        )
    );
    assert_eq!(Snapshot::start(None).notice, None);
}

#[test]
fn the_tray_line_says_what_the_update_is_doing_and_what_a_click_does() {
    let at = |phase| Snapshot {
        phase,
        notes: None,
        notice: None,
        failed: None,
    };
    let version = || "0.2.0".to_owned();
    let cases = [
        (Phase::Idle, "Check for updates", TrayClick::Check),
        (Phase::UpToDate, "Check for updates", TrayClick::Check),
        (
            Phase::Checking,
            "Checking for updates…",
            TrayClick::Settings,
        ),
        (
            Phase::Downloading {
                version: version(),
                percent: Some(3),
            },
            "Downloading update 0.2.0…",
            TrayClick::Settings,
        ),
        (
            Phase::Ready { version: version() },
            "Update 0.2.0 ready — installs when Thalvi is idle",
            TrayClick::Settings,
        ),
        (
            Phase::Installing { version: version() },
            "Installing update 0.2.0…",
            TrayClick::Settings,
        ),
        (
            Phase::Failed {
                message: "x".to_owned(),
            },
            "Update failed — check again",
            TrayClick::Check,
        ),
        (
            Phase::Unsupported {
                message: "x".to_owned(),
            },
            "Updates: see Settings",
            TrayClick::Settings,
        ),
    ];
    for (phase, text, click) in cases {
        assert_eq!(
            at(phase.clone()).tray(),
            (text.to_owned(), click),
            "{phase:?}"
        );
    }
    let updated = Snapshot::start(Some(Arrival::Updated { version: version() }));
    assert_eq!(updated.tray().0, "Updated to 0.2.0.");
    assert_eq!(
        at(Phase::Ready { version: version() }).remark().as_deref(),
        Some("update 0.2.0 ready")
    );
}

#[test]
fn each_channel_has_its_own_feed() {
    assert_eq!(
        feed(UpdateChannel::Stable),
        "https://github.com/NotPellew/Thalvi/releases/latest/download/latest.json"
    );
    assert_eq!(
        feed(UpdateChannel::Development),
        "https://github.com/NotPellew/Thalvi/releases/download/desktop-dev/latest.json"
    );
}
