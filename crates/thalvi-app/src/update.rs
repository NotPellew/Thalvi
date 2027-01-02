//! Keeps the app on the user's update channel: checks in the background, downloads and verifies,
//! and installs only when the engine says Thalvi is idle.

use std::collections::VecDeque;
use std::future::Future;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::json;
use thalvi_desktop::config::{DesktopConfig, UpdateChannel};
use thalvi_desktop::host::WebUrl;
use thalvi_desktop::metrics::{Event, Recorder};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep_until, timeout};

use crate::printable::Printable;
use crate::settings::{Store, write_atomically};

#[cfg(not(feature = "update-fixture"))]
const STABLE_FEED: &str =
    "https://github.com/NotPellew/Thalvi/releases/latest/download/latest.json";
#[cfg(not(feature = "update-fixture"))]
const DEVELOPMENT_FEED: &str =
    "https://github.com/NotPellew/Thalvi/releases/download/desktop-dev/latest.json";

#[cfg(feature = "update-fixture")]
const STABLE_FEED: &str = env!("THALVI_UPDATE_FIXTURE_FEED");
#[cfg(feature = "update-fixture")]
const DEVELOPMENT_FEED: &str = STABLE_FEED;

/// Where to install Thalvi by hand when an update cannot be applied.
pub const RELEASES_PAGE: &str = "https://github.com/NotPellew/Thalvi/releases";

#[must_use]
pub const fn feed(channel: UpdateChannel) -> &'static str {
    match channel {
        UpdateChannel::Stable => STABLE_FEED,
        UpdateChannel::Development => DEVELOPMENT_FEED,
    }
}

/// After the app is usable, how long before the first automatic check.
const FIRST_CHECK_AFTER: Duration = Duration::from_secs(10);

/// The least time between automatic checks while the app runs.
const CHECK_EVERY: Duration = Duration::from_hours(24);

/// How long the update server may take to answer a check.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(20);

/// How long a whole download may take.
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_mins(20);

/// How often a downloaded update asks again whether Thalvi is idle, besides each time it becomes quiet.
const INSTALL_RETRY: Duration = Duration::from_secs(30);

/// Why an update step failed, which decides the outcome recorded in the metrics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    Timeout,
    Network,
    /// The feed's answer was unusable or named a version the channel must not install.
    Feed,
    /// The download did not match its signature.
    Signature,
    Install,
}

impl Cause {
    const fn name(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::Network => "network",
            Self::Feed => "feed",
            Self::Signature => "signature",
            Self::Install => "install",
        }
    }
}

/// An update step that failed, with the plain words the user is told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateError {
    pub cause: Cause,
    pub message: String,
}

impl UpdateError {
    fn timeout(what: &str) -> Self {
        Self {
            cause: Cause::Timeout,
            message: format!(
                "{what} took too long. Check your internet connection, then try again."
            ),
        }
    }
}

/// An update the feed offers, with whatever the source needs to download and install it.
pub struct Found<P> {
    pub version: Version,
    /// The release page the feed names.
    pub notes: Option<String>,
    pub package: P,
}

/// How much of a download has arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub done: u64,
    pub total: Option<u64>,
}

/// Where updates come from and how they are applied. The app's source is Tauri's updater; a fake
/// stands in for it in tests.
pub trait Source: Send + Sync + 'static {
    /// What a found update is carried as until it installs.
    type Package: Send + Sync + 'static;

    /// Why this install cannot update itself, in words that say what to do instead.
    fn unsupported(&self) -> Option<String>;

    /// The newest release `channel`'s feed offers for this computer, if the feed names one.
    fn check(
        &self,
        channel: UpdateChannel,
    ) -> impl Future<Output = Result<Option<Found<Self::Package>>, UpdateError>> + Send;

    /// Downloads the package and verifies its signature; nothing unverified is returned.
    fn download(
        &self,
        found: &Found<Self::Package>,
        progress: &(dyn Fn(Progress) + Send + Sync),
    ) -> impl Future<Output = Result<Vec<u8>, UpdateError>> + Send;

    /// Replaces the installed app with the verified `bytes`. On Windows the installer takes over
    /// and this does not return when it starts.
    ///
    /// # Errors
    /// Why the app could not be replaced; the installed version is then as it was.
    fn install(&self, found: &Found<Self::Package>, bytes: &[u8]) -> Result<(), UpdateError>;
}

