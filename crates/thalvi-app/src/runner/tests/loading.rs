//! Tests of loading and downloading the speech and wake models, and what the status shows meanwhile.

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use thalvi_desktop::audio::InputGate;
use thalvi_desktop::capture::EndingPauses;
use thalvi_desktop::chosen::Preload;
use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::delivery::Delivery;
use thalvi_desktop::device::{Download, Export, Step};
use thalvi_desktop::draft::Drafts;
use thalvi_desktop::history::Store as History;
use thalvi_desktop::local::{LocalRecognizer, ModelSource};
use thalvi_desktop::metrics::{Metrics, Recorder};
use thalvi_desktop::models::{self, CatalogHead, CatalogSpeech, ListedSpeech, ModelStore};
use thalvi_desktop::wake::WakeConfig;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{JoinHandle, LocalSet};

use super::*;
use crate::overlay::Visibility;
use crate::runner::publisher::load_showing;
use crate::runner::rig::{Loaded, load_wake};
use crate::runner::run::reload_wanted;
use crate::status::{Failure, FailureKind, Mode, Status, WAKE_DOWNLOAD_NOTICE, load_notice};
use crate::tray::title;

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

    publisher.load_started(Mode::Idle);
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
        publisher.load_started(Mode::Idle);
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
            held_open: Rc::new(RefCell::new(None)),
        }
    }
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

