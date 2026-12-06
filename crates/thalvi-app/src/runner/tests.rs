//! The rigs, helpers and tests of the runner.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::Future;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use thalvi_desktop::audio::{InputGate, Microphone};
use thalvi_desktop::capture::{CaptureRoute, EndingPauses};
use thalvi_desktop::chosen::{Chosen, Preload};
use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::delivery::{Delivery, Finished};
use thalvi_desktop::device::{Download, Export, Step};
use thalvi_desktop::draft::Drafts;
use thalvi_desktop::engine::{
    CaptureError, CaptureOutcome, CpalCuePlayer, Engine, EngineState, FrameSource, Parts,
    WakeTrigger,
};
use thalvi_desktop::feed::{Clip, Feed, FeedEnd};
use thalvi_desktop::history::Capture;
use thalvi_desktop::history::Store as History;
use thalvi_desktop::hold::{HoldInput, Presses, Refusal};
use thalvi_desktop::host::{HoldReport, Host, HostError, StatusAnnouncer, WindowApp};
use thalvi_desktop::learn::Learning;
use thalvi_desktop::local::{LocalRecognizer, ModelSource};
use thalvi_desktop::metrics::{Event, Metrics, Recorder};
use thalvi_desktop::models::{self, CatalogHead, CatalogSpeech, ListedSpeech, ModelStore};
use thalvi_desktop::wake::{WakeConfig, WakeEngine};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{JoinHandle, LocalSet};

use super::publisher::load_showing;
use super::requests::{Requests, drive};
use super::rig::{Input, Loaded, follow, load_wake};
use super::run::{Flow, Next, answer_restart, hold_failure, next, reload_wanted};
use super::settle::{Settling, delivered, noted, told, undelivered, while_delivering};
use super::*;
use crate::overlay::Visibility;
use crate::status::{Failure, FailureKind, Mode, Status, WAKE_DOWNLOAD_NOTICE, load_notice};
use crate::tray::title;
use crate::update::Stop;

fn cpu_files(model: CatalogSpeech) -> Download {
    Download {
        export: Export::Cpu,
        size: model.assets().size(),
    }
}

fn gpu_files() -> Download {
    let Some(assets) = CatalogSpeech::Unified160ms.gpu_assets() else {
        panic!("Nemotron Unified has GPU files");
    };
    Download {
        export: Export::Gpu,
        size: assets.size(),
    }
}

#[test]
fn stopped_is_not_reported_until_background_writes_finish() {
    let (link, mut ends, stopped) = EngineLink::wire(&feed_config(), false);
    let (writing, started) = std_mpsc::channel();
    let (release, pending) = std_mpsc::channel();
    let (quitting, quit) = std_mpsc::channel();
    let (returned, status) = std_mpsc::channel();
    let closing = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        drop(runtime.spawn_blocking(move || {
            writing.send(()).unwrap();
            pending.recv_timeout(Duration::from_secs(5)).unwrap();
        }));
        finish_runtime(runtime, &stopped);
    });
    started.recv_timeout(Duration::from_secs(5)).unwrap();
    let caller = std::thread::spawn(move || {
        quitting.send(()).unwrap();
        link.quit();
        returned.send(()).unwrap();
    });
    quit.recv_timeout(Duration::from_secs(5)).unwrap();
    let premature = status.recv_timeout(Duration::from_millis(100));
    release.send(()).unwrap();
    closing.join().unwrap();
    caller.join().unwrap();
    assert!(matches!(ends.control.try_recv(), Ok(Control::Quit)));
    assert!(
        matches!(premature, Err(std_mpsc::RecvTimeoutError::Timeout)),
        "quit acknowledged a pending write"
    );
    status.recv_timeout(Duration::from_secs(5)).unwrap();
}

#[test]
fn a_refused_press_tells_followers_even_when_the_failure_is_already_the_status() {
    let (out, mut status) = watch::channel(Status::Paused);
    let publisher = Publisher::new(out, EndingPauses::default());
    let cases = [
        (Refusal::MicrophoneClosed, "Microphone closed — key ignored"),
        (Refusal::Paused, "Paused — key ignored"),
        (Refusal::Paused, "Paused — key ignored"),
        (Refusal::MicrophoneClosed, "Paused — key ignored"),
    ];
    for (refusal, headline) in cases {
        status.borrow_and_update();
        publisher.refused(refusal);
        assert!(status.has_changed().unwrap(), "{refusal:?}");
        assert!(
            matches!(&*status.borrow(), Status::Failed { headline: shown, .. } if *shown == headline),
            "{refusal:?}"
        );
    }
}

#[test]
fn a_queued_rebuild_is_published_while_the_capture_keeps_its_status() {
    let (out, status) = watch::channel(Status::Paused);
    let publisher = Publisher::new(out, EndingPauses::default());
    let mut queued = publisher.rebuilding.subscribe();
    publisher.mode(Mode::Idle);
    publisher.update(|view| {
        view.engine = EngineState::Capturing {
            committed: "keep speaking".to_owned(),
            partial: None,
            notice: None,
        };
    });
    assert!(!*queued.borrow());
    assert!(!queued.has_changed().unwrap(), "no rebuild was queued");

    publisher.queue_rebuild();
    assert!(queued.has_changed().unwrap(), "the rebuild was queued");
    assert!(
        *queued.borrow_and_update(),
        "the next dictation waits for the rebuild"
    );
    assert!(
        matches!(&*status.borrow(), Status::Capturing { .. }),
        "the running capture is not loading"
    );

    let seq = publisher.start_apply();
    publisher.set_applying(true);
    assert!(
        !queued.has_changed().unwrap(),
        "the rebuild is still pending"
    );

    publisher.finish_apply(seq);
    assert!(queued.has_changed().unwrap(), "the rebuild finished");
    assert!(!*queued.borrow(), "the rebuild is done");
}

#[test]
fn a_desktop_that_only_copies_names_no_window_and_labels_the_countdown_a_copy() {
    for (copies, target) in [(true, None), (false, Some("kitty"))] {
        let (out, status) = watch::channel(Status::Paused);
        let publisher = Publisher::new(out, EndingPauses::default());
        publisher.mode(Mode::Idle);
        publisher.update(|view| {
            view.engine = EngineState::PendingEnding {
                route: CaptureRoute::Submit,
                text: "hi".to_owned(),
                waiting_for_quiet: false,
                preview: None,
            };
        });
        publisher.woke(Some("kitty".to_owned()), copies);
        assert!(
            matches!(
                &*status.borrow(),
                Status::Pending { target: shown, copies: counted, .. }
                    if shown.as_deref() == target && *counted == copies
            ),
            "{copies}: {:?}",
            *status.borrow()
        );
    }
}

#[tokio::test]
async fn the_overlay_stays_hidden_while_a_model_on_disk_loads_and_shows_each_download_by_name() {
    let cpu = cpu_files(CatalogSpeech::Nemotron160ms);
    let gpu = gpu_files();
    let cases = [
        (
            "from disk",
            Step::Reading,
            false,
            "Loading the speech model.",
        ),
        (
            "the CPU files",
            Step::Fetching(cpu),
            true,
            "Loading the speech model. Downloading about 662 MB.",
        ),
        (
            "the GPU files",
            Step::Fetching(gpu),
            true,
            "Loading the speech model. Downloading the model for the GPU, about 1.3 GB.",
        ),
    ];
    let (out, status) = watch::channel(Status::Paused);
    let publisher = Publisher::new(out, EndingPauses::default());
    let shown = || Visibility::of(&status.borrow(), true) == Visibility::Show;

    publisher.mode(Mode::Starting);
    assert_eq!(title(&status.borrow()), "Thalvi: starting");
    assert!(!shown(), "starting the engine");
    publisher.mode(Mode::Idle);
    for (case, step, overlay, notice) in cases {
        publisher.loading(Some(step));
        assert_eq!(shown(), overlay, "{case}: loading the model");
        assert_eq!(title(&status.borrow()), "Thalvi: starting", "{case}");
        assert_eq!(
            *status.borrow(),
            Status::Loading {
                notice: notice.to_owned(),
                downloading: overlay
            },
            "{case}: the notice"
        );
    }

    publisher.loading(None);
    assert!(!shown(), "loaded");
    assert_eq!(title(&status.borrow()), "Thalvi: listening");
}

/// Takes the steps it is told to, one at a time, and then fails or loads.
struct Scripted {
    gate: std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    fails: bool,
}

struct NoModel;

struct NoStream;

impl thalvi_desktop::local::SpeechStream for NoStream {
    fn accept(
        &mut self,
        _frame: &thalvi_desktop::frame::Frame,
    ) -> Result<
        Vec<thalvi_desktop::recognizer::RecognizerEvent>,
        thalvi_desktop::recognizer::RecognizerError,
    > {
        Ok(Vec::new())
    }
}

impl thalvi_desktop::local::SpeechModel for NoModel {
    type Stream = NoStream;

    fn device(&self) -> thalvi_desktop::device::Device {
        thalvi_desktop::device::Device::Cpu(thalvi_desktop::device::Fallback::CpuModel)
    }

    fn stream(&self) -> NoStream {
        NoStream
    }
}

impl ModelSource for Scripted {
    type Model = NoModel;

    async fn load(
        &self,
        step: impl Fn(Step) + Send + Sync,
    ) -> Result<NoModel, thalvi_desktop::recognizer::RecognizerError> {
        step(Step::Fetching(gpu_files()));
        let gate = self.gate.lock().unwrap().take().unwrap();
        let _ = gate.await;
        step(Step::Fetching(cpu_files(CatalogSpeech::Unified160ms)));
        if self.fails {
            Err(thalvi_desktop::recognizer::RecognizerError::said(
                "Could not download the speech model.",
            ))
        } else {
            Ok(NoModel)
        }
    }
}