/// What stopping the app for an update came to.
#[derive(Debug, PartialEq, Eq)]
pub enum Stop {
    /// The engine, the microphone and the recognizer are closed and the marker is written.
    Stopped,
    /// Something is in progress; nothing was stopped.
    Busy,
    /// Thalvi could not get ready to restart; nothing was stopped.
    Refused(String),
}

/// The app's side of an install: stopping when idle, and starting again.
pub trait Restarter: Send + Sync + 'static {
    /// Stops the engine, the microphone and the recognizer if Thalvi is idle, after saving what the
    /// next start needs. The engine decides, so a wake cannot slip in between the check and the stop.
    fn stop_if_idle(&self, from: &Version, to: &Version) -> impl Future<Output = Stop> + Send;

    /// Starts Thalvi again, as the new version or, when `failure` says why, as the old one.
    fn relaunch(&self, failure: Option<&str>);
}

/// What the update is doing, as the UI and the tray show it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(
    tag = "state",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Phase {
    /// No check has run yet.
    Idle,
    Checking,
    UpToDate,
    Downloading {
        version: String,
        percent: Option<u8>,
    },
    /// Downloaded and verified; installs once Thalvi is idle.
    Ready {
        version: String,
    },
    Installing {
        version: String,
    },
    /// The latest check, download or install failed; the installed version is as it was.
    Failed {
        message: String,
    },
    /// This install cannot update itself.
    Unsupported {
        message: String,
    },
}

/// A version whose install failed, with the message shown for it. Automatic checks skip the
/// version and keep the message visible; a manual check retries it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedInstall {
    version: String,
    /// The version that ran on instead. Once another one runs, the failure is over.
    still: String,
    message: String,
}

impl FailedInstall {
    /// The file name of the remembered failure, beside the config.
    const FILE: &str = "update-failed.json";

    fn write(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string(self).map_err(|error| error.to_string())?;
        write_atomically(path, &json)
            .map_err(|error| format!("{} could not be written: {error}", path.display()))
    }

    /// Reads the remembered failure, or removes it when a version other than the one it left
    /// running runs now.
    fn read(path: &Path, running: &Version) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let failed: Self = serde_json::from_str(&text).ok()?;
        if failed.still != running.to_string() {
            let _ = std::fs::remove_file(path);
            return None;
        }
        Some(failed)
    }
}

/// What a start learns from the files earlier versions left beside the config.
pub struct Start {
    pub snapshot: Snapshot,
    /// What the last update came to, and how long the restart took.
    pub arrival: Option<(Arrival, Duration)>,
    /// Listening was paused before the restart, and stays so.
    pub paused: bool,
}

impl Start {
    /// Takes the marker, and keeps a failed install for the starts after this one.
    #[must_use]
    pub fn read(store: &Store, running: &Version) -> Self {
        let marker = Marker::take(&store.sibling(Marker::FILE));
        let failed = store.sibling(FailedInstall::FILE);
        let arrival = marker.as_ref().map(|marker| marker.arrival(running));
        let mut snapshot = Snapshot::start(arrival.as_ref().map(|(arrival, _)| arrival.clone()));
        if let Some(install) = &snapshot.failed {
            if let Err(error) = install.write(&failed) {
                println!("{}", Printable(&error));
            }
        } else if let Some(install) = FailedInstall::read(&failed, running) {
            snapshot.phase = Phase::Failed {
                message: install.message.clone(),
            };
            snapshot.failed = Some(install);
        }
        Self {
            snapshot,
            arrival,
            paused: marker.is_some_and(|marker| marker.paused),
        }
    }
}

/// Everything the UI and the tray need to know.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub phase: Phase,
    /// The release page of the version being fetched or waiting.
    pub notes: Option<String>,
    /// What happened at this start, such as "Updated to 0.2.0".
    pub notice: Option<String>,
    /// Only the driver reads this; the UI never sees it.
    #[serde(skip)]
    failed: Option<FailedInstall>,
}

impl Snapshot {
    #[must_use]
    pub fn start(arrival: Option<Arrival>) -> Self {
        let (phase, notice, failed) = match arrival {
            None => (Phase::Idle, None, None),
            Some(Arrival::Updated { version }) => {
                (Phase::Idle, Some(format!("Updated to {version}.")), None)
            }
            Some(Arrival::NotApplied {
                wanted,
                still,
                error,
            }) => {
                let message = not_applied(&wanted, &still, error.as_deref());
                let failed = FailedInstall {
                    version: wanted,
                    still,
                    message: message.clone(),
                };
                (Phase::Failed { message }, None, Some(failed))
            }
        };
        Self {
            phase,
            notes: None,
            notice,
            failed,
        }
    }