/// A wake model downloaded after the first start failed starts the engine when the same config
/// is saved again; `apply` must not ignore a config that equals the stored one when no engine runs.
#[tokio::test(start_paused = true)]
async fn a_wake_head_downloaded_after_a_failed_first_start_starts_the_engine() {
    use thalvi_desktop::wake::HeadModel;

    LocalSet::new()
        .run_until(async {
            let config = DesktopConfig::from_json_str(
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
            let (link, ends, _) = EngineLink::wire(&config, false);
            let mut status = link.status_updates();
            let engine = tokio::task::spawn_local(ends.run(
                config.clone(),
                false,
                lab,
                Arc::new(Delivery::new(TestHost::default())),
                Arc::new(History::at("unused-wake-first-start")),
                Arc::new(Drafts::default()),
            ));
            status_until(&mut status, "the first start did not fail", |shown| {
                matches!(
                    shown,
                    Status::Failed { headline, .. } if *headline == "Wake model can't be loaded"
                )
            })
            .await;

            // The model is downloaded; saving the same config again must start the engine.
            cached.set(true);
            link.send(Control::Apply(Box::new(config)));
            status_until(
                &mut status,
                "the engine did not start after the download",
                |shown| matches!(shown, Status::Listening),
            )
            .await;

            let used = loaded.borrow().last().cloned();
            link.send(Control::Quit);
            engine.await.unwrap();

            assert_eq!(
                used,
                Some(HeadModel::Catalog(CatalogHead::HeyMycroft)),
                "the downloaded head is in use"
            );
        })
        .await;
}

/// A saved config that changes a live setting while no engine runs must apply that setting when
/// the engine starts; `rebuild` applies what the retune path applied even without a session.
#[tokio::test(start_paused = true)]
async fn a_saved_live_setting_takes_effect_when_the_engine_starts_after_a_failed_first_start() {
    LocalSet::new()
        .run_until(async {
            let learn_calls = Arc::new(Mutex::new(Vec::new()));
            let calls = Arc::clone(&learn_calls);
            let config = DesktopConfig::from_json_str(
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
            let (link, ends, _) = EngineLink::wire_with(
                &config,
                false,
                None,
                Arc::new(Learning::default()),
                HostSwitches {
                    learn_fields: Arc::new(move |on| {
                        calls.lock().unwrap().push(on);
                        Ok(())
                    }),
                    paste_keys: Arc::new(|_| Ok(())),
                },
            );
            let mut status = link.status_updates();
            let engine = tokio::task::spawn_local(ends.run(
                config.clone(),
                false,
                lab,
                Arc::new(Delivery::new(TestHost::default())),
                Arc::new(History::at("unused-wake-live-setting")),
                Arc::new(Drafts::default()),
            ));
            status_until(&mut status, "the first start did not fail", |shown| {
                matches!(
                    shown,
                    Status::Failed { headline, .. } if *headline == "Wake model can't be loaded"
                )
            })
            .await;
            assert_eq!(
                learn_calls.lock().unwrap().as_slice(),
                [false],
                "the initial switch state reached the host"
            );

            // The model is downloaded and the user turned learning on; the saved config carries
            // both. The engine must start and the switch must take effect.
            cached.set(true);
            let changed = DesktopConfig {
                stt: thalvi_desktop::config::SttConfig {
                    learn_from_corrections: true,
                    ..config.stt.clone()
                },
                ..config.clone()
            };
            link.send(Control::Apply(Box::new(changed)));
            status_until(
                &mut status,
                "the engine did not start after the download",
                |shown| matches!(shown, Status::Listening),
            )
            .await;
            assert_eq!(
                learn_calls.lock().unwrap().as_slice(),
                [false, true],
                "the saved learning switch must take effect when the engine starts"
            );

            link.send(Control::Quit);
            engine.await.unwrap();
        })
        .await;
}

/// A live setting saved while the engine retry still fails must still take effect; the retune
/// arm of `apply_engine` stores it before falling through to the rebuild that fails.
#[tokio::test(start_paused = true)]
async fn a_live_setting_saved_while_the_retry_still_fails_takes_effect() {
    LocalSet::new()
        .run_until(async {
            let learn_calls = Arc::new(Mutex::new(Vec::new()));
            let calls = Arc::clone(&learn_calls);
            let config = DesktopConfig::from_json_str(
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
            let (link, ends, _) = EngineLink::wire_with(
                &config,
                false,
                None,
                Arc::new(Learning::default()),
                HostSwitches {
                    learn_fields: Arc::new(move |on| {
                        calls.lock().unwrap().push(on);
                        Ok(())
                    }),
                    paste_keys: Arc::new(|_| Ok(())),
                },
            );
            let mut status = link.status_updates();
            let engine = tokio::task::spawn_local(ends.run(
                config.clone(),
                false,
                lab,
                Arc::new(Delivery::new(TestHost::default())),
                Arc::new(History::at("unused-wake-retry-fails")),
                Arc::new(Drafts::default()),
            ));
            status_until(&mut status, "the first start did not fail", |shown| {
                matches!(
                    shown,
                    Status::Failed { headline, .. } if *headline == "Wake model can't be loaded"
                )
            })
            .await;
            assert_eq!(
                learn_calls.lock().unwrap().as_slice(),
                [false],
                "the initial switch state reached the host"
            );

            // The model is still missing; the user turns learning on. The retry fails again,
            // but the setting must be applied and stored all the same.
            let changed = DesktopConfig {
                stt: thalvi_desktop::config::SttConfig {
                    learn_from_corrections: true,
                    ..config.stt.clone()
                },
                ..config.clone()
            };
            link.send(Control::Apply(Box::new(changed)));
            yield_until("the saved learning switch was not applied", || {
                learn_calls.lock().unwrap().as_slice() == [false, true]
            })
            .await;
            // The retry still fails: the model is missing. The rebuild was attempted (the load
            // ran again) and the setting was applied before it failed.
            yield_until("the engine start was not retried", || {
                loaded.borrow().len() >= 2
            })
            .await;
            status_until(&mut status, "the retry did not fail again", |shown| {
                matches!(
                    shown,
                    Status::Failed { headline, .. } if *headline == "Wake model can't be loaded"
                )
            })
            .await;

            link.send(Control::Quit);
            engine.await.unwrap();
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
                let (open, held_open) = oneshot::channel();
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
                        held_open: Some(held_open),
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

/// Each load shows its step, waits for its gate, then fails or loads as listed.
struct EachGated(std::sync::Mutex<std::vec::IntoIter<(Step, oneshot::Receiver<()>, bool)>>);

impl ModelSource for EachGated {
    type Model = NoModel;

    async fn load(
        &self,
        step: impl Fn(Step) + Send + Sync,
    ) -> Result<NoModel, thalvi_desktop::recognizer::RecognizerError> {
        let (shown, gate, fails) = self.0.lock().unwrap().next().unwrap();
        step(shown);
        let _ = gate.await;
        if fails {
            Err(thalvi_desktop::recognizer::RecognizerError::said(
                "Could not download the speech model.",
            ))
        } else {
            Ok(NoModel)
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_reload_after_a_failed_load_stays_paused_or_shows_progress_when_listening() {
    for paused in [true, false] {
        let case = if paused { "paused" } else { "listening" };
        let reload_step = Step::Fetching(cpu_files(CatalogSpeech::Nemotron160ms));
        LocalSet::new()
            .run_until(async move {
                let (first_release, first_gate) = oneshot::channel();
                let (second_release, second_gate) = oneshot::channel();
                let local = LocalRecognizer::new(
                    EachGated(std::sync::Mutex::new(
                        Vec::from([
                            (Step::Fetching(gpu_files()), first_gate, true),
                            (reload_step, second_gate, false),
                        ])
                        .into_iter(),
                    )),
                    "test",
                    "test",
                    Recorder::disabled().metrics(),
                );
                let mut script = FedRun::configured(
                    false,
                    paused,
                    FedOptions {
                        local: Some(Arc::new(local)),
                        ..FedOptions::default()
                    },
                );
                yield_until("the first load did not show its step", || {
                    script.link.publisher.view().loading == Some(Step::Fetching(gpu_files()))
                })
                .await;
                script.link.send(Control::Overlay(Some(Failure {
                    kind: FailureKind::Other,
                    headline: "Status overlay unavailable".to_owned(),
                    notice: "The overlay surface closed.".to_owned(),
                    causes: Vec::new(),
                })));
                status_until(
                    &mut script.status,
                    "the overlay failure was not shown",
                    |status| {
                        matches!(status, Status::Failed { headline, .. }
                            if headline == "Status overlay unavailable")
                    },
                )
                .await;
                first_release.send(()).unwrap();
                status_until(
                    &mut script.status,
                    "the model load failure did not replace the overlay failure",
                    |status| {
                        matches!(status, Status::Failed { notice, .. }
                            if notice.starts_with("Could not download the speech model."))
                    },
                )
                .await;
                script
                    .link
                    .send(Control::ReloadSpeechModel(ListedSpeech::Catalog(
                        CatalogSpeech::ALL[0],
                    )));
                yield_until("the reload did not show its step", || {
                    script.link.publisher.view().loading == Some(reload_step)
                })
                .await;
                let during = script.link.status();
                second_release.send(()).unwrap();
                pump_until("the reload did not finish", || {
                    script.link.publisher.view().loading.is_none()
                })
                .await;
                script.checkpoint().await;
                let ended = script.link.status();
                if paused {
                    assert_eq!(ended, Status::Paused, "{case}: after the reload");
                    assert_eq!(during, Status::Paused, "{case}: while reloading");
                } else {
                    let progress = Status::Loading {
                        notice: load_notice(reload_step),
                        downloading: true,
                    };
                    assert_eq!(during, progress, "{case}: the reload shows its progress");
                    assert_eq!(
                        script.link.publisher.view().mode,
                        Mode::Idle,
                        "{case}: after the reload"
                    );
                    assert_eq!(ended, Status::Listening, "{case}: after the reload");
                }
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