#[tokio::test]
async fn a_model_load_shows_each_step_it_takes_and_then_nothing_or_its_failure() {
    let failed = Mode::Failed(Failure {
        kind: FailureKind::Recognizer,
        notice: "Could not download the speech model. Dictation will try again when you start it."
            .to_owned(),
        headline: "Speech recognition failed — Settings".to_owned(),
        causes: Vec::new(),
    });
    for (case, fails, mode, shown, opened) in [
        ("loads", false, Mode::Idle, Mode::Idle, Mode::Idle),
        ("fails", true, Mode::Idle, failed.clone(), failed.clone()),
        (
            "fails while paused",
            true,
            Mode::Paused,
            Mode::Paused,
            failed.clone(),
        ),
    ] {
        let (release, gate) = tokio::sync::oneshot::channel();
        let local = LocalRecognizer::new(
            Scripted {
                gate: std::sync::Mutex::new(Some(gate)),
                fails,
            },
            "test",
            "test",
            Recorder::disabled().metrics(),
        );
        let (out, status) = watch::channel(Status::Paused);
        let publisher = Publisher::new(out, EndingPauses::default());
        publisher.mode(mode.clone());
        let load = load_showing(&local, &publisher);
        tokio::pin!(load);

        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::select! {
                () = &mut load => panic!("{case}: finished before the GPU download was shown"),
                () = async {
                    while publisher.view().loading != Some(Step::Fetching(gpu_files())) {
                        tokio::task::yield_now().await;
                    }
                } => {}
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{case}: the GPU download is never shown"));
        if mode == Mode::Idle {
            let notice =
                "Loading the speech model. Downloading the model for the GPU, about 1.3 GB.";
            assert_eq!(
                *status.borrow(),
                Status::Loading {
                    notice: notice.to_owned(),
                    downloading: true
                },
                "{case}: the step is shown"
            );
        }
        release.send(()).unwrap();
        load.await;
        assert_eq!(publisher.view().loading, None, "{case}: loading ends");
        assert_eq!(publisher.view().mode, shown, "{case}");
        publisher.microphone_opened(local.device().is_none());
        assert_eq!(
            publisher.view().mode,
            opened,
            "{case}: the microphone opens"
        );
    }
}

/// Fails its first load and loads after that.
struct FailsOnce(std::sync::atomic::AtomicBool);

impl ModelSource for FailsOnce {
    type Model = NoModel;

    fn load(
        &self,
        _step: impl Fn(Step) + Send + Sync,
    ) -> impl Future<Output = Result<NoModel, thalvi_desktop::recognizer::RecognizerError>> {
        std::future::ready(if self.0.swap(false, std::sync::atomic::Ordering::SeqCst) {
            Err(thalvi_desktop::recognizer::RecognizerError::said(
                "Could not download the speech model.",
            ))
        } else {
            Ok(NoModel)
        })
    }
}

fn other_failure() -> Mode {
    Mode::Failed(Failure {
        kind: FailureKind::Other,
        notice: "No microphone.".to_owned(),
        headline: "No microphone".to_owned(),
        causes: Vec::new(),
    })
}

#[tokio::test]
async fn a_download_after_a_failed_load_takes_the_failure_off_and_the_reload_shows_loading_then_idle()
 {
    let local = LocalRecognizer::new(
        FailsOnce(std::sync::atomic::AtomicBool::new(true)),
        "test",
        "test",
        Recorder::disabled().metrics(),
    );
    let (out, status) = watch::channel(Status::Paused);
    let publisher = Publisher::new(out, EndingPauses::default());
    publisher.mode(Mode::Idle);
    load_showing(&local, &publisher).await;
    assert!(
        matches!(*status.borrow(), Status::Failed { .. }),
        "the load failed"
    );
    assert!(reload_wanted(true, Some(&local)), "the model is not loaded");

    publisher.load_started();
    publisher.loading(Some(Step::Reading));
    assert!(
        matches!(*status.borrow(), Status::Loading { .. }),
        "the failure gives way to loading"
    );
    load_showing(&local, &publisher).await;
    assert_eq!(*status.borrow(), Status::Listening);
    assert!(!reload_wanted(true, Some(&local)), "a loaded model is kept");
}

#[tokio::test]
async fn a_reload_takes_off_only_the_failure_a_model_load_showed() {
    for (case, then, shown) in [
        ("another failure", other_failure(), other_failure()),
        ("paused", Mode::Paused, Mode::Paused),
    ] {
        let local = LocalRecognizer::new(
            FailsOnce(std::sync::atomic::AtomicBool::new(true)),
            "test",
            "test",
            Recorder::disabled().metrics(),
        );
        let (out, _status) = watch::channel(Status::Paused);
        let publisher = Publisher::new(out, EndingPauses::default());
        publisher.mode(Mode::Idle);
        load_showing(&local, &publisher).await;
        publisher.mode(then);
        publisher.load_started();
        assert_eq!(publisher.view().mode, shown, "{case}");
    }
}

#[tokio::test]
async fn a_finished_download_reloads_only_the_active_model_when_it_is_not_loaded() {
    let loaded = LocalRecognizer::new(
        FailsOnce(std::sync::atomic::AtomicBool::new(false)),
        "test",
        "test",
        Recorder::disabled().metrics(),
    );
    loaded.load().await.unwrap();
    let unloaded = LocalRecognizer::new(
        FailsOnce(std::sync::atomic::AtomicBool::new(false)),
        "test",
        "test",
        Recorder::disabled().metrics(),
    );
    for (case, uses_downloaded, local, expected) in [
        ("active and not loaded", true, Some(&unloaded), true),
        ("not the active model", false, Some(&unloaded), false),
        ("active and loaded", true, Some(&loaded), false),
        ("no on-device recognizer", true, None, false),
    ] {
        assert_eq!(reload_wanted(uses_downloaded, local), expected, "{case}");
    }
}

#[test]
fn a_download_a_file_or_an_update_request_during_a_capture_ends_nothing() {
    let mut requests = Requests::default();
    let downloaded = ListedSpeech::Catalog(CatalogSpeech::ALL[0]);
    assert!(!requests.take(Some(Control::ReloadSpeechModel(downloaded))));
    assert_eq!(
        requests.reload,
        Some(downloaded),
        "a finished download is kept for after the capture"
    );

    let (feed, mut ended) = Feed::new(Clip::from_frames(Vec::new()));
    assert!(!requests.take(Some(Control::Feed(feed))));
    assert!(!requests.ended);
    assert_eq!(
        ended.try_recv(),
        Ok(FeedEnd::Refused("Thalvi was busy. Try again in a moment."))
    );

    let (reply, mut answer) = oneshot::channel();
    let restart = Restart::new(|_| panic!("a busy engine saves nothing"), reply);
    assert!(!requests.take(Some(Control::RestartIfIdle(restart))));
    assert!(!requests.ended && !requests.quit);
    assert_eq!(answer.try_recv(), Ok(Stop::Busy));

    let (reply, mut answer) = oneshot::channel();
    assert!(!requests.take(Some(Control::RemoveChat(reply))));
    assert!(!requests.ended && !requests.quit);
    assert_eq!(
        answer.try_recv(),
        Ok(Err(
            "Wait for the current dictation to finish before removing the chat model.".to_owned()
        ))
    );
}

const WAIT: Duration = Duration::from_secs(5);

/// The loading notice now, and whether the overlay shows.
fn loading_now(status: &watch::Receiver<Status>) -> (String, bool) {
    let status = status.borrow();
    match &*status {
        Status::Loading { notice, .. } => (
            notice.clone(),
            Visibility::of(&status, true) == Visibility::Show,
        ),
        other => panic!("not loading: {other:?}"),
    }
}

/// Waits for the next status change, then returns [`loading_now`].
async fn next_loading(status: &mut watch::Receiver<Status>) -> (String, bool) {
    tokio::time::timeout(WAIT, status.changed())
        .await
        .expect("the status changed")
        .expect("the publisher lives");
    loading_now(status)
}

/// Takes the steps it is sent, and loads when the sender is dropped.
struct Streamed(std::sync::Mutex<Option<mpsc::UnboundedReceiver<Step>>>);

impl ModelSource for Streamed {
    type Model = NoModel;

    async fn load(
        &self,
        step: impl Fn(Step) + Send + Sync,
    ) -> Result<NoModel, thalvi_desktop::recognizer::RecognizerError> {
        let mut steps = self.0.lock().unwrap().take().unwrap();
        while let Some(next) = steps.recv().await {
            step(next);
        }
        Ok(NoModel)
    }
}

/// A load of a model being downloaded, driven by the returned sender, and the status it publishes.
fn loading_download() -> (
    mpsc::UnboundedSender<Step>,
    Arc<Publisher>,
    JoinHandle<()>,
    watch::Receiver<Status>,
) {
    let (out, mut status) = watch::channel(Status::Paused);
    let publisher = Publisher::new(out, EndingPauses::default());
    publisher.mode(Mode::Idle);
    publisher.loading(Some(Step::Fetching(cpu_files(
        CatalogSpeech::Nemotron160ms,
    ))));
    status.mark_unchanged();
    let (steps, received) = mpsc::unbounded_channel();
    let local = Arc::new(LocalRecognizer::new(
        Streamed(std::sync::Mutex::new(Some(received))),
        "test",
        "test",
        Recorder::disabled().metrics(),
    ));
    let load = tokio::task::spawn_local({
        let publisher = Arc::clone(&publisher);
        async move { load_showing(&local, &publisher).await }
    });
    (steps, publisher, load, status)
}

#[tokio::test]
async fn the_loading_notice_follows_a_download_once_per_percent_and_ends_with_the_model_loading() {
    LocalSet::new()
        .run_until(async {
            let (steps, _publisher, load, mut status) = loading_download();
            let cpu = cpu_files(CatalogSpeech::Nemotron160ms);
            let gpu = gpu_files();
            let mut shown = vec![loading_now(&status)];
            for (step, changes) in [
                (Step::Downloading(cpu, 0), true),
                (Step::Downloading(cpu, 0), false),
                (Step::Downloading(cpu, 1), true),
                (Step::Downloading(cpu, 100), true),
                (Step::Reading, true),
                (Step::Fetching(gpu), true),
                (Step::Downloading(gpu, 50), true),
                (Step::Reading, true),
            ] {
                steps.send(step).unwrap();
                if changes {
                    shown.push(next_loading(&mut status).await);
                }
            }
            drop(steps);
            tokio::time::timeout(WAIT, load).await.unwrap().unwrap();

            let download = |text: &str| (text.to_owned(), true);
            let reading = ("Loading the speech model.".to_owned(), false);
            assert_eq!(
                shown,
                [
                    download("Loading the speech model. Downloading about 662 MB."),
                    download("Downloading the speech model, about 662 MB \u{2014} 0%"),
                    download("Downloading the speech model, about 662 MB \u{2014} 1%"),
                    download("Downloading the speech model, about 662 MB \u{2014} 100%"),
                    reading.clone(),
                    download(
                        "Loading the speech model. Downloading the model for the GPU, about 1.3 GB."
                    ),
                    download("Downloading the model for the GPU, about 1.3 GB \u{2014} 50%"),
                    reading,
                ]
            );
            assert_eq!(*status.borrow(), Status::Listening);
        })
        .await;
}

#[tokio::test]
async fn the_overlay_shows_a_wake_download_only_while_a_missing_file_downloads() {
    let config = WakeConfig::default();
    let cached = [
        models::MELSPECTROGRAM,
        models::EMBEDDING,
        CatalogHead::HeyThalvi.asset(),
    ];
    let failed = Mode::Failed(Failure {
        kind: FailureKind::Other,
        notice: "Could not download the model.".to_owned(),
        headline: "Download failed".to_owned(),
        causes: Vec::new(),
    });
    // A retry after a failed download starts from Paused (the tray) or Failed (Settings).
    let starts = [Mode::Starting, Mode::Idle, Mode::Paused, failed];
    for (case, files, downloads) in [
        ("cached dictation assets", cached.len(), false),
        ("missing dictation head", cached.len() - 1, true),
    ] {
        let dir = std::env::temp_dir().join(format!(
            "thalvi-wake-load-{}-{}",
            case.replace(' ', "-"),
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for asset in &cached[..files] {
            std::fs::File::create(dir.join(asset.file_name))
                .unwrap()
                .set_len(asset.size)
                .unwrap();
        }
        let store = ModelStore::in_dir(&dir);
        for (start, load_fails) in starts.iter().flat_map(|mode| [(mode, false), (mode, true)]) {
            let case = format!("{case}, from {start:?}, load fails: {load_fails}");
            let (out, status) = watch::channel(Status::Paused);
            let publisher = Publisher::new(out, EndingPauses::default());
            publisher.mode(start.clone());
            let before = status.borrow().clone();
            let download = Status::Loading {
                notice: WAKE_DOWNLOAD_NOTICE.to_owned(),
                downloading: true,
            };

            let result = load_wake(&publisher, &config, &store, async {
                if downloads {
                    assert_eq!(*status.borrow(), download, "{case}: while loading");
                    assert_eq!(
                        Visibility::of(&status.borrow(), true),
                        Visibility::Show,
                        "{case}: overlay while loading"
                    );
                } else {
                    assert_eq!(*status.borrow(), before, "{case}: nothing to announce");
                }
                if load_fails {
                    Err("no network")
                } else {
                    Ok(())
                }
            })
            .await;

            assert_eq!(result.is_err(), load_fails, "{case}");
            if downloads {
                assert_eq!(title(&status.borrow()), "Thalvi: starting", "{case}: after");
            } else {
                assert_eq!(*status.borrow(), before, "{case}: after");
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn a_refused_press_reaches_the_status_without_another_capture() {
    use thalvi_desktop::engine::fakes::{FakeCuePlayer, FakeFrames, FakeWake};
    use thalvi_desktop::hold::{Action, KeyBind, KeyMode, KeyName};
    use thalvi_desktop::recognizer::FakeRecognizer;

    LocalSet::new().run_until(async {
        let (out, mut status) = watch::channel(Status::Listening);
        let publisher = Publisher::new(out, EndingPauses::default());
        publisher.mode(Mode::Idle);
        let gate = InputGate::default();
        let (mut frames, _feed) = FakeFrames::new(&gate);
        let (wake, wake_control) = FakeWake::new();
        let (cues, _cue_control) = FakeCuePlayer::new();
        let (recognizer, _server) = FakeRecognizer::new();
        let (input, hold) = HoldInput::new();
        let (mut engine, _) = Engine::new(Parts {
            chat: None,
            recognizer, wake, cues, gate, hold,
            http: reqwest::Client::new(),
            notice: publisher.notice_sink(),
            status: publisher.status_sink(),
        }, &DesktopConfig::from_json_str("{}").unwrap(), Recorder::disabled());
        let listening = tokio::task::spawn_local(async move { engine.listen(&mut frames).await });
        tokio::time::timeout(Duration::from_secs(5), async {
            while wake_control.resets() == 0 { tokio::task::yield_now().await; }
        }).await.unwrap();
        input.set(true);
        input.set(false);
        tokio::time::timeout(Duration::from_secs(5), status.changed()).await.unwrap().unwrap();
        assert!(matches!(
            &*status.borrow(),
            Status::Failed { notice, headline, .. }
                if notice == Refusal::TooQuick.notice() && headline == Refusal::TooQuick.headline()
        ));
        publisher.mode(Mode::Idle);
        input.key(0, &KeyBind::new(Action::Dictate, KeyMode::Stop, KeyName::f9()), true);
        tokio::time::timeout(Duration::from_secs(5), status.wait_for(|current| matches!(
            current,
            Status::Failed { notice, headline, .. }
                if notice == Refusal::NothingToStop.notice() && headline == Refusal::NothingToStop.headline()
        ))).await.unwrap().unwrap();
        listening.abort();
        let _ = listening.await;

        publisher.mode(Mode::Idle);
        publisher.update(|view| view.engine = EngineState::Capturing {
            committed: "keep speaking".to_owned(), partial: None,
            notice: None,
        });
        publisher.notice_sink()(Refusal::Capturing.notice());
        assert!(matches!(&*status.borrow(), Status::Capturing { committed, .. } if committed == "keep speaking"));
    }).await;
}

/// A capture that, like the engine's, forgets cancels sent before it starts and ends on the
/// next one.
async fn capture(cancels: &watch::Sender<u64>, started: &Cell<bool>) -> &'static str {
    let mut cancelled = cancels.subscribe();
    cancelled.borrow_and_update();
    started.set(true);
    let _ = cancelled.changed().await;
    "cancelled"
}

/// Runs `drive` after sending `before` and, once the capture runs, `during`.
async fn run(before: Vec<Control>, during: Vec<Control>) -> (Option<&'static str>, Requests, bool) {
    let (sender, mut control) = mpsc::unbounded_channel();
    let (cancels, _) = watch::channel(0_u64);
    let started = Cell::new(false);
    let mut requests = Requests::default();
    for message in before {
        sender.send(message).unwrap();
    }
    let driven = drive(
        capture(&cancels, &started),
        &mut control,
        || {
            cancels.send_modify(|count| *count += 1);
        },
        &mut requests,
    );
    let sending = async {
        tokio::task::yield_now().await;
        for message in during {
            sender.send(message).unwrap();
        }
    };
    let (outcome, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(driven, sending)
    })
    .await
    .expect("the capture was never cancelled");
    (outcome, requests, started.get())
}

#[tokio::test(start_paused = true)]
async fn a_control_ends_the_capture_before_it_starts_or_cancels_it_during() {
    for during in [false, true] {
        for (control, quit, listening_off) in [
            (Control::Quit, true, false),
            (Control::Cancel, false, false),
            (Control::SetListening(false), false, true),
            (Control::ToggleListening, false, true),
        ] {
            let label = format!("{control:?} during {during}");
            let (outcome, requests, started) = if during {
                run(vec![], vec![control]).await
            } else {
                run(vec![control], vec![]).await
            };
            assert_eq!(outcome, during.then_some("cancelled"), "{label}");
            assert_eq!(started, during, "{label}");
            assert_eq!(requests.quit, quit, "{label}");
            assert_eq!(requests.listening_off, listening_off, "{label}");
        }
    }
}

/// What an engine answers to a request to stop for an update, whether it quits, and what the
/// request saved for the next start.
fn restart_answer(
    paused: bool,
    (held, fed): (bool, bool),
    save_fails: bool,
) -> (Stop, bool, Vec<bool>) {
    let saved = Arc::new(Mutex::new(Vec::new()));
    let (reply, mut answer) = oneshot::channel();
    let restart = Restart::new(
        {
            let saved = Arc::clone(&saved);
            move |paused| {
                saved.lock().unwrap().push(paused);
                if save_fails {
                    Err("The restart note could not be saved.".to_owned())
                } else {
                    Ok(())
                }
            }
        },
        reply,
    );
    let flow = answer_restart(restart, paused, held, fed);
    let saved = saved.lock().unwrap().clone();
    (
        answer.try_recv().unwrap(),
        matches!(flow, Flow::Quit),
        saved,
    )
}

#[test]
fn only_an_idle_engine_stops_for_an_update_after_saving_whether_it_was_paused() {
    let refused = || Stop::Refused("The restart note could not be saved.".to_owned());
    for (paused, held, fed, save_fails, answer, quits, saved) in [
        (false, false, false, false, Stop::Stopped, true, vec![false]),
        (true, false, false, false, Stop::Stopped, true, vec![true]),
        (false, true, false, false, Stop::Busy, false, vec![]),
        (true, false, true, false, Stop::Busy, false, vec![]),
        (false, false, false, true, refused(), false, vec![false]),
    ] {
        assert_eq!(
            restart_answer(paused, (held, fed), save_fails),
            (answer, quits, saved),
            "paused {paused}, held {held}, fed {fed}, save fails {save_fails}"
        );
    }
}

#[test]
fn desktop_only_settings_and_the_wake_switch_do_not_rebuild_the_engine() {
    let old = DesktopConfig::from_json_str("{}").unwrap();
    for (change, rebuilds) in [
        ("{}", false),
        // The runner reopens a newly chosen microphone itself.
        (r#"{"microphone": "USB Mic"}"#, false),
        (r#"{"recordings": {"text": true}}"#, false),
        (r#"{"update_channel": "development"}"#, false),
        (r#"{"history": {"enabled": false}}"#, false),
        (r#"{"look": "neon"}"#, false),
        (
            r#"{"history": {"limit": 5}, "recordings": {"audio": true}}"#,
            false,
        ),
        (r#"{"history": {"limit": 5}, "look": "neon"}"#, false),
        // The wake switch is a retune: the model stays loaded and the microphone open.
        (r#"{"wake": {"enabled": false}}"#, false),
        (r#"{"wake": {"enabled": false}, "look": "neon"}"#, false),
        (r#"{"wake": {"capture": {"model": "hey_jarvis"}}}"#, true),
        (r#"{"ending_pause": {"paste": 1.0}}"#, true),
        (
            r#"{"wake": {"enabled": false}, "ending_pause": {"paste": 1.0}}"#,
            true,
        ),
        (
            r#"{"history": {"limit": 5}, "ending_pause": {"paste": 1.0}}"#,
            true,
        ),
    ] {
        let new = DesktopConfig::from_json_str(change).unwrap();
        assert_eq!(needs_rebuild(&old, &new), rebuilds, "{change}");
    }
    let with = |prompt: &str| {
        DesktopConfig::from_json_str(&format!(
            r#"{{"writing": {{"url": "http://127.0.0.1:9/v1", "model": "m", "openings": [{{"phrase": "write me an email", "prompt": "{prompt}"}}]}}}}"#
        ))
        .unwrap()
    };
    assert!(
        needs_rebuild(&with("Old."), &with("New.")),
        "changed writing openings"
    );
}

#[tokio::test(start_paused = true)]
async fn the_microphone_is_reopened_when_its_time_comes_unless_a_control_comes_first() {
    let (sender, mut control) = mpsc::unbounded_channel();
    let started = tokio::time::Instant::now();

    let (_input, state) = HoldInput::new();
    let mut key = Presses::new(state);
    let reopen = tokio::time::timeout(
        Duration::from_secs(10),
        next(&mut control, &mut key, Some(Duration::from_secs(2))),
    )
    .await
    .expect("the microphone was never reopened");
    assert!(matches!(reopen, Next::Reopen));
    assert_eq!(started.elapsed(), Duration::from_secs(2));

    sender.send(Control::Quit).unwrap();
    let quit = next(&mut control, &mut key, Some(Duration::from_secs(2))).await;
    assert!(matches!(quit, Next::Control(Some(Control::Quit))));
    assert_eq!(
        started.elapsed(),
        Duration::from_secs(2),
        "a control does not wait"
    );

    let waiting =
        tokio::time::timeout(Duration::from_secs(60), next(&mut control, &mut key, None)).await;
    assert!(
        waiting.is_err(),
        "without a retry only a control ends the wait"
    );
}

#[tokio::test(start_paused = true)]
async fn a_press_of_the_hold_key_wakes_the_wait_that_refuses_it_but_a_release_does_not() {
    let (_sender, mut control) = mpsc::unbounded_channel();
    let (input, state) = HoldInput::new();
    let mut key = Presses::new(state);
    input.set(true);
    let pressed =
        tokio::time::timeout(Duration::from_secs(60), next(&mut control, &mut key, None)).await;
    assert!(matches!(pressed, Ok(Next::Key)), "a press wakes the wait");
    assert_eq!(key.take().map(|press| press.number), Some(1));
    input.set(true);
    input.set(false);
    let released =
        tokio::time::timeout(Duration::from_secs(60), next(&mut control, &mut key, None)).await;
    assert!(
        matches!(released, Ok(Next::Key)),
        "a release wakes the wait too"
    );
    assert!(key.take().is_none(), "but it is no press to refuse");
}

#[tokio::test(start_paused = true)]
async fn each_press_while_a_delivery_runs_is_refused_once_and_a_repeat_or_earlier_press_is_not() {
    let (input, state) = HoldInput::new();
    let mut key = Presses::new(state);
    // Pressed during the capture: the engine's, not a refusal.
    input.set(true);
    key.skip();
    let refused = Cell::new(0);
    let delivery = async {
        input.set(true);
        tokio::task::yield_now().await;
        input.set(false);
        tokio::task::yield_now().await;
        input.set(true);
        input.set(true);
        tokio::task::yield_now().await;
        "delivered"
    };
    // The held key is released first, so the next press is new.
    input.set(false);
    let outcome = while_delivering(delivery, &mut key, |refusal, count| {
        assert_eq!(refusal, Refusal::Delivering);
        refused.set(refused.get() + count);
    })
    .await;
    assert_eq!(outcome, "delivered");
    assert_eq!(refused.get(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_press_refused_after_a_rebuild_does_not_dictate_later_but_a_fresh_press_does() {
    use thalvi_desktop::engine::fakes::{FakeCuePlayer, FakeFrames, FakeWake};
    use thalvi_desktop::recognizer::FakeRecognizer;

    LocalSet::new()
        .run_until(async {
            let (out, _status) = watch::channel(Status::Listening);
            let publisher = Publisher::new(out, EndingPauses::default());
            let gate = InputGate::default();
            let (mut frames, _feed) = FakeFrames::new(&gate);
            let (wake, wake_control) = FakeWake::new();
            let (cues, _cue_control) = FakeCuePlayer::new();
            let (recognizer, _server) = FakeRecognizer::new();
            let (input, hold) = HoldInput::new();
            let key = hold.clone();
            let (mut engine, _) = Engine::new(
                Parts {
                    chat: None,
                    recognizer,
                    wake,
                    cues,
                    gate,
                    hold,
                    http: reqwest::Client::new(),
                    notice: publisher.notice_sink(),
                    status: publisher.status_sink(),
                },
                &DesktopConfig::from_json_str("{}").unwrap(),
                Recorder::disabled(),
            );

            let mut presses = Presses::new(key);
            presses.skip();
            input.set(true);
            assert_eq!(
                pressed(&mut presses),
                1,
                "the press during the rebuild is refused"
            );
            engine.resume_listening(presses);

            let listening =
                tokio::task::spawn_local(async move { engine.listen(&mut frames).await });
            tokio::time::timeout(Duration::from_secs(5), async {
                while wake_control.resets() == 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
            assert!(
                !listening.is_finished(),
                "the refused press must not start a dictation"
            );

            input.set(false);
            input.set(true);
            let trigger = tokio::time::timeout(Duration::from_secs(5), listening)
                .await
                .unwrap()
                .unwrap();
            assert!(
                matches!(trigger, Ok(WakeTrigger::Key)),
                "a fresh press dictates"
            );
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_press_and_release_during_a_delivery_is_refused_not_lost() {
    let (input, state) = HoldInput::new();
    let mut key = Presses::new(state);
    key.skip();
    let refused = Cell::new(0);
    let delivery = async {
        // Both land before the delivery wait looks at the key.
        input.set(true);
        input.set(false);
        tokio::task::yield_now().await;
        "delivered"
    };
    while_delivering(delivery, &mut key, |refusal, count| {
        assert_eq!(refusal, Refusal::Delivering);
        refused.set(refused.get() + count);
    })
    .await;
    assert_eq!(refused.get(), 1);
    assert_eq!(key.take_lost(), 0, "it was counted once, not left over");
}

#[tokio::test(start_paused = true)]
async fn a_cancel_that_arrives_as_the_capture_finishes_keeps_its_outcome_from_delivery() {
    let config = DesktopConfig::from_json_str("{}").unwrap();
    for (control, delivered) in [
        (None, true),
        (Some(Control::Apply(Box::new(config))), true),
        (Some(Control::SetListening(true)), true),
        (Some(Control::Cancel), false),
        (Some(Control::SetListening(false)), false),
        (Some(Control::ToggleListening), false),
        (Some(Control::Quit), false),
    ] {
        let label = format!("{control:?}");
        let (sender, mut control_rx) = mpsc::unbounded_channel();
        let mut requests = Requests::default();
        // The capture finishes on its second poll, after the control was sent.
        let finishing = async {
            tokio::task::yield_now().await;
            "accepted"
        };
        let cancel = || assert!(!delivered, "{label}: nothing asked to cancel");
        let driven = drive(finishing, &mut control_rx, cancel, &mut requests);
        let sending = async {
            if let Some(control) = control {
                sender.send(control).unwrap();
            }
        };
        let (outcome, ()) = tokio::join!(driven, sending);
        assert_eq!(outcome, Some("accepted"), "{label}: the outcome is kept");
        assert_eq!(requests.ended, !delivered, "{label}");
    }
}

/// Runs `drive` over a capture that, once running, waits for `release` before it finishes
/// as accepted: like the engine closing its recognizer after the accepted cue. `during` is
/// sent once the capture runs, and `release` follows once the first ending control among
/// them was consumed.
async fn consumed_while_closing(during: Vec<Control>) -> (Option<&'static str>, Requests) {
    let (sender, mut control) = mpsc::unbounded_channel();
    let (entered_tx, entered) = tokio::sync::oneshot::channel();
    let (consumed_tx, consumed) = tokio::sync::oneshot::channel();
    let (release, released) = tokio::sync::oneshot::channel();
    let consumed_tx = std::sync::Mutex::new(Some(consumed_tx));
    let mut requests = Requests::default();
    let capture = async {
        entered_tx.send(()).unwrap();
        released.await.unwrap();
        "accepted"
    };
    let driven = drive(
        capture,
        &mut control,
        || {
            if let Some(consumed) = consumed_tx.lock().unwrap().take() {
                consumed.send(()).unwrap();
            }
        },
        &mut requests,
    );
    let ordering = async {
        entered.await.unwrap();
        for message in during {
            sender.send(message).unwrap();
        }
        consumed.await.unwrap();
        release.send(()).unwrap();
        // Disconnecting is a Quit of its own; keep the channel open until `drive` is done.
        sender
    };
    let (outcome, _sender) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(driven, ordering)
    })
    .await
    .expect("the capture never finished");
    (outcome, requests)
}

#[tokio::test(start_paused = true)]
async fn an_ending_control_consumed_before_the_capture_finishes_still_keeps_it_from_the_host() {
    // (what was sent while the capture ran, quit, the latest listening request is off)
    for (during, quit, listening_off) in [
        (vec![Control::Cancel], false, false),
        (vec![Control::SetListening(false)], false, true),
        (vec![Control::ToggleListening], false, true),
        (vec![Control::Quit], true, false),
        // Resuming changes what listening does next, not what became of this capture.
        (
            vec![Control::SetListening(false), Control::SetListening(true)],
            false,
            false,
        ),
        (
            vec![Control::ToggleListening, Control::ToggleListening],
            false,
            false,
        ),
        (
            vec![Control::Cancel, Control::SetListening(false)],
            false,
            true,
        ),
    ] {
        let label = format!("{during:?}");
        let (outcome, requests) = consumed_while_closing(during).await;
        assert_eq!(outcome, Some("accepted"), "{label}: its text is kept");
        assert!(requests.ended, "{label}");
        assert_eq!(requests.quit, quit, "{label}");
        assert_eq!(requests.listening_off, listening_off, "{label}");
    }
}

type FieldReads = VecDeque<Result<String, thalvi_desktop::learn::FieldEnd>>;

/// The reads a watched field will give.
#[derive(Clone, Default)]
struct FieldSource(Arc<Mutex<(FieldReads, usize)>>);

impl FieldSource {
    fn text(&self, text: &str) {
        self.0.lock().unwrap().0.push_back(Ok(text.to_owned()));
    }

    fn end(&self, end: thalvi_desktop::learn::FieldEnd) {
        self.0.lock().unwrap().0.push_back(Err(end));
    }

    fn reads(&self) -> usize {
        self.0.lock().unwrap().1
    }
}

/// Holds a fake field until the test releases it, announcing when it was reached.
struct FieldGate {
    at_probe: bool,
    reached: oneshot::Sender<()>,
    release: std::sync::mpsc::Receiver<()>,
}

impl FieldGate {
    fn at(at_probe: bool) -> (Self, oneshot::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (reached, waiting) = oneshot::channel();
        let (release, released) = std::sync::mpsc::channel();
        (
            Self {
                at_probe,
                reached,
                release: released,
            },
            waiting,
            release,
        )
    }

    fn wait(self) {
        self.reached
            .send(())
            .expect("the test is waiting for the gate");
        self.release
            .recv_timeout(WAIT)
            .expect("the test released the gate");
    }
}

struct TestField {
    source: FieldSource,
    gate: Option<FieldGate>,
}

impl thalvi_desktop::learn::Field for TestField {
    fn text(&mut self) -> Result<String, thalvi_desktop::learn::FieldEnd> {
        if let Some(gate) = self.gate.take() {
            gate.wait();
        }
        let mut source = self.source.0.lock().unwrap();
        source.1 += 1;
        source.0.pop_front().unwrap_or(Ok(String::new()))
    }
}

#[derive(Clone, Default)]
struct TestProbe {
    source: FieldSource,
    gate: Arc<Mutex<Option<FieldGate>>>,
}

impl thalvi_desktop::learn::FieldProbe for TestProbe {
    fn field(
        self: Box<Self>,
        _pasted: &str,
    ) -> Result<Box<dyn thalvi_desktop::learn::Field>, thalvi_desktop::learn::FieldLimit> {
        let gate = self.gate.lock().unwrap().take();
        let gate = match gate {
            Some(gate) if gate.at_probe => {
                gate.wait();
                None
            }
            other => other,
        };
        Ok(Box::new(TestField {
            source: self.source,
            gate,
        }))
    }
}

/// The window and the calls a host saw.
#[derive(Clone, Default)]
pub(super) struct TestHost(
    pub(super) Arc<Mutex<Vec<&'static str>>>,
    pub(super) Arc<Mutex<Vec<String>>>,
    Arc<Mutex<Option<TestProbe>>>,
    Arc<Mutex<Option<thalvi_desktop::learn::FieldLimit>>>,
);

impl TestHost {
    fn called(&self, call: &'static str) {
        self.0.lock().unwrap().push(call);
    }

    fn calls(&self) -> Vec<&'static str> {
        self.0.lock().unwrap().clone()
    }

    fn watching(source: FieldSource) -> Self {
        Self(
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Some(TestProbe {
                source,
                gate: Arc::new(Mutex::new(None)),
            }))),
            Arc::new(Mutex::new(None)),
        )
    }

    fn gated(source: FieldSource, gate: FieldGate) -> Self {
        Self(
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Some(TestProbe {
                source,
                gate: Arc::new(Mutex::new(Some(gate))),
            }))),
            Arc::new(Mutex::new(None)),
        )
    }

    fn limit(limit: thalvi_desktop::learn::FieldLimit) -> Self {
        let host = Self::default();
        *host.3.lock().unwrap() = Some(limit);
        host
    }
}

impl Host for TestHost {
    type Target = String;

    fn copies_only(&self) -> bool {
        false
    }

    fn is_terminal(&self, _: &String) -> bool {
        false
    }

    fn learn_fields(&self, on: bool) -> Result<(), thalvi_desktop::learn::FieldLimit> {
        self.called(if on {
            "learn_fields:true"
        } else {
            "learn_fields:false"
        });
        Ok(())
    }

    fn watch_field(
        &self,
        _: &String,
    ) -> Result<Box<dyn thalvi_desktop::learn::FieldProbe>, thalvi_desktop::learn::FieldLimit> {
        self.called("watch_field");
        if let Some(limit) = self.3.lock().unwrap().clone() {
            return Err(limit);
        }
        let probe = self.2.lock().unwrap().clone().unwrap_or_default();
        Ok(Box::new(probe))
    }

    fn writing_target(
        &self,
        target: &String,
    ) -> Result<thalvi_desktop::host::WindowApp, thalvi_desktop::host::AppMatchLimit> {
        Ok(thalvi_desktop::host::WindowApp::new(
            target.clone(),
            String::new(),
        ))
    }

    fn overlay_takes_clicks(&self) -> bool {
        false
    }

    fn recent_app(&self) -> Result<Option<WindowApp>, thalvi_desktop::host::AppMatchLimit> {
        Ok(Some(WindowApp::new("Editor", "")))
    }

    fn capture_target(&self) -> Result<String, thalvi_desktop::host::HostError> {
        Ok("Editor".to_owned())
    }

    fn deliver(
        &self,
        _: &String,
        text: &thalvi_desktop::host::PasteText,
        _: bool,
    ) -> Result<thalvi_desktop::host::Delivered, thalvi_desktop::host::HostError> {
        self.called("deliver");
        self.1.lock().unwrap().push(text.as_str().to_owned());
        Ok(thalvi_desktop::host::Delivered::InWindow)
    }

    fn copy(&self, text: &str) -> Result<(), thalvi_desktop::host::HostError> {
        self.called("copy");
        self.1.lock().unwrap().push(text.to_owned());
        Ok(())
    }

    fn paste_keys(&self, on: bool) -> Result<(), thalvi_desktop::host::HostError> {
        self.called(if on {
            "paste_keys:on"
        } else {
            "paste_keys:off"
        });
        Ok(())
    }

    fn paste_keys_switch(&self) -> thalvi_desktop::host::PasteKeys {
        thalvi_desktop::host::PasteKeys::NotOffered
    }

    fn release_keys(&self) -> Result<(), thalvi_desktop::host::HostError> {
        self.called("release_keys");
        Ok(())
    }

    fn take_input_calls(&self) -> Vec<thalvi_desktop::host::InputCall> {
        Vec::new()
    }

    fn restore_clipboard(
        &self,
    ) -> Result<thalvi_desktop::host::Restored, thalvi_desktop::host::HostError> {
        self.called("restore_clipboard");
        Ok(thalvi_desktop::host::Restored::Nothing)
    }

    fn focus_app(
        &self,
        _: &thalvi_desktop::host::App,
    ) -> Result<String, thalvi_desktop::host::HostError> {
        self.called("focus_app");
        Ok("App".to_owned())
    }

    fn open_url(
        &self,
        _: &thalvi_desktop::host::WebUrl,
    ) -> Result<(), thalvi_desktop::host::HostError> {
        self.called("open_url");
        Ok(())
    }

    fn open_folder(&self, _: &std::path::Path) -> Result<(), thalvi_desktop::host::HostError> {
        self.called("open_folder");
        Ok(())
    }
}

fn request(route: CaptureRoute, text: &str) -> CaptureOutcome {
    CaptureOutcome::Accepted(thalvi_desktop::capture::CaptureRequest {
        route,
        text: text.to_owned(),
    })
}

/// Settles `outcome` as `ended` and returns what the host, the history and the draft saw.
async fn settled(
    outcome: &CaptureOutcome,
    ended: bool,
    expected_entries: usize,
) -> (
    Option<Finished>,
    Vec<&'static str>,
    Vec<thalvi_desktop::history::Entry>,
    Option<thalvi_desktop::draft::DraftView>,
) {
    let dir = std::env::temp_dir().join(format!(
        "thalvi-runner-test-{}-{}",
        std::process::id(),
        ended
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let host = TestHost::default();
    let delivery = Delivery::new(host.clone());
    let recorder = Recorder::disabled();
    let history = Arc::new(History::at(dir.join("history.json")));
    let drafts = Arc::new(Drafts::default());
    let config = DesktopConfig::from_json_str("{}").unwrap();
    let bound = delivery.bind(&recorder).await;
    let (_input, state) = HoldInput::new();
    let mut key = Presses::new(state);
    let learning = Arc::new(Learning::default());
    let (watch_enabled, _) = watch::channel(true);
    let mut watch_cancel = None;
    let finished = Settling {
        delivery: &delivery,
        history: &history,
        drafts: &drafts,
        config: &config,
        recorder: &recorder,
        learning: &learning,
        watch_enabled: &watch_enabled,
        watch_cancel: &mut watch_cancel,
    }
    .settle(outcome, None, ended, &bound, &mut key, |_, _| {})
    .await;
    // The history is written on a blocking thread: wait for what it will hold.
    let entries = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let entries = history.list().unwrap();
            if entries.len() >= expected_entries {
                return entries;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the history entry was never written");
    let _ = std::fs::remove_dir_all(&dir);
    let calls = host.0.lock().unwrap().clone();
    (finished, calls, entries, drafts.view())
}

async fn settle_watching(
    host: TestHost,
    config: &str,
    outcome: &CaptureOutcome,
    dir: &std::path::Path,
) -> (
    Option<Finished>,
    Arc<History>,
    Arc<Drafts>,
    Arc<Learning>,
    watch::Sender<bool>,
    Option<oneshot::Sender<()>>,
) {
    let delivery = Delivery::new(host);
    let config = DesktopConfig::from_json_str(config).unwrap();
    let history = Arc::new(History::at(dir.join("history.json")));
    let drafts = Arc::new(Drafts::default());
    let learning = Arc::new(Learning::default());
    let (enabled, enabled_rx) = watch::channel(true);
    let mut cancel = None;
    let bound = delivery.bind(&Recorder::disabled()).await;
    let (_input, state) = HoldInput::new();
    let mut key = Presses::new(state);
    let finished = Settling {
        delivery: &delivery,
        history: &history,
        drafts: &drafts,
        config: &config,
        recorder: &Recorder::disabled(),
        learning: &learning,
        watch_enabled: &enabled,
        watch_cancel: &mut cancel,
    }
    .settle(outcome, None, false, &bound, &mut key, |_, _| {})
    .await;
    let _ = enabled_rx;
    (finished, history, drafts, learning, enabled, cancel)
}

#[tokio::test]
async fn a_paste_with_learning_on_sets_the_history_and_draft_fixes_and_offers_the_name() {
    let dir = std::env::temp_dir().join(format!("thalvi-learning-runner-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let source = FieldSource::default();
    source.text("before Cyber X2 after");
    source.text("before Cybrex2 after");
    source.end(thalvi_desktop::learn::FieldEnd::FocusLeft);
    let host = TestHost::watching(source.clone());
    let (finished, history, drafts, learning, _enabled, _cancel) = settle_watching(
        host.clone(),
        r#"{"stt":{"learn_from_corrections":true}}"#,
        &request(CaptureRoute::Paste, "Cyber X2"),
        &dir,
    )
    .await;
    assert!(finished.expect("a delivered paste").delivered);
    assert!(host.calls().contains(&"watch_field"));

    let view = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let view = learning.view();
            if !view.suggestions.is_empty() {
                return view;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the field watch ended");
    assert_eq!(view.suggestions[0].word, "Cybrex2");
    assert_eq!(view.suggestions[0].heard, "Cyber X2");

    let entries = history.list().unwrap();
    assert_eq!(entries[0].text, "Cyber X2");
    assert_eq!(
        entries[0].corrected.as_deref(),
        Some("Cybrex2"),
        "the fix is saved before Settings is told to reread History"
    );
    let draft = drafts.view().expect("the draft is shown");
    assert_eq!(draft.original, "Cyber X2");
    assert_eq!(draft.text, "Cybrex2");
    assert_eq!(draft.corrected.as_deref(), Some("Cybrex2"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn turning_the_learning_switch_on_and_off_starts_then_stops_the_field_listener() {
    LocalSet::new()
        .run_until(async {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let recorder = Arc::clone(&calls);
            let script = FedRun::configured(
                false,
                false,
                FedOptions {
                    switches: HostSwitches {
                        learn_fields: Arc::new(move |on| {
                            recorder.lock().unwrap().push(on);
                            Ok(())
                        }),
                        ..FedOptions::default().switches
                    },
                    ..FedOptions::default()
                },
            );
            let mut on = feed_config();
            on.stt.learn_from_corrections = true;
            script.link.send(Control::Apply(Box::new(on)));
            tokio::time::timeout(WAIT, async {
                loop {
                    if calls.lock().unwrap().as_slice() == [false, true] {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the switch on did not start the listener");

            script.link.send(Control::Apply(Box::new(feed_config())));
            tokio::time::timeout(WAIT, async {
                loop {
                    if calls.lock().unwrap().as_slice() == [false, true, false] {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the switch off did not stop the listener");
            script.stop().await;
        })
        .await;
}

#[tokio::test]
async fn the_paste_keys_switch_reaches_the_host_at_start_and_when_an_applied_config_changes_it() {
    LocalSet::new()
        .run_until(async {
            let calls = Arc::new(Mutex::new(Vec::new()));
            let recorder = Arc::clone(&calls);
            let mut config = feed_config();
            config.gnome_paste = true;
            let script = FedRun::configured(
                false,
                false,
                FedOptions {
                    config,
                    switches: HostSwitches {
                        paste_keys: Arc::new(move |on| {
                            recorder.lock().unwrap().push(on);
                            Ok(())
                        }),
                        ..FedOptions::default().switches
                    },
                    ..FedOptions::default()
                },
            );
            tokio::time::timeout(WAIT, async {
                loop {
                    if calls.lock().unwrap().as_slice() == [true] {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the switch at start did not reach the host");

            script.link.send(Control::Apply(Box::new(feed_config())));
            tokio::time::timeout(WAIT, async {
                loop {
                    if calls.lock().unwrap().as_slice() == [true, false] {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the changed switch did not reach the host");
            script.stop().await;
        })
        .await;
}

#[tokio::test]
async fn a_paste_keys_failure_that_is_not_unsupported_is_logged_and_an_unsupported_one_is_not() {
    use tracing_subscriber::fmt::MakeWriter;

    #[derive(Clone)]
    struct LogSink(Arc<Mutex<Vec<String>>>);

    impl std::io::Write for LogSink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(buf).into_owned());
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for LogSink {
        type Writer = LogSink;

        fn make_writer(&'a self) -> LogSink {
            self.clone()
        }
    }

    static LOGS: std::sync::OnceLock<Arc<Mutex<Vec<String>>>> = std::sync::OnceLock::new();
    let logs = LOGS
        .get_or_init(|| {
            let logs = Arc::new(Mutex::new(Vec::new()));
            let sink = LogSink(Arc::clone(&logs));
            let _ = tracing_subscriber::fmt()
                .with_max_level(tracing::Level::WARN)
                .with_writer(sink)
                .without_time()
                .try_init();
            logs
        })
        .clone();

    LocalSet::new()
        .run_until(async {
            for (error, expected) in [
                (
                    HostError::NothingTyped("thalvi paste-keys probe".to_owned()),
                    1,
                ),
                (
                    HostError::Unsupported("thalvi paste-keys probe".to_owned()),
                    0,
                ),
            ] {
                logs.lock().unwrap().clear();
                let calls = Arc::new(Mutex::new(Vec::new()));
                let seen = Arc::clone(&calls);
                let failure = error.clone();
                let mut config = feed_config();
                config.gnome_paste = true;
                let script = FedRun::configured(
                    false,
                    false,
                    FedOptions {
                        config,
                        switches: HostSwitches {
                            paste_keys: Arc::new(move |on| {
                                seen.lock().unwrap().push(on);
                                Err(failure.clone())
                            }),
                            ..FedOptions::default().switches
                        },
                        ..FedOptions::default()
                    },
                );
                tokio::time::timeout(WAIT, async {
                    loop {
                        if !calls.lock().unwrap().is_empty() {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("the switch reached the host");
                script.stop().await;
                let warned = logs
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|line| line.contains("The paste-keys switch could not be set"))
                    .count();
                assert_eq!(warned, expected, "{error}");
            }
        })
        .await;
}

#[tokio::test]
async fn only_a_paste_with_learning_on_arms_a_probe() {
    let dir = std::env::temp_dir().join(format!("thalvi-learning-gate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let cases = [
        (
            "the switch on",
            r#"{"stt":{"learn_from_corrections":true}}"#,
            CaptureRoute::Paste,
            true,
        ),
        ("the switch off", "{}", CaptureRoute::Paste, false),
        (
            "a submit",
            r#"{"stt":{"learn_from_corrections":true}}"#,
            CaptureRoute::Submit,
            false,
        ),
    ];
    for (label, config, route, watches) in cases {
        let host = TestHost::watching(FieldSource::default());
        let (_, _, _, _, _enabled, _cancel) =
            settle_watching(host.clone(), config, &request(route, "cyber x2"), &dir).await;
        assert_eq!(host.calls().contains(&"watch_field"), watches, "{label}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_field_limit_is_kept_for_the_switch() {
    let dir = std::env::temp_dir().join(format!("thalvi-learning-limit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let host = TestHost::limit(thalvi_desktop::learn::FieldLimit::NoAccessibility);
    let (_, _, _, learning, _enabled, _cancel) = settle_watching(
        host.clone(),
        r#"{"stt":{"learn_from_corrections":true}}"#,
        &request(CaptureRoute::Paste, "cyber x2"),
        &dir,
    )
    .await;
    let view = learning.view();
    assert_eq!(
        view.limit.as_deref(),
        Some("Thalvi can't reach this desktop's accessibility service."),
        "{view:?}"
    );
    assert_eq!(view.suggestions, Vec::new());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_newer_delivery_stops_the_watch_already_running() {
    let dir = std::env::temp_dir().join(format!("thalvi-learning-cancel-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let source = FieldSource::default();
    source.text("before cyber x2 after");
    for _ in 0..1000 {
        source.text("before Cybrex2 after");
    }
    let host = TestHost::watching(source.clone());
    let (_, _, _, learning, _enabled, mut cancel) = settle_watching(
        host,
        r#"{"stt":{"learn_from_corrections":true}}"#,
        &request(CaptureRoute::Paste, "cyber x2"),
        &dir,
    )
    .await;
    let mut changed = learning.changed();
    let before = *changed.borrow_and_update();
    // `Runner::capture` calls this before the next delivery is admitted.
    stop_watch(&mut cancel);
    assert!(
        cancel.is_none(),
        "the newer delivery took the old watch's cancel"
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            changed.changed().await.expect("the watch is still alive");
            if *changed.borrow_and_update() > before {
                return;
            }
        }
    })
    .await
    .expect("the older watch stopped when the newer capture arrived");
    assert!(
        source.reads() < 1000,
        "the watch did not run to its five-minute limit"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A learning watch held at a gate, with the runner and stores its effects are read from.
struct GatedWatch {
    on: DesktopConfig,
    link: EngineLink,
    runner: Runner<NoticeRig>,
    delivery: Arc<Delivery<TestHost>>,
    history: Arc<History>,
    drafts: Arc<Drafts>,
    learning: Arc<Learning>,
    recorder: Recorder,
    changed: watch::Receiver<u64>,
    waiting: oneshot::Receiver<()>,
    release: std::sync::mpsc::Sender<()>,
}

impl GatedWatch {
    fn new(dir: &std::path::Path, at_probe: bool) -> Self {
        let mut on =
            DesktopConfig::from_json_str(r#"{"stt":{"learn_from_corrections":true}}"#).unwrap();
        on.recordings.metrics = true;
        let source = FieldSource::default();
        source.text("before Cyber X2 after");
        source.text("before Cybrex2 after");
        source.end(thalvi_desktop::learn::FieldEnd::FocusLeft);
        let (gate, waiting, release) = FieldGate::at(at_probe);
        let delivery = Arc::new(Delivery::new(TestHost::gated(source, gate)));
        let recorder = Recorder::in_dir(on.recordings, dir.join("metrics")).unwrap();
        let (link, ends, _) = EngineLink::wire(&on, false);
        let history = Arc::new(History::at(dir.join("history.json")));
        let drafts = Arc::new(Drafts::default());
        let learning = Arc::new(Learning::default());
        let changed = learning.changed();
        let mut runner = Runner::new(
            on.clone(),
            Arc::clone(&delivery),
            ends.control,
            ends.publisher,
            ends.level,
            ends.audio,
            Shared {
                rig: NoticeRig,
                key: ends.key,
                quitting: ends.quitting,
                history: Arc::clone(&history),
                drafts: Arc::clone(&drafts),
                feeding: ends.feeding,
                paused: false,
                last_writing_window: ends.last_writing_window,
                learning: Arc::clone(&learning),
                watch_enabled: ends.watch_enabled,
                learn_fields: ends.learn_fields,
                paste_keys: ends.paste_keys,
            },
        );
        runner.set_learning(true);
        Self {
            on,
            link,
            runner,
            delivery,
            history,
            drafts,
            learning,
            recorder,
            changed,
            waiting,
            release,
        }
    }

    async fn apply(&mut self, label: &str, retune: bool) {
        let change = if retune {
            let mut settings = DesktopConfig::from_json_str(
                r#"{"stt":{"learn_from_corrections":true},"history":{"limit":5}}"#,
            )
            .unwrap();
            settings.recordings.metrics = true;
            settings
        } else {
            let mut off = self.on.clone();
            off.stt.learn_from_corrections = false;
            off
        };
        self.link.send(Control::Apply(Box::new(change)));
        let control = self.runner.control.recv().await.unwrap();
        tokio::time::timeout(WAIT, Box::pin(self.runner.handle(control)))
            .await
            .expect("the runner applied the change without a rebuild");
        assert_eq!(
            self.runner.config.stt.learn_from_corrections, retune,
            "{label}: the switch was applied"
        );
        if !retune {
            let on = self.on.clone();
            self.link.send(Control::Apply(Box::new(on)));
            let control = self.runner.control.recv().await.unwrap();
            tokio::time::timeout(WAIT, Box::pin(self.runner.handle(control)))
                .await
                .expect("the runner applied the change without a rebuild");
            assert!(self.runner.config.stt.learn_from_corrections, "{label}");
        }
    }
}

#[tokio::test]
async fn turning_learning_off_and_on_ends_a_blocked_watch_but_a_settings_change_keeps_it() {
    // (label, gate the probe rather than a field read, apply only an unrelated setting)
    let mut observations = Vec::new();
    for (label, at_probe, retune) in [
        ("probe; off then on", true, false),
        ("in-flight read; off then on", false, false),
        ("probe; settings change", true, true),
    ] {
        let dir = std::env::temp_dir().join(format!(
            "thalvi-learning-switch-watch-{}-{at_probe}-{retune}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let mut watch = GatedWatch::new(&dir, at_probe);
        let bound = watch.delivery.bind(&watch.recorder).await;
        let outcome = request(CaptureRoute::Paste, "Cyber X2");
        let finished = Settling {
            delivery: &watch.delivery,
            history: &watch.history,
            drafts: &watch.drafts,
            config: &watch.runner.config,
            recorder: &watch.recorder,
            learning: &watch.learning,
            watch_enabled: &watch.runner.watch_enabled,
            watch_cancel: &mut watch.runner.watch_cancel,
        }
        .settle(
            &outcome,
            None,
            false,
            &bound,
            &mut watch.runner.key,
            |_, _| {},
        )
        .await;
        assert!(
            finished.expect("the paste was delivered").delivered,
            "{label}"
        );
        tokio::time::timeout(WAIT, &mut watch.waiting)
            .await
            .expect("the watch reached the gate")
            .expect("the gate is live");

        watch.apply(label, retune).await;

        watch.release.send(()).unwrap();
        tokio::time::timeout(WAIT, watch.changed.changed())
            .await
            .expect("the watch ended")
            .expect("the learning store is live");
        let entry = tokio::time::timeout(WAIT, async {
            loop {
                if let Some(entry) = watch.history.list().unwrap().into_iter().next() {
                    return entry;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the paste was stored in History");
        let draft = watch.drafts.view().expect("the draft is shown");
        watch.recorder.finish().await;
        let events = recorded_events(&dir.join("metrics"), Event::FieldWatch);
        assert_eq!(events.len(), 1, "{label}");
        let suggestions: Vec<_> = watch
            .learning
            .view()
            .suggestions
            .into_iter()
            .map(|suggestion| suggestion.word)
            .collect();
        observations.push((
            label,
            retune,
            entry.corrected,
            draft.corrected,
            events[0]["outcome"].as_str().map(str::to_owned),
            suggestions,
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
    for (label, retune, history, draft, outcome, suggestions) in observations {
        let corrected = retune.then_some("Cybrex2");
        assert_eq!(history.as_deref(), corrected, "{label}: History");
        assert_eq!(draft.as_deref(), corrected, "{label}: the draft");
        assert_eq!(
            outcome.as_deref(),
            Some(if retune { "corrected" } else { "ended:cancel" }),
            "{label}"
        );
        assert_eq!(
            suggestions,
            corrected.into_iter().map(str::to_owned).collect::<Vec<_>>(),
            "{label}"
        );
    }
}

#[tokio::test]
async fn a_capture_with_text_is_kept_once_and_reaches_no_host_when_a_control_ended_it() {
    use thalvi_desktop::draft::DraftOutcome;
    use thalvi_desktop::history::Outcome;

    // (outcome, ended, host calls, history outcome, window, draft outcome)
    type Case = (
        CaptureOutcome,
        bool,
        Vec<&'static str>,
        Outcome,
        Option<&'static str>,
        Option<DraftOutcome>,
    );
    let cases: Vec<Case> = vec![
        (
            request(CaptureRoute::Paste, "hello world"),
            false,
            vec!["deliver"],
            Outcome::Accepted,
            Some("Editor"),
            Some(DraftOutcome::Delivered),
        ),
        (
            request(CaptureRoute::Paste, "hello world"),
            true,
            vec![],
            Outcome::Cancelled,
            Some("Editor"),
            Some(DraftOutcome::Cancelled),
        ),
        (
            request(CaptureRoute::Submit, "hello world"),
            true,
            vec![],
            Outcome::Cancelled,
            Some("Editor"),
            Some(DraftOutcome::Cancelled),
        ),
        // A task's text is a command: kept in the history, never offered as a draft.
        (
            request(CaptureRoute::Task, "open the docs"),
            true,
            vec![],
            Outcome::Cancelled,
            None,
            None,
        ),
        (
            CaptureOutcome::Cancelled {
                dictated: Some("hello world".to_owned()),
            },
            true,
            vec![],
            Outcome::Cancelled,
            Some("Editor"),
            Some(DraftOutcome::Cancelled),
        ),
        // The clipboard is a host action too: a failed capture's text is not copied.
        (
            CaptureOutcome::Failed {
                error: thalvi_desktop::engine::CaptureError::MicStopped,
                recoverable_text: Some("hello world".to_owned()),
            },
            true,
            vec![],
            Outcome::Failed,
            Some("Editor"),
            Some(DraftOutcome::Failed),
        ),
    ];
    for (case, (outcome, ended, calls, history, window, draft)) in cases.into_iter().enumerate() {
        let label = format!("case {case}: {outcome:?}, ended {ended}");
        let (finished, seen, entries, view) = settled(&outcome, ended, 1).await;
        assert_eq!(finished.is_some(), !ended, "{label}");
        assert_eq!(seen, calls, "{label}");
        assert_eq!(entries.len(), 1, "{label}");
        assert_eq!(entries[0].outcome, history, "{label}");
        assert_eq!(entries[0].target.as_deref(), window, "{label}");
        assert_eq!(view.as_ref().map(|view| view.outcome), draft, "{label}");
        if let Some(view) = view {
            assert_eq!(view.id, 1, "{label}: offered once");
            assert_eq!(view.original, "hello world", "{label}");
        }
    }
}

#[test]
fn only_a_capture_that_was_not_delivered_fails_as_a_delivery() {
    let finished = |delivered| Finished {
        delivered,
        maybe_partial: false,
        notice: "Done.".to_owned(),
        headline: "Done".to_owned(),
        causes: Vec::new(),
        task_target: None,
        field: None,
    };
    assert_eq!(
        delivered(
            Some(finished(false)),
            Some(CaptureRoute::Paste),
            FailureKind::Delivery
        ),
        Mode::Failed(Failure {
            notice: "Done.".to_owned(),
            headline: "Done".to_owned(),
            causes: Vec::new(),
            kind: FailureKind::Delivery,
        }),
    );
    assert_eq!(
        delivered(
            Some(finished(true)),
            Some(CaptureRoute::Paste),
            FailureKind::Delivery
        ),
        Mode::Done {
            route: CaptureRoute::Paste,
            notice: "Done.".to_owned(),
        },
    );
}

#[test]
fn a_failed_capture_blames_the_recognizer_only_when_it_could_not_take_the_capture() {
    use thalvi_desktop::recognizer::SpeechSource;

    let speech = || SpeechSource::direct("Realtime", "ws://127.0.0.1:9".to_owned());
    let failed = |error| CaptureOutcome::Failed {
        error,
        recoverable_text: None,
    };
    for (case, outcome, expected) in [
        (
            "not ready",
            failed(CaptureError::NotReady {
                waited: Duration::from_secs(5),
                speech: speech(),
            }),
            FailureKind::Recognizer,
        ),
        (
            "downloading",
            failed(CaptureError::ModelDownloading {
                speech: speech(),
                percent: 40,
            }),
            FailureKind::Recognizer,
        ),
        (
            "microphone",
            failed(CaptureError::MicStopped),
            FailureKind::Delivery,
        ),
        (
            "accepted",
            CaptureOutcome::Cancelled { dictated: None },
            FailureKind::Delivery,
        ),
    ] {
        assert_eq!(undelivered(&outcome), expected, "{case}");
    }
}

#[test]
fn what_the_capture_told_is_kept_beside_the_result_and_not_lost_to_it() {
    let done = Mode::Done {
        route: CaptureRoute::Paste,
        notice: "Delivered.".to_owned(),
    };
    let failure = Failure {
        kind: FailureKind::Delivery,
        notice: "It failed.".to_owned(),
        headline: "Failed".to_owned(),
        causes: Vec::new(),
    };
    let note = || {
        Some("Cleanup failed: the chat model took too long. Used the words as heard.".to_owned())
    };
    assert_eq!(
        noted(done.clone(), note()),
        Mode::Done {
            route: CaptureRoute::Paste,
            notice:
                "Cleanup failed: the chat model took too long. Used the words as heard. Delivered."
                    .to_owned(),
        }
    );
    assert_eq!(
        noted(Mode::Failed(failure.clone()), note()),
        Mode::Failed(Failure {
            notice:
                "Cleanup failed: the chat model took too long. Used the words as heard. It failed."
                    .to_owned(),
            ..failure
        })
    );
    assert_eq!(
        noted(done.clone(), None),
        done,
        "nothing told, nothing added"
    );
    assert_eq!(
        noted(Mode::Idle, note()),
        Mode::Idle,
        "a cancelled capture shows nothing"
    );
}

#[test]
fn presses_that_started_nothing_are_told_without_replacing_the_result() {
    let failure = |notice: &str| Failure {
        kind: FailureKind::Other,
        notice: notice.to_owned(),
        headline: "Nothing was pasted".to_owned(),
        causes: vec!["cause".to_owned()],
    };
    let done = Mode::Done {
        route: CaptureRoute::Paste,
        notice: "Delivered.".to_owned(),
    };
    assert_eq!(
        told(done.clone(), &[]),
        done,
        "nothing ignored, nothing told"
    );
    assert_eq!(
        told(
            done,
            &[Refusal::Delivering, Refusal::Capturing, Refusal::Delivering]
        ),
        Mode::Done {
            route: CaptureRoute::Paste,
            notice: format!(
                "Delivered. {} {}",
                Refusal::Delivering.notice(),
                Refusal::Capturing.notice()
            ),
        },
        "each reason once, the delivery still reported"
    );
    assert_eq!(
        told(Mode::Failed(failure("It failed.")), &[Refusal::TooQuick]),
        Mode::Failed(Failure {
            kind: FailureKind::Other,
            notice: format!("It failed. {}", Refusal::TooQuick.notice()),
            ..failure("")
        }),
    );
    assert_eq!(
        told(Mode::Idle, &[Refusal::Capturing]),
        Mode::Failed(Failure {
            kind: FailureKind::Other,
            notice: Refusal::Capturing.notice().to_owned(),
            headline: "Dictating — key ignored".to_owned(),
            causes: Vec::new(),
        }),
        "a cancelled capture has no result to add to"
    );
}

#[tokio::test(start_paused = true)]
async fn the_latest_listening_request_wins_and_settings_wait_for_the_end() {
    let config = DesktopConfig::from_json_str("{}").unwrap();
    let (outcome, requests, _) = run(
        vec![],
        vec![
            Control::SetListening(false),
            Control::Apply(Box::new(config.clone())),
            Control::SetListening(true),
        ],
    )
    .await;
    assert_eq!(outcome, Some("cancelled"));
    assert!(!requests.listening_off, "the later resume is the request");
    assert_eq!(requests.pending, Some(config));

    let (_, requests, _) = run(
        vec![],
        vec![Control::SetListening(true), Control::SetListening(false)],
    )
    .await;
    assert!(requests.listening_off);
}

#[tokio::test(start_paused = true)]
async fn a_second_toggle_changes_the_intent_without_reviving_a_cancelled_capture() {
    // Both toggles land before the capture starts: nothing starts, and the intent is on again.
    let (outcome, requests, started) = run(
        vec![Control::ToggleListening, Control::ToggleListening],
        vec![],
    )
    .await;
    assert_eq!(outcome, None, "a cancelled capture delivers nothing");
    assert!(!started);
    assert!(
        !requests.listening_off,
        "the second toggle is the latest intent"
    );

    // Both toggles land during the capture: the first cancels it, the second only
    // changes the intent, so the cancelled outcome still is not a delivery to resume.
    let (outcome, requests, started) = run(
        vec![],
        vec![Control::ToggleListening, Control::ToggleListening],
    )
    .await;
    assert_eq!(outcome, Some("cancelled"));
    assert!(started);
    assert!(!requests.listening_off);

    let (outcome, requests, _) = run(vec![], vec![Control::ToggleListening]).await;
    assert_eq!(outcome, Some("cancelled"));
    assert!(requests.listening_off, "one toggle during a capture pauses");
}

struct NoticeRig;

impl Rig for NoticeRig {
    type Recognizer = Chosen;
    type Wake = WakeEngine;
    type Cues = CpalCuePlayer;
    type Input = Microphone;
    type Host = TestHost;

    async fn load(
        &self,
        _: &DesktopConfig,
        _: &InputGate,
        _: &Arc<Publisher>,
    ) -> Result<Loaded<Self>, Failure> {
        std::future::pending().await
    }

    fn input(&self, _: InputGate, _: Option<String>, _: Metrics) -> Microphone {
        panic!("notice controls do not open a microphone")
    }
}

#[tokio::test]
async fn working_hold_keys_clear_the_shown_or_pending_failure_without_ending_a_capture() {
    let config = DesktopConfig::from_json_str("{}").unwrap();
    let (link, ends, _) = EngineLink::wire(&config, false);
    let publisher = ends.publisher;
    publisher.mode(Mode::Idle);
    let mut runner = Runner::new(
        config,
        Arc::new(Delivery::new(TestHost::default())),
        ends.control,
        Arc::clone(&publisher),
        ends.level,
        ends.audio,
        Shared {
            rig: NoticeRig,
            key: ends.key,
            quitting: ends.quitting,
            history: Arc::new(History::at("unused-history")),
            drafts: Arc::new(Drafts::default()),
            feeding: ends.feeding,
            paused: false,
            last_writing_window: ends.last_writing_window,
            learning: ends.learning,
            watch_enabled: ends.watch_enabled,
            learn_fields: ends.learn_fields,
            paste_keys: ends.paste_keys,
        },
    );
    for show in [true, false] {
        Box::pin(runner.handle(Control::HoldKeyFailed("Hyprland refused F9.".to_owned()))).await;
        if show {
            runner.open_microphone().await;
            runner.show_hold_problem();
            assert!(
                matches!(&publisher.view().mode, Mode::Failed(f) if f.headline == "Hold key unavailable")
            );
        }
        link.hold_problems()(HoldReport::Working);
        let control = runner.control.recv().await.unwrap();
        Box::pin(runner.handle(control)).await;
        assert!(
            runner.hold_problem.is_none(),
            "recovery clears a pending hold failure"
        );
        assert_eq!(
            publisher.view().mode,
            Mode::Idle,
            "recovery clears a shown hold failure"
        );
    }
    runner.hold_problem = Some("Hyprland refused F9.".to_owned());
    link.hold_problems()(HoldReport::Working);
    runner.open_microphone().await;
    assert!(
        runner.hold_problem.is_none(),
        "queued recovery clears the earlier pending failure"
    );

    let other = Mode::Failed(Failure {
        kind: FailureKind::Other,
        headline: "Another failure".to_owned(),
        notice: "Keep this.".to_owned(),
        causes: Vec::new(),
    });
    publisher.mode(other.clone());
    Box::pin(runner.handle(Control::HoldKeyFailed("Hyprland refused F9.".to_owned()))).await;
    runner.show_hold_problem();
    assert_eq!(
        publisher.view().mode,
        other,
        "a pending hold warning must wait while another failure is visible"
    );
    Box::pin(runner.handle(Control::HoldKeyWorks)).await;
    assert_eq!(
        publisher.view().mode,
        other,
        "unrelated failures stay visible"
    );

    let mut requests = Requests::default();
    assert!(!requests.take(Some(Control::HoldKeyFailed(
        "Hyprland refused F9.".to_owned()
    ))));
    assert!(
        !requests.take(Some(Control::HoldKeyWorks)),
        "recovery does not end the capture"
    );
    assert!(!requests.ended);
    assert_eq!(
        requests.hold_problem, None,
        "recovery clears a failure pending during capture"
    );
}

#[test]
fn a_refused_hold_key_is_kept_through_a_capture_and_told_in_plain_words() {
    let (sender, mut control) = mpsc::unbounded_channel();
    sender
        .send(Control::HoldKeyFailed(
            "Windows refused the hook.".to_owned(),
        ))
        .unwrap();
    let mut requests = Requests::default();
    assert!(
        !requests.read_queued(&mut control),
        "it does not end a capture"
    );
    assert_eq!(
        requests.hold_problem.as_deref(),
        Some("Windows refused the hook.")
    );
    let failure = hold_failure("Windows refused the hook.".to_owned());
    assert_eq!(
        (failure.notice.as_str(), failure.headline.as_str()),
        ("Windows refused the hook.", "Hold key unavailable")
    );
}

#[test]
fn listening_requests_queued_before_the_microphone_opens_settle_on_the_latest_one() {
    let config = DesktopConfig::from_json_str("{}").unwrap();
    for (listening_off, queued, expected) in [
        (false, vec![Control::ToggleListening], true),
        (
            false,
            vec![Control::ToggleListening, Control::ToggleListening],
            false,
        ),
        (true, vec![Control::ToggleListening], false),
        (
            false,
            vec![Control::SetListening(false), Control::ToggleListening],
            false,
        ),
        (
            false,
            vec![Control::ToggleListening, Control::SetListening(true)],
            false,
        ),
        (true, vec![Control::SetListening(true)], false),
        (
            false,
            vec![Control::SetListening(false), Control::SetListening(false)],
            true,
        ),
        (
            true,
            vec![Control::SetListening(true), Control::SetListening(true)],
            false,
        ),
    ] {
        let label = format!("off={listening_off} {queued:?}");
        let (sender, mut control) = mpsc::unbounded_channel();
        for message in queued {
            sender.send(message).unwrap();
        }
        let mut requests = Requests {
            listening_off,
            ..Requests::default()
        };
        requests.read_queued(&mut control);
        assert_eq!(requests.listening_off, expected, "{label}");
        assert!(!requests.quit, "{label}");
    }

    let (sender, mut control) = mpsc::unbounded_channel();
    sender
        .send(Control::Apply(Box::new(config.clone())))
        .unwrap();
    sender.send(Control::Quit).unwrap();
    let mut requests = Requests::default();
    assert!(requests.read_queued(&mut control), "a queued quit ends it");
    assert!(requests.quit);
    assert_eq!(requests.pending, Some(config));
}

#[tokio::test(start_paused = true)]
async fn a_level_that_arrives_after_the_microphone_closed_or_paused_stays_zero() {
    LocalSet::new()
        .run_until(a_level_forwarding_follows_the_open_microphone())
        .await;
}

async fn a_level_forwarding_follows_the_open_microphone() {
    let (state_tx, state) = watch::channel(EngineState::Listening);
    let (engine_level_tx, engine_level) = watch::channel(0.0_f32);
    let (level_tx, mut level) = watch::channel(0.0_f32);
    let (status_tx, _status) = watch::channel(Status::Paused);
    let (audio_tx, audio) = watch::channel(AudioStatus {
        selected: None,
        active: Some("USB Mic".to_owned()),
        paused: false,
        problem: None,
    });
    let following = tokio::task::spawn_local(follow(
        state,
        engine_level,
        Publisher::new(status_tx, EndingPauses::default()),
        Arc::new(level_tx),
        audio,
    ));

    engine_level_tx.send_replace(0.8);
    tokio::time::timeout(Duration::from_secs(5), level.changed())
        .await
        .expect("the level was not forwarded")
        .unwrap();
    assert_eq!(
        *level.borrow(),
        0.8,
        "an open microphone forwards its level"
    );

    // What closing and pausing publish, before any pending engine level arrives.
    audio_tx.send_replace(AudioStatus {
        selected: None,
        active: None,
        paused: true,
        problem: None,
    });
    engine_level_tx.send_replace(0.9);
    tokio::time::timeout(Duration::from_secs(5), level.changed())
        .await
        .expect("the level was not forwarded")
        .unwrap();
    assert_eq!(
        *level.borrow(),
        0.0,
        "a pending level must not restore a paused meter"
    );

    audio_tx.send_replace(AudioStatus {
        selected: None,
        active: None,
        paused: false,
        problem: None,
    });
    engine_level_tx.send_replace(0.7);
    tokio::time::timeout(Duration::from_secs(5), level.changed())
        .await
        .expect("the level was not forwarded")
        .unwrap();
    assert_eq!(
        *level.borrow(),
        0.0,
        "a pending level must not restore a closed meter"
    );

    audio_tx.send_replace(AudioStatus {
        selected: None,
        active: Some("USB Mic".to_owned()),
        paused: false,
        problem: None,
    });
    engine_level_tx.send_replace(0.6);
    tokio::time::timeout(Duration::from_secs(5), level.changed())
        .await
        .expect("the level was not forwarded")
        .unwrap();
    assert_eq!(*level.borrow(), 0.6, "a reopened microphone forwards again");

    drop(state_tx);
    drop(engine_level_tx);
    following.await.unwrap();
}
#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_native_input_reports_the_open_microphone_and_closes_it_on_pause() {
    use std::io::Write;

    const TEST: &str =
        "runner::tests::the_native_input_reports_the_open_microphone_and_closes_it_on_pause";
    const CHECKED: &str = "Checked the native input";
    if std::env::var_os("THALVI_PRIVATE_ALSA_TEST").is_some() {
        let microphone =
            Microphone::new(InputGate::default(), None, Recorder::disabled().metrics());
        assert_eq!(Input::active_name(&microphone), None);
        let (mut microphone, frames) = Input::open(microphone).await.unwrap();
        let _frames = frames.unwrap();
        assert_eq!(
            Input::active_name(&microphone),
            Some("Default Audio Device")
        );
        Input::pause(&mut microphone);
        assert_eq!(Input::active_name(&microphone), None);
        assert!(!microphone.is_open());

        Input::select(
            &mut microphone,
            Some("Thalvi test missing input".to_owned()),
        );
        let (_, frames) = Input::open(microphone).await.unwrap();
        assert!(
            frames.is_err(),
            "the unavailable input must not open the default"
        );
        println!("{CHECKED}");
        return;
    }

    // ALSA reads its configuration process-wide, so only the child gets a software input.
    let config = std::env::temp_dir().join(format!("thalvi-alsa-{}.conf", std::process::id()));
    std::fs::File::create_new(&config)
        .unwrap()
        .write_all(b"pcm.!default { type null }\n")
        .unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--nocapture"])
            .env("ALSA_CONFIG_PATH", &config)
            .env("THALVI_PRIVATE_ALSA_TEST", "1")
            .kill_on_drop(true)
            .output(),
    )
    .await;
    std::fs::remove_file(config).unwrap();
    let result = result.expect("the native input test finished").unwrap();
    let stdout = String::from_utf8_lossy(&result.stdout);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        result.status.success() && stdout.contains(CHECKED),
        "{stdout}\n{stderr}"
    );
}

/// A microphone the test can leave missing, and the fakes the runner listens through.
struct MicLab {
    opens: Rc<Cell<u32>>,
    missing: Rc<Cell<bool>>,
    /// The open stream, so a test can fail the microphone under the runner.
    feed: Rc<RefCell<Option<thalvi_desktop::engine::fakes::FrameFeed>>>,
    wake: RefCell<Option<thalvi_desktop::engine::fakes::FakeWake>>,
    recognizer: RefCell<Option<thalvi_desktop::recognizer::FakeRecognizer>>,
    cues: RefCell<Option<thalvi_desktop::engine::fakes::FakeCuePlayer>>,
    local: Option<Arc<dyn Preload>>,
    recorder: RefCell<Option<Recorder>>,
    pause_on_rebuild: Option<mpsc::UnboundedSender<Control>>,
    cancel_on_audio_error: Option<mpsc::UnboundedSender<Control>>,
    /// Holds the first open of the microphone until the test sends.
    first_open: Rc<RefCell<Option<oneshot::Receiver<()>>>>,
}

struct LabMic {
    gate: InputGate,
    opens: Rc<Cell<u32>>,
    missing: Rc<Cell<bool>>,
    selected: Option<String>,
    active: Option<String>,
    /// Holds the fake stream open; no room audio goes through it.
    feed: Rc<RefCell<Option<thalvi_desktop::engine::fakes::FrameFeed>>>,
    cancel_on_audio_error: Option<mpsc::UnboundedSender<Control>>,
    first_open: Rc<RefCell<Option<oneshot::Receiver<()>>>>,
}

impl Rig for MicLab {
    type Recognizer = thalvi_desktop::recognizer::FakeRecognizer;
    type Wake = thalvi_desktop::engine::fakes::FakeWake;
    type Cues = thalvi_desktop::engine::fakes::FakeCuePlayer;
    type Input = LabMic;
    type Host = TestHost;

    fn load(
        &self,
        _: &DesktopConfig,
        _: &InputGate,
        _: &Arc<Publisher>,
    ) -> impl Future<Output = Result<Loaded<Self>, Failure>> {
        use thalvi_desktop::engine::fakes::{FakeCuePlayer, FakeWake};
        use thalvi_desktop::recognizer::FakeRecognizer;

        let (recognizer, wake, cues) = if let Some(first) = self.recognizer.borrow_mut().take() {
            (
                first,
                self.wake.borrow_mut().take().unwrap(),
                self.cues.borrow_mut().take().unwrap(),
            )
        } else {
            self.pause_on_rebuild
                .as_ref()
                .expect("unexpected rebuild")
                .send(Control::SetListening(false))
                .unwrap();
            (
                FakeRecognizer::new().0,
                FakeWake::new().0,
                FakeCuePlayer::new().0,
            )
        };
        std::future::ready(Ok(Loaded {
            recognizer,
            wake,
            cues,
            recorder: self
                .recorder
                .borrow_mut()
                .take()
                .unwrap_or_else(Recorder::disabled),
            http: reqwest::Client::new(),
            chat: None,
            local: self.local.clone(),
        }))
    }

    fn input(&self, gate: InputGate, selected: Option<String>, _: Metrics) -> LabMic {
        LabMic {
            gate,
            opens: Rc::clone(&self.opens),
            missing: Rc::clone(&self.missing),
            selected,
            active: None,
            feed: Rc::clone(&self.feed),
            cancel_on_audio_error: self.cancel_on_audio_error.clone(),
            first_open: Rc::clone(&self.first_open),
        }
    }
}

impl Input for LabMic {
    type Frames = LabFrames;

    fn active_name(&self) -> Option<&str> {
        self.active.as_deref()
    }

    fn select(&mut self, selected: Option<String>) {
        self.selected = selected;
    }

    fn pause(&mut self) {
        self.active = None;
        *self.feed.borrow_mut() = None;
    }

    async fn open(self) -> Result<(Self, Result<Self::Frames, Failure>), Failure> {
        let held = self.first_open.borrow_mut().take();
        if let Some(held) = held {
            held.await.unwrap();
        }
        Ok(self.open_stream())
    }

    fn replace(
        self,
    ) -> impl Future<Output = Result<(Self, Result<Self::Frames, Failure>), Failure>> {
        std::future::ready(Ok(self.open_stream()))
    }
}

impl LabMic {
    fn open_stream(mut self) -> (Self, Result<LabFrames, Failure>) {
        self.opens.set(self.opens.get() + 1);
        if self.missing.get() {
            self.active = None;
            *self.feed.borrow_mut() = None;
            return (
                self,
                Err(Failure::of(&thalvi_desktop::audio::AudioError::NoDevice)),
            );
        }
        let (frames, feed) = thalvi_desktop::engine::fakes::FakeFrames::new(&self.gate);
        self.active = Some(
            self.selected
                .clone()
                .unwrap_or_else(|| "Test microphone".to_owned()),
        );
        *self.feed.borrow_mut() = Some(feed);
        let frames = LabFrames {
            frames,
            cancel_on_audio_error: self.cancel_on_audio_error.clone(),
        };
        (self, Ok(frames))
    }
}

struct LabFrames {
    frames: thalvi_desktop::engine::fakes::FakeFrames,
    cancel_on_audio_error: Option<mpsc::UnboundedSender<Control>>,
}

impl FrameSource for LabFrames {
    async fn next(
        &mut self,
    ) -> Result<thalvi_desktop::frame::Queued, thalvi_desktop::audio::AudioError> {
        let next = self.frames.next().await;
        if next.is_err()
            && let Some(control) = self.cancel_on_audio_error.take()
        {
            control.send(Control::Cancel).unwrap();
        }
        next
    }
}

fn spoken_clip() -> Clip {
    use thalvi_desktop::frame::FRAME_SAMPLES;
    let mut frames = Vec::new();
    for n in 0..8 {
        let mut frame = [0_i16; FRAME_SAMPLES];
        if n < 8 {
            for (i, sample) in frame.iter_mut().enumerate() {
                let phase = (n * FRAME_SAMPLES + i) % 114;
                let slope = if phase < 28 {
                    i32::try_from(phase).unwrap() * 80
                } else if phase < 57 {
                    i32::try_from(57 - phase).unwrap() * 80
                } else if phase < 85 {
                    -i32::try_from(phase - 57).unwrap() * 80
                } else {
                    -i32::try_from(114 - phase).unwrap() * 80
                };
                *sample = i16::try_from(slope).unwrap();
            }
        }
        frames.push(frame);
    }
    Clip::from_frames(frames)
}

fn feed_config() -> DesktopConfig {
    DesktopConfig::from_json_str(r#"{"ending_pause":{"paste":0},"history":{"enabled":false}}"#)
        .unwrap()
}

struct FedRun {
    link: EngineLink,
    running: tokio::task::JoinHandle<()>,
    wake: thalvi_desktop::engine::fakes::WakeControl,
    server: thalvi_desktop::recognizer::FakeControl,
    opens: Rc<Cell<u32>>,
    feed: Rc<RefCell<Option<thalvi_desktop::engine::fakes::FrameFeed>>>,
    host_calls: Arc<Mutex<Vec<&'static str>>>,
    texts: Arc<Mutex<Vec<String>>>,
    status: watch::Receiver<Status>,
    audio: watch::Receiver<AudioStatus>,
    feeding: watch::Receiver<bool>,
}

struct FedOptions {
    config: DesktopConfig,
    history: Arc<History>,
    recorder: Recorder,
    local: Option<Arc<dyn Preload>>,
    pause_on_rebuild: bool,
    cancel_on_audio_error: bool,
    first_open: Option<oneshot::Receiver<()>>,
    announcer: Option<Arc<dyn StatusAnnouncer>>,
    switches: HostSwitches,
}

impl Default for FedOptions {
    fn default() -> Self {
        Self {
            config: feed_config(),
            history: Arc::new(History::at("unused-scripted-feed")),
            recorder: Recorder::disabled(),
            local: None,
            pause_on_rebuild: false,
            cancel_on_audio_error: false,
            first_open: None,
            announcer: None,
            switches: HostSwitches {
                learn_fields: Arc::new(|_| Ok(())),
                paste_keys: Arc::new(|_| Ok(())),
            },
        }
    }
}

impl FedRun {
    fn start(missing: bool, paused: bool) -> Self {
        Self::configured(missing, paused, FedOptions::default())
    }

    fn configured(missing: bool, paused: bool, options: FedOptions) -> Self {
        use thalvi_desktop::cues::Cue;
        use thalvi_desktop::engine::fakes::{FakeCuePlayer, FakeWake};
        use thalvi_desktop::recognizer::FakeRecognizer;

        let (wake_detector, wake) = FakeWake::new();
        let (recognizer, server) = FakeRecognizer::new();
        let (cues, cue_control) = FakeCuePlayer::new();
        for cue in [
            Cue::Wake,
            Cue::Provisional,
            Cue::Accepted,
            Cue::Cancelled,
            Cue::Error,
        ] {
            cue_control.set_length(cue, Duration::ZERO);
        }
        let opens = Rc::new(Cell::new(0));
        let feed = Rc::new(RefCell::new(None));
        let (link, ends, _) = EngineLink::wire_with(
            &options.config,
            paused,
            options.announcer,
            Arc::new(Learning::default()),
            options.switches,
        );
        let lab = MicLab {
            opens: Rc::clone(&opens),
            missing: Rc::new(Cell::new(missing)),
            feed: Rc::clone(&feed),
            wake: RefCell::new(Some(wake_detector)),
            recognizer: RefCell::new(Some(recognizer)),
            cues: RefCell::new(Some(cues)),
            local: options.local,
            recorder: RefCell::new(Some(options.recorder)),
            pause_on_rebuild: options.pause_on_rebuild.then(|| link.control.clone()),
            cancel_on_audio_error: options.cancel_on_audio_error.then(|| link.control.clone()),
            first_open: Rc::new(RefCell::new(options.first_open)),
        };
        let host_calls = Arc::new(Mutex::new(Vec::new()));
        let texts = Arc::new(Mutex::new(Vec::new()));
        let host = TestHost(
            Arc::clone(&host_calls),
            Arc::clone(&texts),
            Arc::new(Mutex::new(None)),
            Arc::new(Mutex::new(None)),
        );
        let status = link.status_updates();
        let audio = link.audio_updates();
        let feeding = link.feeding_updates();
        let running = tokio::task::spawn_local(ends.run(
            options.config,
            paused,
            lab,
            Arc::new(Delivery::new(host)),
            options.history,
            Arc::new(Drafts::default()),
        ));
        Self {
            link,
            running,
            wake,
            server,
            opens,
            feed,
            host_calls,
            texts,
            status,
            audio,
            feeding,
        }
    }

    /// Fails the open microphone's stream, as a device unplugged while listening.
    fn fail_microphone(&self, error: thalvi_desktop::audio::AudioError) {
        self.feed
            .borrow()
            .as_ref()
            .expect("the microphone was not open")
            .fail(error);
    }

    fn missing_mic(&self) -> bool {
        matches!(
            &*self.status.borrow(),
            Status::Failed { notice, .. } if notice.contains("No microphone was found")
        )
    }

    fn pasted(&self) -> Vec<String> {
        self.texts.lock().unwrap().clone()
    }

    async fn checkpoint(&self) {
        let (reply, done) = oneshot::channel();
        self.link.send(Control::RestartIfIdle(Restart::new(
            |_| Err("Observation only.".to_owned()),
            reply,
        )));
        let stopped = tokio::time::timeout(WAIT, done)
            .await
            .expect("the runner did not answer the checkpoint")
            .unwrap();
        assert!(matches!(stopped, Stop::Busy | Stop::Refused(_)));
    }

    async fn stop(self) {
        self.link.send(Control::Quit);
        tokio::time::timeout(WAIT, self.running)
            .await
            .expect("the runner did not stop after quit")
            .unwrap();
    }
}

async fn yield_until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..200 {
        if done() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("{what}");
}

/// Lets the paused clock run until `done`, failing after 6.4 s of it; the clock holds still
/// while a host call runs on the blocking pool, so a slow thread cannot use up the budget.
async fn pump_until(what: &str, mut done: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_millis(6_400), async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

/// A rig whose wake model loads only once `cached` says its file is there, recording every
/// model a build was asked to load.
struct WakeLab {
    opens: Rc<Cell<u32>>,
    cached: Rc<Cell<bool>>,
    loaded: Rc<RefCell<Vec<thalvi_desktop::wake::HeadModel>>>,
}

impl Rig for WakeLab {
    type Recognizer = thalvi_desktop::recognizer::FakeRecognizer;
    type Wake = thalvi_desktop::engine::fakes::FakeWake;
    type Cues = thalvi_desktop::engine::fakes::FakeCuePlayer;
    type Input = LabMic;
    type Host = TestHost;

    fn load(
        &self,
        config: &DesktopConfig,
        _: &InputGate,
        _: &Arc<Publisher>,
    ) -> impl Future<Output = Result<Loaded<Self>, Failure>> {
        use thalvi_desktop::wake::HeadModel;

        let head = config.wake.capture().model.clone();
        self.loaded.borrow_mut().push(head.clone());
        if head == HeadModel::Catalog(CatalogHead::HeyMycroft) && !self.cached.get() {
            return std::future::ready(Err(Failure::of(&thalvi_desktop::wake::WakeError::Load {
                model: "Hey Mycroft".to_owned(),
                reason: "the model is not downloaded".to_owned(),
            })));
        }
        let (wake, _) = thalvi_desktop::engine::fakes::FakeWake::new();
        let (recognizer, _) = thalvi_desktop::recognizer::FakeRecognizer::new();
        let (cues, _) = thalvi_desktop::engine::fakes::FakeCuePlayer::new();
        std::future::ready(Ok(Loaded {
            recognizer,
            wake,
            cues,
            recorder: Recorder::disabled(),
            http: reqwest::Client::new(),
            chat: None,
            local: None,
        }))
    }

    fn input(&self, gate: InputGate, selected: Option<String>, _: Metrics) -> LabMic {
        LabMic {
            gate,
            opens: Rc::clone(&self.opens),
            missing: Rc::new(Cell::new(false)),
            selected,
            active: None,
            feed: Rc::new(RefCell::new(None)),
            cancel_on_audio_error: None,
            first_open: Rc::new(RefCell::new(None)),
        }
    }
}

async fn status_until(
    status: &mut watch::Receiver<Status>,
    what: &str,
    mut wanted: impl FnMut(&Status) -> bool,
) {
    tokio::time::timeout(WAIT, status.wait_for(|shown| wanted(shown)))
        .await
        .unwrap_or_else(|_| panic!("{what}"))
        .unwrap_or_else(|_| panic!("the runner stopped before {what}"));
}

#[tokio::test]
async fn lowering_the_history_limit_trims_saved_dictations_without_another_capture() {
    LocalSet::new()
        .run_until(async {
            let dir =
                std::env::temp_dir().join(format!("thalvi-runner-history-{}", std::process::id()));
            let history = Arc::new(History::at(dir.join("history.json")));
            let config = DesktopConfig::from_json_str("{}").unwrap();
            for words in ["old dictation", "new dictation"] {
                let capture = Capture::of(
                    &CaptureOutcome::Cancelled {
                        dictated: Some(words.to_owned()),
                    },
                    None,
                    None,
                )
                .unwrap();
                history.record(config.history, capture).unwrap();
            }
            let script = FedRun::configured(
                false,
                false,
                FedOptions {
                    config,
                    history: Arc::clone(&history),
                    ..FedOptions::default()
                },
            );
            let limited = DesktopConfig::from_json_str(r#"{"history":{"limit":1}}"#).unwrap();
            script.link.send(Control::Apply(Box::new(limited)));
            let remaining = tokio::time::timeout(WAIT, async {
                loop {
                    let entries = history.list().unwrap();
                    if entries.len() == 1 {
                        break entries;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await;
            script.stop().await;
            std::fs::remove_dir_all(dir).unwrap();
            assert_eq!(
                remaining.expect("lowering the history limit did not trim the saved history")[0]
                    .text,
                "new dictation"
            );
        })
        .await;
}

#[tokio::test]
async fn a_wake_head_downloaded_after_a_failed_load_takes_over_without_a_restart() {
    use thalvi_desktop::wake::HeadModel;

    LocalSet::new()
        .run_until(async {
            let dir =
                std::env::temp_dir().join(format!("thalvi-wake-retry-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let running = DesktopConfig::from_json_str(
                r#"{"wake":{"capture":{"model":"hey_thalvi"}},"history":{"enabled":false}}"#,
            )
            .unwrap();
            let selected = DesktopConfig::from_json_str(
                r#"{"wake":{"capture":{"model":"hey_mycroft"}},"history":{"enabled":false}}"#,
            )
            .unwrap();
            let cached = Rc::new(Cell::new(false));
            let loaded = Rc::new(RefCell::new(Vec::new()));
            let lab = WakeLab {
                opens: Rc::new(Cell::new(0)),
                cached: Rc::clone(&cached),
                loaded: Rc::clone(&loaded),
            };
            let (link, ends, _) = EngineLink::wire(&running, false);
            let mut status = link.status_updates();
            let saves = crate::app::SyncedConfig::new(
                crate::settings::Store::new(Some(dir.join("desktop.json"))).unwrap(),
                selected.clone(),
            );
            let engine = tokio::task::spawn_local(ends.run(
                running,
                false,
                lab,
                Arc::new(Delivery::new(TestHost::default())),
                Arc::new(History::at("unused-wake-retry")),
                Arc::new(Drafts::default()),
            ));
            status_until(&mut status, "listening starts", |shown| {
                matches!(shown, Status::Listening)
            })
            .await;

            link.send(Control::Apply(Box::new(selected)));
            status_until(&mut status, "the wake load fails", |shown| {
                matches!(
                    shown,
                    Status::Failed { headline, .. } if *headline == "Wake model can't be loaded"
                )
            })
            .await;

            cached.set(true);
            saves.wake_head_downloaded(CatalogHead::HeyMycroft, |config| {
                link.send(Control::Apply(Box::new(config.clone())));
            });
            status_until(&mut status, "the retried wake load listens", |shown| {
                matches!(shown, Status::Listening)
            })
            .await;

            let used = loaded.borrow().last().cloned();
            let shown = link.status();
            link.send(Control::Quit);
            engine.await.unwrap();
            let _ = std::fs::remove_dir_all(&dir);

            assert_eq!(
                used,
                Some(HeadModel::Catalog(CatalogHead::HeyMycroft)),
                "the downloaded head is in use"
            );
            assert_eq!(shown, Status::Listening, "the failed load is cleared");
        })
        .await;
}

async fn feed_result(mut ended: oneshot::Receiver<FeedEnd>) -> FeedEnd {
    for _ in 0..50 {
        match ended.try_recv() {
            Ok(end) => return end,
            Err(oneshot::error::TryRecvError::Empty) => {}
            Err(oneshot::error::TryRecvError::Closed) => return FeedEnd::Cancelled,
        }
        tokio::task::yield_now().await;
    }
    panic!("the feed did not finish");
}

/// `Ok` once a file is playing. `Err` is how a feed that never started ended.
async fn feed_started(
    ended: &mut oneshot::Receiver<FeedEnd>,
    feeding: &watch::Receiver<bool>,
) -> Result<(), FeedEnd> {
    for _ in 0..50 {
        if *feeding.borrow() {
            return Ok(());
        }
        match ended.try_recv() {
            Ok(end) => return Err(end),
            Err(oneshot::error::TryRecvError::Empty) => {}
            Err(oneshot::error::TryRecvError::Closed) => return Err(FeedEnd::Cancelled),
        }
        tokio::task::yield_now().await;
    }
    panic!("the feed neither started nor finished");
}

async fn capture_started(script: &mut FedRun) {
    tokio::time::timeout(
        Duration::from_secs(3),
        script
            .status
            .wait_for(|status| matches!(status, Status::Capturing { .. })),
    )
    .await
    .expect("the file never started a capture")
    .expect("the runner stopped");
    assert!(
        *script.feeding.borrow(),
        "capture did not start during the file"
    );
}

async fn deliver(script: &mut FedRun) {
    use thalvi_desktop::recognizer::RecognizerEvent;
    use thalvi_desktop::wake::WakeEvent;

    let prior_pastes = script.pasted().len();
    script.server.ready();
    script.wake.fire(WakeEvent::Capture);
    let (feed, mut ended) = Feed::new(spoken_clip());
    script.link.send(Control::Feed(feed));
    feed_started(&mut ended, &script.feeding)
        .await
        .unwrap_or_else(|end| panic!("the file was refused: {end:?}"));
    capture_started(script).await;
    script
        .server
        .emit(Ok(RecognizerEvent::Final("Hello paste that".to_owned())));
    pump_until("the file was not delivered", || {
        script.pasted().len() > prior_pastes
    })
    .await;
    pump_until("the file did not finish", || {
        matches!(
            ended.try_recv(),
            Ok(FeedEnd::Played) | Err(oneshot::error::TryRecvError::Closed)
        )
    })
    .await;
}

async fn pasted_twice(mut script: FedRun, mut ended: oneshot::Receiver<FeedEnd>, label: &str) {
    script
        .server
        .emit(Ok(thalvi_desktop::recognizer::RecognizerEvent::Final(
            "Hello paste that".to_owned(),
        )));
    pump_until(&format!("{label}: nothing was pasted"), || {
        script.pasted() == ["Hello"]
    })
    .await;
    pump_until(
        &format!("{label}: the microphone error did not return"),
        || script.missing_mic() && !*script.feeding.borrow(),
    )
    .await;
    assert!(script.audio.borrow().active.is_none(), "{label}");
    assert!(
        matches!(ended.try_recv(), Ok(FeedEnd::Played)),
        "{label}: {:?}",
        ended.try_recv()
    );
    // The same path accepts another file once the first has released.
    script.server.connect_again();
    deliver(&mut script).await;
    assert_eq!(script.pasted(), ["Hello", "Hello"], "{label}");
    pump_until(
        &format!("{label}: the microphone error did not return"),
        || script.missing_mic() && !*script.feeding.borrow(),
    )
    .await;
    assert!(script.audio.borrow().active.is_none(), "{label}");
    let opens = script.opens.get();
    tokio::time::advance(Duration::from_secs(1)).await;
    yield_until(&format!("{label}: the microphone was not retried"), || {
        script.opens.get() > opens
    })
    .await;
    assert_eq!(script.opens.get(), opens + 1, "{label}");
    script.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_fed_hold_announces_finishing_once_at_release_then_where_the_words_went() {
    use thalvi_desktop::recognizer::RecognizerEvent;

    use crate::announcement::tests::Spoken;

    for buffered in [true, false] {
        LocalSet::new()
            .run_until(async {
                let spoken = Spoken::default();
                let mut script = FedRun::configured(
                    false,
                    false,
                    FedOptions {
                        announcer: Some(Arc::new(spoken.clone())),
                        ..FedOptions::default()
                    },
                );
                yield_until("listening never started", || {
                    matches!(&*script.status.borrow(), Status::Listening)
                })
                .await;
                script.server.ready();
                if buffered {
                    script.server.buffer_audio();
                } else {
                    script.server.flushes_on_end();
                }
                let (feed, mut ended) = Feed::new(spoken_clip());
                script.link.send(Control::Feed(feed));
                feed_started(&mut ended, &script.feeding)
                    .await
                    .unwrap_or_else(|end| panic!("the file was refused: {end:?}"));
                let key = script.link.hold_input();
                key.set(true);
                capture_started(&mut script).await;
                assert!(
                    spoken.said().is_empty(),
                    "a screen reader spoke during the capture: {:?}",
                    spoken.said()
                );
                // The words are recognized the moment the key comes up: delivery follows at once.
                // Step the paused clock so the fed clip's three voice frames all arrive.
                for _ in 0..8 {
                    tokio::time::advance(Duration::from_millis(80)).await;
                    tokio::task::yield_now().await;
                }
                key.set(false);
                script
                    .server
                    .emit(Ok(RecognizerEvent::Final("Hello".to_owned())));
                if !buffered {
                    script.server.emit(Ok(RecognizerEvent::Ended));
                }
                pump_until("the hold was not pasted", || script.pasted() == ["Hello"]).await;
                status_until(&mut script.status, "the delivery was not shown", |status| {
                    matches!(status, Status::Done { .. })
                })
                .await;
                assert_eq!(
                    spoken.said(),
                    ["Finishing", "Sent to Editor"],
                    "buffered: {buffered}"
                );
                script.stop().await;
            })
            .await;
    }
}

/// Starts a file's capture and fails it with a recognizer that cannot keep up.
async fn cant_keep_up(script: &mut FedRun, model: &str) {
    use thalvi_desktop::recognizer::RecognizerError;
    use thalvi_desktop::wake::WakeEvent;

    script.server.ready();
    script.wake.fire(WakeEvent::Capture);
    let (feed, mut ended) = Feed::new(spoken_clip());
    script.link.send(Control::Feed(feed));
    feed_started(&mut ended, &script.feeding)
        .await
        .unwrap_or_else(|end| panic!("the file was refused: {end:?}"));
    capture_started(script).await;
    script.server.emit(Err(RecognizerError::Behind {
        model: model.to_owned(),
        lag: Duration::from_secs(4),
    }));
    pump_until("the cant-keep-up failure did not show", || {
        matches!(&*script.status.borrow(), Status::Failed { .. })
    })
    .await;
    pump_until("the failed file did not finish", || {
        !*script.feeding.borrow()
    })
    .await;
}

/// The status as the UI and `ctl state` read it.
fn status_json(script: &FedRun) -> Value {
    serde_json::to_value(&*script.status.borrow()).expect("the status serializes")
}

/// What the user does after a model that cannot keep up offers a lighter one.
#[derive(Clone, Copy, Debug)]
enum AfterOffer {
    NextCapture,
    Dismiss,
    SwitchFails,
}

#[tokio::test(start_paused = true)]
async fn a_nemotron_that_cannot_keep_up_offers_parakeet_until_a_capture_succeeds_or_the_notice_is_dismissed()
 {
    for after in [
        AfterOffer::NextCapture,
        AfterOffer::Dismiss,
        AfterOffer::SwitchFails,
    ] {
        LocalSet::new()
            .run_until(async {
                let mut script = FedRun::start(false, false);
                yield_until("listening did not start", || {
                    matches!(&*script.status.borrow(), Status::Listening)
                })
                .await;
                cant_keep_up(&mut script, "Nemotron Streaming").await;
                let failed = status_json(&script);
                assert_eq!(
                    failed["offer"],
                    json!({"name": "parakeet_tdt_v3", "title": "Parakeet TDT v3"}),
                    "{after:?}: the offer names the lighter model: {failed}"
                );
                assert_eq!(
                    failed["notice"],
                    json!("This computer can't keep up with Nemotron Streaming. Nothing was delivered."),
                    "{after:?}: a model with a lighter one is offered without the server hint"
                );
                match after {
                    AfterOffer::NextCapture => {
                        script.server.connect_again();
                        deliver(&mut script).await;
                        let delivered = status_json(&script);
                        assert!(
                            delivered["offer"].is_null(),
                            "a later capture that succeeds takes the offer away: {delivered}"
                        );
                    }
                    AfterOffer::Dismiss => {
                        script.link.send(Control::DismissError);
                        status_until(
                            &mut script.status,
                            "the offer stayed after dismiss",
                            |shown| matches!(shown, Status::Failed { offer: None, .. }),
                        )
                        .await;
                        let dismissed = status_json(&script);
                        assert_eq!(dismissed["notice"], failed["notice"], "the failure stays");
                        assert!(
                            dismissed["offer"].is_null(),
                            "the offer is gone: {dismissed}"
                        );
                    }
                    AfterOffer::SwitchFails => {
                        let notice = "Could not download the speech model. Check the internet connection and try again.";
                        script.link.send(Control::OfferFailed(notice.to_owned()));
                        status_until(&mut script.status, "the switch failure did not show", |shown| {
                            matches!(shown, Status::Failed { notice: shown_notice, .. } if shown_notice == notice)
                        })
                        .await;
                        let switch_failed = status_json(&script);
                        assert_eq!(switch_failed["notice"], json!(notice));
                        assert_eq!(
                            switch_failed["offer"]["name"],
                            json!("parakeet_tdt_v3"),
                            "the offer stays so the switch can be tried again: {switch_failed}"
                        );
                    }
                }
                script.stop().await;
            })
            .await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_parakeet_that_cannot_keep_up_offers_nothing_and_points_to_a_server_recognizer() {
    LocalSet::new()
        .run_until(async {
            let config = DesktopConfig::from_json_str(
                r#"{"stt":{"entries":[{"kind":"on_device","id":"dev","name":"On this computer","active":true,"model":"parakeet_tdt_v3"}]},"history":{"enabled":false},"ending_pause":{"paste":0}}"#,
            )
            .unwrap();
            let mut script = FedRun::configured(
                false,
                false,
                FedOptions {
                    config,
                    ..FedOptions::default()
                },
            );
            yield_until("listening did not start", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            cant_keep_up(&mut script, "Parakeet TDT v3").await;
            let failed = status_json(&script);
            script.stop().await;
            assert!(failed["offer"].is_null(), "no lighter model is offered: {failed}");
            assert_eq!(
                failed["notice"],
                json!("This computer can't keep up with Parakeet TDT v3. Nothing was delivered. Pick a server recognizer in Settings → Recognition."),
                "the notice says where to go next"
            );
        })
        .await;
}

#[derive(Clone, Copy)]
enum FeedStop {
    Deliver,
    Cancel,
    CancelAfterPartial,
    Pause,
    Quit,
}

async fn cancel_feed(
    mut script: FedRun,
    ended: oneshot::Receiver<FeedEnd>,
    label: &str,
    after_partial: bool,
) {
    use thalvi_desktop::recognizer::RecognizerEvent;
    if after_partial {
        script
            .server
            .emit(Ok(RecognizerEvent::Partial("hello".to_owned())));
        status_until(
            &mut script.status,
            "the live partial did not show",
            |status| matches!(status, Status::Capturing { partial, .. } if partial.as_deref() == Some("hello")),
        )
        .await;
    }
    script.link.send(Control::Cancel);
    let end = tokio::time::timeout(Duration::from_secs(3), ended)
        .await
        .expect("cancel: the file kept playing")
        .expect("cancel: the file lost its reply");
    assert_eq!(end, FeedEnd::Cancelled, "{label}");
    pump_until(
        &format!("{label}: the microphone error did not return"),
        || script.missing_mic(),
    )
    .await;
    let texts = Arc::clone(&script.texts);
    let host_calls = Arc::clone(&script.host_calls);
    script.stop().await;
    assert!(
        texts.lock().unwrap().is_empty(),
        "{label}: nothing was pasted"
    );
    let host_calls = host_calls.lock().unwrap();
    assert!(
        !host_calls
            .iter()
            .any(|call| matches!(*call, "deliver" | "copy")),
        "{label}: nothing was typed or copied: {host_calls:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn scripted_feed_reaches_delivery_without_a_microphone_unless_it_is_stopped() {
    for stop in [
        FeedStop::Deliver,
        FeedStop::Cancel,
        FeedStop::CancelAfterPartial,
        FeedStop::Pause,
        FeedStop::Quit,
    ] {
        let label = match stop {
            FeedStop::Deliver => "deliver",
            FeedStop::Cancel => "cancel",
            FeedStop::CancelAfterPartial => "cancel after a partial",
            FeedStop::Pause => "pause",
            FeedStop::Quit => "quit",
        };
        LocalSet::new()
            .run_until(async {
                let mut script = FedRun::start(true, false);
                yield_until("the missing microphone was not reported", || {
                    script.missing_mic()
                })
                .await;
                assert_eq!(script.opens.get(), 1, "{label}");
                assert!(script.audio.borrow().active.is_none(), "{label}");
                let (feed, mut ended) = Feed::new(spoken_clip());
                script.wake.fire(thalvi_desktop::wake::WakeEvent::Capture);
                script.server.ready();
                script.link.send(Control::Feed(feed));
                feed_started(&mut ended, &script.feeding)
                    .await
                    .unwrap_or_else(|end| panic!("{label}: the file was refused: {end:?}"));
                assert_eq!(
                    script.opens.get(),
                    1,
                    "{label}: a feed must not reopen the microphone"
                );
                assert!(script.audio.borrow().active.is_none(), "{label}");
                capture_started(&mut script).await;
                match stop {
                    FeedStop::Deliver => pasted_twice(script, ended, label).await,
                    FeedStop::Cancel | FeedStop::CancelAfterPartial => {
                        cancel_feed(
                            script,
                            ended,
                            label,
                            matches!(stop, FeedStop::CancelAfterPartial),
                        )
                        .await;
                    }
                    FeedStop::Pause => {
                        script.link.send(Control::SetListening(false));
                        pump_until(&format!("{label}: listening stayed on"), || {
                            matches!(&*script.status.borrow(), Status::Paused)
                        })
                        .await;
                        assert!(
                            matches!(ended.try_recv(), Ok(FeedEnd::Cancelled)),
                            "{label}"
                        );
                        assert!(script.pasted().is_empty(), "{label}");
                        assert!(script.audio.borrow().paused, "{label}");
                        assert!(script.audio.borrow().active.is_none(), "{label}");
                        script.stop().await;
                    }
                    FeedStop::Quit => {
                        let texts = Arc::clone(&script.texts);
                        script.link.send(Control::Quit);
                        script.running.await.unwrap();
                        yield_until(&format!("{label}: the file was delivered"), || {
                            matches!(
                                ended.try_recv(),
                                Ok(FeedEnd::Cancelled) | Err(oneshot::error::TryRecvError::Closed)
                            )
                        })
                        .await;
                        assert!(texts.lock().unwrap().is_empty(), "{label}");
                    }
                }
            })
            .await;
    }
}

#[derive(Clone, Copy)]
enum KeptFeed {
    Paused,
    KeyName,
    Retry,
    Connected,
}

async fn deliver_with_microphone(mut script: FedRun) {
    deliver(&mut script).await;
    assert_eq!(script.pasted(), ["Hello"]);
    status_until(
        &mut script.status,
        "the paste was not reported as delivered",
        |status| matches!(status, Status::Done { route, .. } if *route == CaptureRoute::Paste),
    )
    .await;
    assert_eq!(
        script.audio.borrow().active.as_deref(),
        Some("Test microphone")
    );
    assert_eq!(script.opens.get(), 1);
    script.stop().await;
}

#[tokio::test(start_paused = true)]
async fn scripted_feed_keeps_pause_keys_retry_and_a_connected_microphone() {
    for case in [
        KeptFeed::Paused,
        KeptFeed::KeyName,
        KeptFeed::Retry,
        KeptFeed::Connected,
    ] {
        let label = match case {
            KeptFeed::Paused => "paused",
            KeptFeed::KeyName => "hold key",
            KeptFeed::Retry => "retry",
            KeptFeed::Connected => "connected",
        };
        LocalSet::new()
            .run_until(async {
                let missing = !matches!(case, KeptFeed::Connected);
                let script = FedRun::start(missing, false);
                if missing {
                    yield_until(
                        &format!("{label}: the missing microphone was not reported"),
                        || script.missing_mic(),
                    )
                    .await;
                    assert!(script.audio.borrow().active.is_none(), "{label}");
                } else {
                    yield_until(&format!("{label}: listening never started"), || {
                        matches!(&*script.status.borrow(), Status::Listening)
                    })
                    .await;
                    assert_eq!(
                        script.audio.borrow().active.as_deref(),
                        Some("Test microphone"),
                        "{label}"
                    );
                }
                match case {
                    KeptFeed::Paused => {
                        script.link.send(Control::SetListening(false));
                        yield_until("listening was not paused", || {
                            matches!(&*script.status.borrow(), Status::Paused)
                        })
                        .await;
                        let (feed, ended) = Feed::new(spoken_clip());
                        script.link.send(Control::Feed(feed));
                        let end = feed_result(ended).await;
                        assert_eq!(end, FeedEnd::Refused("Thalvi is not listening."), "{label}");
                        assert!(script.pasted().is_empty(), "{label}");
                        assert!(script.audio.borrow().active.is_none(), "{label}");
                        script.stop().await;
                    }
                    KeptFeed::KeyName => {
                        let key = script.link.hold_input();
                        key.set(true);
                        key.set(false);
                        yield_until("the press was not taken", || script.opens.get() == 1).await;
                        for _ in 0..20 {
                            tokio::task::yield_now().await;
                        }
                        assert!(script.missing_mic(), "{label}");
                        assert!(script.pasted().is_empty(), "{label}");
                        assert_eq!(script.opens.get(), 1, "{label}");
                        script.stop().await;
                    }
                    KeptFeed::Retry => {
                        for (attempt, before_retry_ms) in
                            [(1, 999), (2, 1_999), (3, 4_999), (4, 4_999)]
                        {
                            assert_eq!(script.opens.get(), attempt, "{label}");
                            tokio::time::advance(Duration::from_millis(before_retry_ms)).await;
                            for _ in 0..20 {
                                tokio::task::yield_now().await;
                            }
                            assert_eq!(script.opens.get(), attempt, "{label}: retried early");
                            tokio::time::advance(Duration::from_millis(1)).await;
                            yield_until("the microphone was not retried on schedule", || {
                                script.opens.get() == attempt + 1
                            })
                            .await;
                            assert!(script.missing_mic(), "{label}");
                            assert!(script.audio.borrow().active.is_none(), "{label}");
                        }
                        script.stop().await;
                    }
                    KeptFeed::Connected => deliver_with_microphone(script).await,
                }
            })
            .await;
    }
}

#[tokio::test(start_paused = true)]
async fn startup_keeps_the_saved_pause_and_leaves_the_microphone_closed() {
    LocalSet::new()
        .run_until(async {
            let mut script = FedRun::start(false, true);
            {
                let settled = tokio::time::timeout(
                    Duration::from_secs(3),
                    script
                        .status
                        .wait_for(|status| matches!(status, Status::Paused | Status::Listening)),
                )
                .await
                .expect("the runner did not finish starting")
                .expect("the runner stopped");
                assert!(matches!(&*settled, Status::Paused));
            }
            assert_eq!(script.opens.get(), 0);
            assert!(script.audio.borrow().paused);
            script.stop().await;
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_rebuild_shows_loading_until_it_is_applied_unless_paused() {
    let config = |paste: u32, microphone: Option<&str>| DesktopConfig {
        microphone: microphone.map(str::to_owned),
        ..DesktopConfig::from_json_str(&format!(
            r#"{{"ending_pause":{{"paste":{paste}}},"history":{{"enabled":false}}}}"#
        ))
        .unwrap()
    };
    // An unannounced rebuild is one the runner finds itself, after an earlier one failed.
    for (paused, announced, pastes, microphone) in [
        (false, true, &[1, 2][..], None),
        (true, true, &[1, 2][..], None),
        (false, false, &[1][..], Some("USB Mic")),
    ] {
        let case = format!("paused {paused}, announced {announced}, microphone {microphone:?}");
        LocalSet::new()
            .run_until(async {
                let (load_entered_tx, load_entered) = oneshot::channel();
                let (load_release, load_release_rx) = oneshot::channel();
                let (replace_entered_tx, replace_entered) = oneshot::channel();
                let (replace_release, replace_release_rx) = oneshot::channel();
                let lab = SwitchLab {
                    recognizers: RefCell::new(
                        (0..3)
                            .map(|_| thalvi_desktop::recognizer::FakeRecognizer::new().0)
                            .collect(),
                    ),
                    load_gate: RefCell::new(Some((load_entered_tx, load_release_rx))),
                    open_gate: RefCell::new(None),
                    replace_gate: RefCell::new(Some((replace_entered_tx, replace_release_rx))),
                    loads: Cell::new(0),
                };
                let (link, ends, _) = EngineLink::wire(&config(0, None), paused);
                let mut status = link.status_updates();
                let running = tokio::task::spawn_local(ends.run(
                    config(0, None),
                    paused,
                    lab,
                    Arc::new(Delivery::new(TestHost::default())),
                    Arc::new(History::at("unused-rebuild-history")),
                    Arc::new(Drafts::default()),
                ));
                let settled = if paused {
                    Status::Paused
                } else {
                    Status::Listening
                };
                wait_status(&mut status, &case, |s| *s == settled).await;

                for &paste in pastes {
                    if announced {
                        link.begin_rebuild();
                    }
                    link.send(Control::Apply(Box::new(config(paste, microphone))));
                }
                tokio::time::timeout(Duration::from_secs(5), load_entered)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    matches!(link.status(), Status::Loading { .. }),
                    !paused,
                    "{case}: while building"
                );
                load_release.send(()).unwrap();
                if microphone.is_some() {
                    tokio::time::timeout(Duration::from_secs(5), replace_entered)
                        .await
                        .unwrap()
                        .unwrap();
                    assert!(
                        matches!(link.status(), Status::Loading { .. }),
                        "{case}: while the chosen microphone opens"
                    );
                    replace_release.send(()).unwrap();
                }
                pump_until(&format!("{case}: the rebuilds did not end"), || {
                    link.status() == settled && !link.publisher.view().rebuilding
                })
                .await;

                link.send(Control::Quit);
                running.await.unwrap();
            })
            .await;
    }
}

#[tokio::test(start_paused = true)]
async fn quitting_while_a_rebuild_builds_leaves_its_chosen_microphone_unopened() {
    LocalSet::new()
        .run_until(async {
            let (load_entered_tx, load_entered) = oneshot::channel();
            let (load_release, load_release_rx) = oneshot::channel::<()>();
            let lab = SwitchLab {
                recognizers: RefCell::new(
                    (0..2)
                        .map(|_| thalvi_desktop::recognizer::FakeRecognizer::new().0)
                        .collect(),
                ),
                load_gate: RefCell::new(Some((load_entered_tx, load_release_rx))),
                open_gate: RefCell::new(None),
                replace_gate: RefCell::new(None),
                loads: Cell::new(0),
            };
            let (link, ends, _) = EngineLink::wire(&feed_config(), false);
            let mut status = link.status_updates();
            let running = tokio::task::spawn_local(ends.run(
                feed_config(),
                false,
                lab,
                Arc::new(Delivery::new(TestHost::default())),
                Arc::new(History::at("unused-quit-rebuild-history")),
                Arc::new(Drafts::default()),
            ));
            wait_status(&mut status, "the runner started", |s| {
                *s == Status::Listening
            })
            .await;

            link.begin_rebuild();
            link.send(Control::Apply(Box::new(DesktopConfig {
                microphone: Some("USB Mic".to_owned()),
                ..DesktopConfig::from_json_str(
                    r#"{"ending_pause":{"paste":1},"history":{"enabled":false}}"#,
                )
                .unwrap()
            })));
            tokio::time::timeout(Duration::from_secs(5), load_entered)
                .await
                .unwrap()
                .unwrap();
            link.stop();
            tokio::time::timeout(Duration::from_secs(5), running)
                .await
                .expect("quitting ends the runner while the rebuild still builds")
                .unwrap();
            assert_eq!(
                link.audio().selected,
                None,
                "quitting dropped the rebuild and its microphone"
            );
            drop(load_release);
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn pausing_while_rebuilding_with_a_missing_microphone_keeps_the_key_refusal_visible() {
    LocalSet::new()
        .run_until(async {
            let mut script = FedRun::configured(
                true,
                false,
                FedOptions {
                    pause_on_rebuild: true,
                    ..FedOptions::default()
                },
            );
            yield_until("the missing microphone was not reported", || {
                script.missing_mic()
            })
            .await;
            script.link.send(Control::Apply(Box::new(
                DesktopConfig::from_json_str(r#"{"cues":{"wake":false}}"#).unwrap(),
            )));
            status_until(
                &mut script.status,
                "the rebuild did not pause listening",
                |status| matches!(status, Status::Paused),
            )
            .await;
            let key = script.link.hold_input();
            key.set(true);
            status_until(
                &mut script.status,
                "the paused key press was not refused",
                |status| {
                    matches!(
                        status,
                        Status::Failed {
                            headline, ..
                        } if headline == "Paused — key ignored"
                    )
                },
            )
            .await;
            script.status.borrow_and_update();
            assert!(
                tokio::time::timeout(Duration::from_secs(6), script.status.changed())
                    .await
                    .is_err(),
                "the scheduled microphone retry cleared the pause refusal"
            );
            assert_eq!(script.opens.get(), 1);
            key.set(false);
            script.stop().await;
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_press_while_paused_records_the_refusal() {
    LocalSet::new()
        .run_until(async {
            let (dir, mut script) = recorded_run("refusal", true, feed_config(), false);
            status_until(&mut script.status, "the runner did not pause", |status| {
                matches!(status, Status::Paused)
            })
            .await;
            let key = script.link.hold_input();
            key.set(true);
            status_until(
                &mut script.status,
                "the paused press was not refused",
                |status| {
                    matches!(
                        status,
                        Status::Failed {
                            headline, ..
                        } if headline == "Paused — key ignored"
                    )
                },
            )
            .await;
            key.set(false);
            script.stop().await;
            let metrics = recorded_events(&dir, Event::HoldStart);
            assert_eq!(metrics.len(), 1, "one hold refusal must be recorded");
            assert_eq!(metrics[0]["outcome"], "refused");
            assert_eq!(metrics[0]["reason"], "paused");
            assert_eq!(metrics[0]["count"], 1);
        })
        .await;
}

fn recorded_run(
    name: &str,
    paused: bool,
    mut config: DesktopConfig,
    cancel_on_audio_error: bool,
) -> (PathBuf, FedRun) {
    let dir = std::env::temp_dir().join(format!("thalvi-runner-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    config.recordings.metrics = true;
    let recorder = Recorder::in_dir(config.recordings, &dir).unwrap();
    let script = FedRun::configured(
        false,
        paused,
        FedOptions {
            config,
            recorder,
            cancel_on_audio_error,
            ..FedOptions::default()
        },
    );
    (dir, script)
}

fn recorded_events(dir: &std::path::Path, event: Event) -> Vec<Value> {
    let log = std::fs::read_to_string(dir.join("metrics.jsonl")).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    log.lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|line| line["event"] == event.name())
        .collect()
}

#[tokio::test(start_paused = true)]
async fn startup_honors_a_queued_quit_before_opening_the_microphone() {
    LocalSet::new()
        .run_until(async {
            let script = FedRun::start(false, false);
            script.link.send(Control::Quit);
            tokio::time::timeout(Duration::from_secs(3), script.running)
                .await
                .expect("the runner ignored the queued quit")
                .unwrap();
            assert_eq!(script.opens.get(), 0);
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn the_runner_reports_an_overlay_failure_and_clears_it_on_recovery() {
    LocalSet::new()
        .run_until(async {
            let script = FedRun::start(false, false);
            yield_until("listening did not start", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            let overlay_failure = || Failure {
                kind: FailureKind::Other,
                headline: "Status overlay unavailable".to_owned(),
                notice: "The overlay surface closed.".to_owned(),
                causes: Vec::new(),
            };
            script.link.send(Control::Overlay(Some(overlay_failure())));
            yield_until("the overlay failure was not reported", || {
                matches!(
                    &*script.status.borrow(),
                    Status::Failed { notice, .. } if notice == "The overlay surface closed."
                )
            })
            .await;
            script.link.send(Control::Overlay(None));
            yield_until("the overlay failure stayed after recovery", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            script
                .link
                .send(Control::HoldKeyFailed("Hold key refused.".to_owned()));
            yield_until("the hold-key failure was not reported", || {
                matches!(
                    &*script.status.borrow(),
                    Status::Failed { notice, .. } if notice == "Hold key refused."
                )
            })
            .await;
            script.link.send(Control::Overlay(Some(overlay_failure())));
            script.link.send(Control::Overlay(None));
            script.checkpoint().await;
            assert!(
                matches!(
                    &*script.status.borrow(),
                    Status::Failed { notice, .. } if notice == "Hold key refused."
                ),
                "overlay recovery must leave the unrelated failure visible"
            );
            script.link.send(Control::HoldKeyWorks);
            yield_until("the overlay failure replaced the hold-key failure", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            script.stop().await;
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn startup_shows_the_speech_model_download_before_the_first_capture() {
    LocalSet::new()
        .run_until(async {
            let (release, gate) = oneshot::channel();
            let local = LocalRecognizer::new(
                Scripted {
                    gate: std::sync::Mutex::new(Some(gate)),
                    fails: false,
                },
                "test",
                "test",
                Recorder::disabled().metrics(),
            );
            let mut script = FedRun::configured(
                false,
                false,
                FedOptions {
                    local: Some(Arc::new(local)),
                    ..FedOptions::default()
                },
            );
            let notice = load_notice(Step::Fetching(gpu_files()));
            status_until(&mut script.status, "the download was not shown at startup", |status| {
                matches!(status, Status::Loading { notice: shown, downloading: true } if *shown == notice)
            })
            .await;
            release.send(()).unwrap();
            status_until(&mut script.status, "listening was not shown after loading", |status| {
                matches!(status, Status::Listening)
            })
            .await;
            script.stop().await;
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_failed_model_load_shows_whenever_the_microphone_opens_until_the_model_loads() {
    for (case, dictation_loads, resumed) in [
        ("still failed", false, true),
        ("loaded by a dictation", true, false),
    ] {
        LocalSet::new()
            .run_until(async {
                let (open, first_open) = oneshot::channel();
                let local = Arc::new(LocalRecognizer::new(
                    FailsOnce(std::sync::atomic::AtomicBool::new(true)),
                    "test",
                    "test",
                    Recorder::disabled().metrics(),
                ));
                let mut script = FedRun::configured(
                    false,
                    false,
                    FedOptions {
                        local: Some(Arc::clone(&local) as Arc<dyn Preload>),
                        first_open: Some(first_open),
                        ..FedOptions::default()
                    },
                );
                let load_failed = |status: &Status| {
                    matches!(status, Status::Failed { notice, .. }
                        if notice.starts_with("Could not download the speech model."))
                };
                status_until(
                    &mut script.status,
                    "the model load did not fail",
                    |status| matches!(status, Status::Failed { .. }),
                )
                .await;
                open.send(()).unwrap();
                script.checkpoint().await;
                assert_eq!(script.opens.get(), 1, "{case}: the microphone opened");
                assert!(
                    load_failed(&script.status.borrow()),
                    "{case}: opened: {:?}",
                    *script.status.borrow()
                );
                if dictation_loads {
                    local.load().await.unwrap();
                }
                script.link.send(Control::SetListening(false));
                status_until(&mut script.status, "listening did not pause", |status| {
                    matches!(status, Status::Paused)
                })
                .await;
                script.link.send(Control::SetListening(true));
                status_until(&mut script.status, "listening did not resume", |status| {
                    !matches!(status, Status::Paused | Status::Starting { .. })
                })
                .await;
                script.checkpoint().await;
                assert_eq!(
                    load_failed(&script.status.borrow()),
                    resumed,
                    "{case}: resumed: {:?}",
                    *script.status.borrow()
                );
                script.stop().await;
            })
            .await;
    }
}

#[tokio::test(start_paused = true)]
async fn the_finished_download_of_the_active_speech_model_recovers_from_a_load_failure() {
    LocalSet::new()
        .run_until(async {
            let local = LocalRecognizer::new(
                FailsOnce(std::sync::atomic::AtomicBool::new(true)),
                "test",
                "test",
                Recorder::disabled().metrics(),
            );
            let mut script = FedRun::configured(
                false,
                false,
                FedOptions {
                    local: Some(Arc::new(local)),
                    ..FedOptions::default()
                },
            );
            status_until(
                &mut script.status,
                "the first model load did not fail",
                |status| {
                    matches!(status, Status::Failed { notice, .. }
                    if notice.starts_with("Could not download the speech model."))
                },
            )
            .await;
            script
                .link
                .send(Control::ReloadSpeechModel(ListedSpeech::Catalog(
                    CatalogSpeech::ALL[1],
                )));
            script.checkpoint().await;
            assert!(matches!(&*script.status.borrow(), Status::Failed { .. }));

            script
                .link
                .send(Control::ReloadSpeechModel(ListedSpeech::Catalog(
                    CatalogSpeech::ALL[0],
                )));
            status_until(
                &mut script.status,
                "the active speech model download did not recover listening",
                |status| matches!(status, Status::Listening),
            )
            .await;
            script.stop().await;
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn changed_settings_publish_the_selected_microphone() {
    LocalSet::new()
        .run_until(async {
            let script = FedRun::start(false, false);
            script.link.send(Control::Apply(Box::new(feed_config())));
            yield_until("listening did not start", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            assert_eq!(
                script.audio.borrow().active.as_deref(),
                Some("Test microphone")
            );
            let neon = DesktopConfig {
                look: thalvi_desktop::config::Look::Neon,
                ..feed_config()
            };
            script.link.send(Control::Apply(Box::new(neon.clone())));
            script.link.send(Control::Apply(Box::new(DesktopConfig {
                microphone: Some("USB Mic".to_owned()),
                ..neon
            })));
            yield_until("the microphone selection was not applied", || {
                script.audio.borrow().selected.as_deref() == Some("USB Mic")
            })
            .await;
            assert_eq!(script.audio.borrow().active.as_deref(), Some("USB Mic"));
            assert_eq!(
                script.opens.get(),
                2,
                "a retune leaves the open microphone alone"
            );
            script.stop().await;
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_microphone_that_stops_while_listening_is_closed_and_reported_not_taken_for_a_clip() {
    use thalvi_desktop::recognizer::RecognizerEvent;
    use thalvi_desktop::wake::WakeEvent;

    LocalSet::new()
        .run_until(async {
            let mut script = FedRun::start(false, false);
            yield_until("listening never started", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            assert_eq!(
                script.audio.borrow().active.as_deref(),
                Some("Test microphone")
            );
            script.fail_microphone(thalvi_desktop::audio::AudioError::DeviceLost);
            pump_until("the microphone failure was not reported", || {
                matches!(
                    &*script.status.borrow(),
                    Status::Failed { notice, .. }
                        if notice == "The microphone was disconnected. Capture stopped without delivery."
                )
            })
            .await;
            assert!(
                script.audio.borrow().active.is_none(),
                "a microphone that stopped was left open"
            );
            pump_until("the microphone was not reopened", || {
                script.opens.get() == 2
            })
            .await;
            pump_until("the reopened microphone did not listen again", || {
                matches!(&*script.status.borrow(), Status::Listening)
            })
            .await;
            assert_eq!(
                script.audio.borrow().active.as_deref(),
                Some("Test microphone"),
                "the reopened microphone is the active one"
            );

            script.server.connect_again();
            script.server.ready();
            script.wake.fire(WakeEvent::Capture);
            let mut heard = [0_i16; thalvi_desktop::frame::FRAME_SAMPLES];
            heard[1] = 1_500;
            script
                .feed
                .borrow()
                .as_ref()
                .expect("the reopened microphone has no frames")
                .send(heard);
            pump_until("the capture did not start", || {
                matches!(&*script.status.borrow(), Status::Capturing { .. })
            })
            .await;
            script
                .server
                .emit(Ok(RecognizerEvent::Final("so far".to_owned())));
            script.fail_microphone(thalvi_desktop::audio::AudioError::DeviceLost);
            pump_until("the microphone failure during a capture did not show", || {
                matches!(
                    &*script.status.borrow(),
                    Status::Failed { notice, .. }
                        if notice == "The microphone was disconnected. What you said so far is on the clipboard."
                )
            })
            .await;
            assert_eq!(script.pasted(), ["so far"]);
            assert_eq!(*script.host_calls.lock().unwrap(), ["copy"]);
            script.stop().await;
        })
        .await;
}

struct SwitchMic {
    gate: InputGate,
    opened: bool,
    held: Option<thalvi_desktop::engine::fakes::FrameFeed>,
    entered: Option<oneshot::Sender<()>>,
    release: Option<oneshot::Receiver<()>>,
    replacing: Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>,
}

impl Input for SwitchMic {
    type Frames = thalvi_desktop::engine::fakes::FakeFrames;

    fn active_name(&self) -> Option<&str> {
        self.opened.then_some("Test microphone")
    }

    fn select(&mut self, _: Option<String>) {}

    fn pause(&mut self) {
        self.opened = false;
        self.held = None;
    }

    async fn open(mut self) -> Result<(Self, Result<Self::Frames, Failure>), Failure> {
        if let Some(entered) = self.entered.take() {
            let _ = entered.send(());
        }
        if let Some(release) = self.release.take() {
            let _ = release.await;
        }
        let (frames, feed) = thalvi_desktop::engine::fakes::FakeFrames::new(&self.gate);
        self.opened = true;
        self.held = Some(feed);
        Ok((self, Ok(frames)))
    }

    async fn replace(mut self) -> Result<(Self, Result<Self::Frames, Failure>), Failure> {
        if let Some((entered, release)) = self.replacing.take() {
            let _ = entered.send(());
            let _ = release.await;
        }
        self.open().await
    }
}

struct SwitchLab {
    recognizers: RefCell<std::collections::VecDeque<thalvi_desktop::recognizer::FakeRecognizer>>,
    load_gate: RefCell<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>,
    open_gate: RefCell<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>,
    replace_gate: RefCell<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>,
    loads: Cell<u32>,
}

impl Rig for SwitchLab {
    type Recognizer = thalvi_desktop::recognizer::FakeRecognizer;
    type Wake = thalvi_desktop::engine::fakes::FakeWake;
    type Cues = thalvi_desktop::engine::fakes::FakeCuePlayer;
    type Input = SwitchMic;
    type Host = TestHost;

    async fn load(
        &self,
        _: &DesktopConfig,
        _: &InputGate,
        _: &Arc<Publisher>,
    ) -> Result<Loaded<Self>, Failure> {
        use thalvi_desktop::cues::Cue;
        use thalvi_desktop::engine::fakes::{FakeCuePlayer, FakeWake};

        let load_number = self.loads.get() + 1;
        self.loads.set(load_number);
        let gate = (load_number == 2)
            .then(|| self.load_gate.borrow_mut().take())
            .flatten();
        if let Some((entered, release)) = gate {
            let _ = entered.send(());
            let _ = release.await;
        }
        let recognizer = self.recognizers.borrow_mut().pop_front().unwrap();
        let (wake, _) = FakeWake::new();
        let (cues, cue_control) = FakeCuePlayer::new();
        for cue in [
            Cue::Wake,
            Cue::Provisional,
            Cue::Accepted,
            Cue::Cancelled,
            Cue::Error,
        ] {
            cue_control.set_length(cue, Duration::ZERO);
        }
        Ok(Loaded {
            recognizer,
            wake,
            cues,
            recorder: Recorder::disabled(),
            http: reqwest::Client::new(),
            chat: None,
            local: None,
        })
    }

    fn input(&self, gate: InputGate, _: Option<String>, _: Metrics) -> SwitchMic {
        let (entered, release) = if self.loads.get() == 2 {
            self.open_gate
                .borrow_mut()
                .take()
                .map_or((None, None), |(e, r)| (Some(e), Some(r)))
        } else {
            (None, None)
        };
        SwitchMic {
            gate,
            opened: false,
            held: None,
            entered,
            release,
            replacing: (self.loads.get() == 2)
                .then(|| self.replace_gate.borrow_mut().take())
                .flatten(),
        }
    }
}

async fn wait_status(
    status: &mut watch::Receiver<Status>,
    label: &str,
    mut matches: impl FnMut(&Status) -> bool,
) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !matches(&status.borrow_and_update()) {
            status.changed().await.unwrap();
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{label}: last status {:?}", *status.borrow()));
}

#[tokio::test(start_paused = true)]
async fn switching_the_live_recognizer_shows_loading_until_a_hold_reaches_it() {
    use std::collections::VecDeque;
    use thalvi_desktop::recognizer::FakeRecognizer;

    let on_device = DesktopConfig::from_json_str(
        r#"{"stt":{"entries":[{"kind":"on_device","id":"dev","name":"On this computer","active":true,"model":"nemotron_160ms"}]}}"#,
    )
    .unwrap();
    let streaming = DesktopConfig::from_json_str(
        r#"{"stt":{"entries":[{"kind":"realtime","id":"rig","name":"Rig","active":true,"address":"ws://127.0.0.1:1","model":"test"},{"kind":"on_device","id":"dev","name":"On this computer","active":false,"model":"nemotron_160ms"}]}}"#,
    )
    .unwrap();
    assert!(needs_rebuild(&on_device, &streaming));

    for press_during_loading in [false, true] {
        LocalSet::new()
            .run_until(async {
                let (first_rec, _first_ctl) = FakeRecognizer::new();
                let (second_rec, mut second_ctl) = FakeRecognizer::new();
                second_ctl.fail("Could not reach the speech server.");

                let (load_entered_tx, load_entered) = oneshot::channel();
                let (load_release, load_release_rx) = oneshot::channel();
                let (open_entered_tx, open_entered) = oneshot::channel();
                let (open_release, open_release_rx) = oneshot::channel();
                let lab = SwitchLab {
                    recognizers: RefCell::new(VecDeque::from([first_rec, second_rec])),
                    load_gate: RefCell::new(Some((load_entered_tx, load_release_rx))),
                    open_gate: RefCell::new(Some((open_entered_tx, open_release_rx))),
                    replace_gate: RefCell::new(None),
                    loads: Cell::new(0),
                };
                let (link, ends, _) = EngineLink::wire(&on_device, false);
                let mut status = link.status_updates();
                let running = tokio::task::spawn_local(ends.run(
                    on_device.clone(),
                    false,
                    lab,
                    Arc::new(Delivery::new(TestHost::default())),
                    Arc::new(History::at("unused-switch-history")),
                    Arc::new(Drafts::default()),
                ));

                wait_status(&mut status, "initial recognizer ready", |s| {
                    *s == Status::Listening
                })
                .await;

                link.begin_rebuild();
                link.send(Control::Apply(Box::new(streaming.clone())));
                assert!(matches!(link.status(), Status::Loading { .. }));

                tokio::time::timeout(Duration::from_secs(5), load_entered)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(matches!(link.status(), Status::Loading { .. }));
                if press_during_loading {
                    link.hold_input().set(true);
                    link.hold_input().set(false);
                }

                load_release.send(()).unwrap();
                tokio::time::timeout(Duration::from_secs(5), open_entered)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(matches!(link.status(), Status::Loading { .. }));
                open_release.send(()).unwrap();

                if press_during_loading {
                    wait_status(&mut status, "press during Loading refused", |s| {
                        matches!(s, Status::Failed { headline, .. } if *headline == Refusal::MicrophoneClosed.headline())
                    })
                    .await;
                } else {
                    wait_status(&mut status, "switched recognizer ready", |s| {
                        *s == Status::Listening
                    })
                    .await;
                }

                link.hold_input().set(true);
                wait_status(&mut status, "hold reaches new recognizer", |s| {
                    matches!(s, Status::Failed { notice, headline, .. }
                        if notice.contains("Could not reach the speech server.")
                        && *headline != Refusal::MicrophoneClosed.headline())
                })
                .await;
                link.hold_input().set(false);

                link.send(Control::Quit);
                running.await.unwrap();
            })
            .await;
    }
}

#[tokio::test]
async fn quit_stops_during_a_blocked_engine_rebuild_without_waiting_for_load() {
    use std::collections::VecDeque;
    use thalvi_desktop::recognizer::FakeRecognizer;

    let initial =
        DesktopConfig::from_json_str(r#"{"wake":{"capture":{"model":"hey_thalvi"}}}"#).unwrap();
    let switched =
        DesktopConfig::from_json_str(r#"{"wake":{"capture":{"model":"hey_jarvis"}}}"#).unwrap();

    LocalSet::new()
        .run_until(async {
            let (first_rec, _first_ctl) = FakeRecognizer::new();
            let (second_rec, _second_ctl) = FakeRecognizer::new();
            let (load_entered_tx, load_entered) = oneshot::channel();
            // Kept alive and never signalled: Quit must drop the load future instead of waiting.
            let (_load_release, load_release_rx) = oneshot::channel();
            let lab = SwitchLab {
                recognizers: RefCell::new(VecDeque::from([first_rec, second_rec])),
                load_gate: RefCell::new(Some((load_entered_tx, load_release_rx))),
                open_gate: RefCell::new(None),
                replace_gate: RefCell::new(None),
                loads: Cell::new(0),
            };
            let (link, ends, _) = EngineLink::wire(&initial, false);
            let mut status = link.status_updates();
            let running = tokio::task::spawn_local(ends.run(
                initial.clone(),
                false,
                lab,
                Arc::new(Delivery::new(TestHost::default())),
                Arc::new(History::at("unused-quit-rebuild-history")),
                Arc::new(Drafts::default()),
            ));

            wait_status(&mut status, "initial recognizer ready", |s| {
                *s == Status::Listening
            })
            .await;

            link.begin_rebuild();
            link.send(Control::Apply(Box::new(switched)));
            tokio::time::timeout(Duration::from_secs(5), load_entered)
                .await
                .expect("rebuild entered load")
                .expect("load_entered sender");

            link.stop();
            tokio::time::timeout(Duration::from_secs(2), running)
                .await
                .expect("quit stops without waiting for the blocked load")
                .expect("runner exited cleanly");
        })
        .await;
}