    /// The tray's update line, and what a click on it does.
    #[must_use]
    pub fn tray(&self) -> (String, TrayClick) {
        match &self.phase {
            Phase::Idle | Phase::UpToDate => (
                self.notice
                    .clone()
                    .unwrap_or_else(|| "Check for updates".to_owned()),
                TrayClick::Check,
            ),
            Phase::Failed { .. } => ("Update failed — check again".to_owned(), TrayClick::Check),
            Phase::Checking => ("Checking for updates…".to_owned(), TrayClick::Settings),
            Phase::Downloading { version, .. } => (
                format!("Downloading update {version}…"),
                TrayClick::Settings,
            ),
            Phase::Ready { version } => (
                format!("Update {version} ready — installs when Thalvi is idle"),
                TrayClick::Settings,
            ),
            Phase::Installing { version } => {
                (format!("Installing update {version}…"), TrayClick::Settings)
            }
            Phase::Unsupported { .. } => ("Updates: see Settings".to_owned(), TrayClick::Settings),
        }
    }

    /// A short remark for the tray header and tooltip, only when there is news.
    #[must_use]
    pub fn remark(&self) -> Option<String> {
        match &self.phase {
            Phase::Ready { version } => Some(format!("update {version} ready")),
            Phase::Idle | Phase::UpToDate => self
                .notice
                .as_deref()
                .map(|notice| notice.trim_end_matches('.').to_lowercase()),
            _ => None,
        }
    }
}

/// What clicking the tray's update line does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayClick {
    Check,
    Settings,
}

fn not_applied(wanted: &str, still: &str, error: Option<&str>) -> String {
    let why = error.map_or_else(String::new, |error| format!(" {error}"));
    format!(
        "The update to {wanted} did not finish, so Thalvi is still {still}.{why} Install {wanted} from {RELEASES_PAGE}."
    )
}

/// What a request from the UI, the tray or the engine's status asks of the update driver.
#[derive(Debug, PartialEq, Eq)]
enum Request {
    /// A manual check from the UI or tray: retries a version whose install failed.
    CheckNow,
    /// The daily timer: skips a version whose install failed.
    AutoCheck,
    ConfigChanged,
    Quiet,
}

/// The app's handle on the update driver.
#[derive(Clone)]
pub struct Updates {
    requests: mpsc::UnboundedSender<Request>,
    snapshot: watch::Receiver<Snapshot>,
}

impl Updates {
    /// Checks now, or joins the check that is running.
    pub fn check_now(&self) {
        let _ = self.requests.send(Request::CheckNow);
    }

    /// The saved update channel may have changed.
    pub fn config_changed(&self) {
        let _ = self.requests.send(Request::ConfigChanged);
    }

    /// Thalvi looks idle: a downloaded update may install.
    pub fn quiet(&self) {
        let _ = self.requests.send(Request::Quiet);
    }

    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        self.snapshot.borrow().clone()
    }

    #[must_use]
    pub fn changes(&self) -> watch::Receiver<Snapshot> {
        self.snapshot.clone()
    }
}

/// The driver's side of [`Updates`].
pub struct Inbox {
    requests: mpsc::UnboundedReceiver<Request>,
    out: watch::Sender<Snapshot>,
}

#[must_use]
pub fn channel(start: Snapshot) -> (Updates, Inbox) {
    let (requests, inbox) = mpsc::unbounded_channel();
    let (out, snapshot) = watch::channel(start);
    (
        Updates { requests, snapshot },
        Inbox {
            requests: inbox,
            out,
        },
    )
}

/// An update that is downloaded, verified and waiting for Thalvi to be idle.
struct Pending<P> {
    found: Found<P>,
    bytes: Vec<u8>,
    channel: UpdateChannel,
}

struct Driver<S: Source, H, C> {
    source: S,
    host: H,
    config: C,
    current: Version,
    recorder: Option<Recorder>,
    out: watch::Sender<Snapshot>,
    pending: Option<Pending<S::Package>>,
    notes: Option<String>,
    /// The last cycle skipped the failed version instead of fetching it.
    skipped: bool,
}

/// Whether the loop goes on.
#[derive(PartialEq, Eq)]
enum Flow {
    Continue,
    /// The app is restarting.
    Done,
}

/// Whether `offered` is an update `channel` may install on `current`.
fn judge(
    current: &Version,
    channel: UpdateChannel,
    offered: &Version,
) -> Result<bool, UpdateError> {
    if channel == UpdateChannel::Stable && !offered.pre.is_empty() {
        return Err(UpdateError {
            cause: Cause::Feed,
            message: format!(
                "The Stable update feed offered {offered}, a development build, so Thalvi ignored it. Try again later."
            ),
        });
    }
    Ok(offered > current)
}

impl<S: Source, H: Restarter, C: Fn() -> DesktopConfig + Send + Sync> Driver<S, H, C> {
    fn show(&self, phase: Phase) {
        let notes = match phase {
            Phase::Downloading { .. } | Phase::Ready { .. } | Phase::Installing { .. } => {
                self.notes.clone()
            }
            _ => None,
        };
        self.out.send_modify(|snapshot| {
            snapshot.phase = phase;
            snapshot.notes = notes;
        });
    }

    fn fail(&self, error: UpdateError) {
        println!("{}", Printable(&error.message));
        self.show(Phase::Failed {
            message: error.message,
        });
    }

    fn record(
        &self,
        step: &str,
        outcome: &str,
        took: Option<Duration>,
        channel: UpdateChannel,
        version: Option<&Version>,
    ) {
        if let Some(recorder) = &self.recorder {
            recorder.set_kinds((self.config)().recordings);
            recorder.metric(
                Event::Update,
                outcome,
                took,
                json!({
                    "step": step,
                    "channel": channel.name(),
                    "version": version.map(ToString::to_string),
                    "current": self.current.to_string(),
                }),
            );
        }
    }

    /// Drops the waiting update and says why when this install cannot update itself.
    fn stop_unsupported(&mut self) -> bool {
        let Some(message) = self.source.unsupported() else {
            return false;
        };
        self.pending = None;
        self.show(Phase::Unsupported { message });
        true
    }

    /// Asks the feed for an update and downloads it; then offers it to the engine. A manual check
    /// retries a version whose install failed; an automatic one keeps the install failure visible.
    async fn cycle(&mut self, manual: bool) -> Flow {
        self.skipped = false;
        let failed = self.out.borrow().failed.clone().filter(|_| !manual);
        let channel = (self.config)().update_channel;
        if self.stop_unsupported() {
            return Flow::Continue;
        }
        if let Some(pending) = &self.pending {
            if pending.channel == channel {
                // What is downloaded and verified waits; asking the feed again would change nothing.
                self.show(Phase::Ready {
                    version: pending.found.version.to_string(),
                });
                return self.install_if_idle().await;
            }
            self.pending = None;
        }
        self.show(Phase::Checking);
        let started = Instant::now();
        let asked = timeout(CHECK_TIMEOUT, self.source.check(channel))
            .await
            .unwrap_or_else(|_| Err(UpdateError::timeout("Checking for updates")));
        let took = Some(started.elapsed());
        let found = match asked.and_then(|found| {
            found
                .map(|found| {
                    judge(&self.current, channel, &found.version).map(|newer| (found, newer))
                })
                .transpose()
        }) {
            Err(error) => {
                self.record("check", error.cause.name(), took, channel, None);
                match failed {
                    Some(FailedInstall { message, .. }) => self.show(Phase::Failed { message }),
                    None => self.fail(error),
                }
                return Flow::Continue;
            }
            Ok(None | Some((_, false))) => {
                self.record("check", "none", took, channel, None);
                self.show(failed.map_or(Phase::UpToDate, |failed| Phase::Failed {
                    message: failed.message,
                }));
                return Flow::Continue;
            }
            Ok(Some((found, true))) => found,
        };
        let version = found.version.to_string();
        if let Some(failed) = failed.filter(|failed| failed.version == version) {
            self.skipped = true;
            self.record("check", "none", took, channel, None);
            self.show(Phase::Failed {
                message: failed.message,
            });
            return Flow::Continue;
        }
        self.record("check", "ok", took, channel, Some(&found.version));
        self.notes = found
            .notes
            .as_deref()
            .and_then(|notes| WebUrl::parse(notes).ok())
            .map(|url| url.as_str().to_owned());
        let Some(bytes) = self.download(&found, channel).await else {
            return Flow::Continue;
        };
        self.show(Phase::Ready { version });
        self.pending = Some(Pending {
            found,
            bytes,
            channel,
        });
        self.install_if_idle().await
    }

    /// Downloads `found` and shows how far it is, or why it failed.
    async fn download(&self, found: &Found<S::Package>, channel: UpdateChannel) -> Option<Vec<u8>> {
        let version = found.version.to_string();
        self.show(Phase::Downloading {
            version: version.clone(),
            percent: None,
        });
        let started = Instant::now();
        let progress = |progress: Progress| {
            let percent = progress
                .total
                .filter(|total| *total > 0)
                .map(|total| u8::try_from((progress.done.min(total) * 100) / total).unwrap_or(100));
            self.out.send_if_modified(|snapshot| {
                let next = Phase::Downloading {
                    version: version.clone(),
                    percent,
                };
                if snapshot.phase == next {
                    return false;
                }
                snapshot.phase = next;
                true
            });
        };
        let downloaded = timeout(DOWNLOAD_TIMEOUT, self.source.download(found, &progress))
            .await
            .unwrap_or_else(|_| Err(UpdateError::timeout("Downloading the update")));
        let took = Some(started.elapsed());
        match downloaded {
            Err(error) => {
                self.record(
                    "download",
                    error.cause.name(),
                    took,
                    channel,
                    Some(&found.version),
                );
                self.fail(error);
                None
            }
            Ok(bytes) => {
                self.record("download", "ok", took, channel, Some(&found.version));
                Some(bytes)
            }
        }
    }

    /// Installs the waiting update if the engine finds Thalvi idle; otherwise it keeps waiting.
    async fn install_if_idle(&mut self) -> Flow {
        let Some(pending) = &self.pending else {
            return Flow::Continue;
        };
        if pending.channel != (self.config)().update_channel {
            self.pending = None;
            return Flow::Continue;
        }
        let version = pending.found.version.clone();
        // The AppImage can go missing during the download or the wait; stopping then ends Thalvi.
        if self.stop_unsupported() {
            return Flow::Continue;
        }
        match self.host.stop_if_idle(&self.current, &version).await {
            Stop::Busy => Flow::Continue,
            Stop::Refused(message) => {
                self.pending = None;
                self.fail(UpdateError {
                    cause: Cause::Install,
                    message: format!(
                        "Thalvi could not get ready to restart for the update: {message} Your current version is unchanged."
                    ),
                });
                Flow::Continue
            }
            Stop::Stopped => {
                let Some(pending) = self.pending.take() else {
                    return Flow::Continue;
                };
                self.show(Phase::Installing {
                    version: version.to_string(),
                });
                if let Some(recorder) = self.recorder.take() {
                    recorder.finish().await;
                }
                let installed = self.source.install(&pending.found, &pending.bytes);
                self.host.relaunch(
                    installed
                        .err()
                        .inspect(|error| println!("{}", Printable(&error.message)))
                        .map(|error| error.message)
                        .as_deref(),
                );
                Flow::Done
            }
        }
    }
}

/// Runs the update driver until the app restarts or the handle is dropped: the first check comes
/// shortly after `usable`, later ones at most once a day, and a manual check or a change of channel
/// checks at once. Requests that arrive during a check join it. The start snapshot may name a
/// version whose install failed; automatic checks skip it, a manual check retries it.
pub async fn drive<S, H, C>(
    mut inbox: Inbox,
    source: S,
    host: H,
    config: C,
    current: Version,
    recorder: Option<Recorder>,
    usable: impl Future<Output = ()> + Send,
) where
    S: Source,
    H: Restarter,
    C: Fn() -> DesktopConfig + Send + Sync,
{
    let mut channel = config().update_channel;
    let mut driver = Driver {
        source,
        host,
        config,
        current,
        recorder,
        out: inbox.out,
        pending: None,
        notes: None,
        skipped: false,
    };
    tokio::pin!(usable);
    let mut waiting = true;
    let mut next_check: Option<Instant> = None;
    let mut retry: Option<Instant> = None;
    let mut backlog: VecDeque<Request> = VecDeque::new();
    loop {
        let request = if let Some(request) = backlog.pop_front() {
            Some(request)
        } else {
            tokio::select! {
                request = inbox.requests.recv() => {
                    let Some(request) = request else { return };
                    Some(request)
                }
                () = &mut usable, if waiting => {
                    waiting = false;
                    next_check = Some(Instant::now() + FIRST_CHECK_AFTER);
                    None
                }
                () = wait_for(next_check), if next_check.is_some() => {
                    Some(Request::AutoCheck)
                }
                () = wait_for(retry), if retry.is_some() => {
                    Some(Request::Quiet)
                }
            }
        };
        let flow = match request {
            None => Flow::Continue,
            Some(request @ (Request::CheckNow | Request::AutoCheck)) => {
                let flow = driver.cycle(matches!(request, Request::CheckNow)).await;
                next_check = Some(Instant::now() + CHECK_EVERY);
                while let Ok(request) = inbox.requests.try_recv() {
                    // A Retry that joined an automatic check which skipped the failed version
                    // did not retry it: run a manual check. Other joins are dropped.
                    if request != Request::CheckNow || driver.skipped {
                        backlog.push_back(request);
                    }
                }
                flow
            }
            Some(Request::ConfigChanged) => {
                let now = (driver.config)().update_channel;
                if now == channel {
                    Flow::Continue
                } else {
                    channel = now;
                    backlog.push_back(Request::CheckNow);
                    Flow::Continue
                }
            }
            Some(Request::Quiet) => driver.install_if_idle().await,
        };
        if flow == Flow::Done {
            return;
        }
        retry = driver
            .pending
            .as_ref()
            .map(|_| Instant::now() + INSTALL_RETRY);
    }
}

async fn wait_for(at: Option<Instant>) {
    match at {
        Some(at) => sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// What a start learns from the marker the last version left before it restarted for an update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Arrival {
    Updated {
        version: String,
    },
    /// The restart came back as the same version: the installer did not do its work.
    NotApplied {
        wanted: String,
        still: String,
        error: Option<String>,
    },
}

impl Arrival {
    /// The outcome and the fields of the metrics line for the install step, which only the next
    /// start can see through: the versions and the channel, nothing else.
    #[must_use]
    pub fn metric(&self, channel: UpdateChannel) -> (&'static str, serde_json::Value) {
        let (outcome, version, current) = match self {
            Self::Updated { version } => ("ok", version, version),
            Self::NotApplied { wanted, still, .. } => ("not_applied", wanted, still),
        };
        (
            outcome,
            json!({"step": "install", "channel": channel.name(), "version": version, "current": current}),
        )
    }
}

/// Written just before an update is installed and read once by the next start.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    pub from: String,
    pub to: String,
    /// Listening was paused, and stays so.
    pub paused: bool,
    /// When the restart began, in milliseconds since the epoch.
    pub at_ms: u64,
    /// Why the installer failed, when it did and the app came back as it was.
    #[serde(default)]
    pub error: Option<String>,
}

impl Marker {
    /// The marker's file name, beside the config.
    pub const FILE: &str = "update.json";

    /// A marker for an update from `from` to `to`, starting now.
    #[must_use]
    pub fn new(from: &Version, to: &Version, paused: bool) -> Self {
        Self {
            from: from.to_string(),
            to: to.to_string(),
            paused,
            at_ms: now_ms(),
            error: None,
        }
    }

    /// Saves the marker, replacing one that is there.
    ///
    /// # Errors
    /// Why the file could not be written.
    pub fn write(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string(self).map_err(|error| error.to_string())?;
        write_atomically(path, &json)
            .map_err(|error| format!("{} could not be written: {error}", path.display()))
    }

    /// Reads the marker and removes it, so only one start acts on it. A file that cannot be read
    /// is removed and counts as none.
    #[must_use]
    pub fn take(path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let _ = std::fs::remove_file(path);
        serde_json::from_str(&text).ok()
    }

    /// Adds why the installer failed to the marker, for the start that follows.
    pub fn failed(path: &Path, error: &str) {
        let marker = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str::<Self>(&text).ok());
        if let Some(marker) = marker {
            let _ = Self {
                error: Some(error.to_owned()),
                ..marker
            }
            .write(path);
        }
    }

    /// What this start, running `running`, makes of the marker, and how long the restart took.
    #[must_use]
    pub fn arrival(&self, running: &Version) -> (Arrival, Duration) {
        let took = Duration::from_millis(now_ms().saturating_sub(self.at_ms));
        let running = running.to_string();
        let arrival = if running == self.from {
            Arrival::NotApplied {
                wanted: self.to.clone(),
                still: running,
                error: self.error.clone(),
            }
        } else {
            Arrival::Updated { version: running }
        };
        (arrival, took)
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

#[cfg(test)]
mod tests;
