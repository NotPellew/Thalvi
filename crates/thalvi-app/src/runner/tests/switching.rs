//! Tests of applying changed settings: rebuilds, the live recognizer switch and the history limit.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::time::Duration;

use thalvi_desktop::audio::InputGate;
use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::engine::CaptureOutcome;
use thalvi_desktop::history::Capture;
use thalvi_desktop::history::Store as History;
use thalvi_desktop::hold::Refusal;
use thalvi_desktop::metrics::{Metrics, Recorder};
use thalvi_desktop::secondary::client::ProviderClient;
use tokio::sync::{oneshot, watch};
use tokio::task::LocalSet;

use super::*;
use crate::runner::rig::{Input, Loaded};
use crate::status::{Failure, Status};

#[tokio::test]
async fn lowering_the_history_limit_trims_saved_dictations_without_another_capture() {
    LocalSet::new()
        .run_until(async {
            let dir = crate::test_scratch::Scratch::new("runner-history");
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
            assert_eq!(
                remaining.expect("lowering the history limit did not trim the saved history")[0]
                    .text,
                "new dictation"
            );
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
                let lab = SwitchLab::new(
                    (0..3).map(|_| thalvi_desktop::recognizer::FakeRecognizer::new().0),
                    (load_entered_tx, load_release_rx),
                )
                .with_replace((replace_entered_tx, replace_release_rx));
                let (link, mut status, running) =
                    start_runner(config(0, None), paused, lab, "unused-rebuild-history");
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
                reached(load_entered).await;
                assert_eq!(
                    matches!(link.status(), Status::Loading { .. }),
                    !paused,
                    "{case}: while building"
                );
                load_release.send(()).unwrap();
                if microphone.is_some() {
                    reached(replace_entered).await;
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
async fn a_rebuild_that_fails_while_paused_shows_the_failure_or_paused_never_listening() {
    LocalSet::new()
        .run_until(async {
            let mut script = FedRun::configured(
                false,
                true,
                FedOptions {
                    rebuild: Some(OnRebuild::Fail),
                    ..FedOptions::default()
                },
            );
            status_until(
                &mut script.status,
                "the app did not start paused",
                |status| *status == Status::Paused,
            )
            .await;
            let mut status = script.status.clone();
            status.borrow_and_update();
            script.link.send(Control::Apply(Box::new(
                DesktopConfig::from_json_str(r#"{"cues":{"wake":false}}"#).unwrap(),
            )));
            let mut seen = Vec::new();
            tokio::time::timeout(WAIT, async {
                loop {
                    let current = status.borrow_and_update().clone();
                    let failed = matches!(
                        &current,
                        Status::Failed { notice, .. }
                            if notice == "The engine could not be rebuilt."
                    );
                    seen.push(current);
                    if failed {
                        break;
                    }
                    status.changed().await.unwrap();
                }
            })
            .await
            .expect("the failed rebuild did not settle");
            assert!(
                seen.iter()
                    .all(|status| !matches!(status, Status::Listening | Status::KeyboardOnly)),
                "a failed rebuild while paused reported listening: {seen:?}"
            );
            script.stop().await;
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn quitting_while_a_rebuild_builds_leaves_its_chosen_microphone_unopened() {
    LocalSet::new()
        .run_until(async {
            let (load_entered_tx, load_entered) = oneshot::channel();
            let (load_release, load_release_rx) = oneshot::channel::<()>();
            let lab = SwitchLab::new(
                (0..2).map(|_| thalvi_desktop::recognizer::FakeRecognizer::new().0),
                (load_entered_tx, load_release_rx),
            );
            let (link, mut status, running) =
                start_runner(feed_config(), false, lab, "unused-quit-rebuild-history");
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
            reached(load_entered).await;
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

impl SwitchLab {
    fn new(
        recognizers: impl IntoIterator<Item = thalvi_desktop::recognizer::FakeRecognizer>,
        load_gate: (oneshot::Sender<()>, oneshot::Receiver<()>),
    ) -> Self {
        Self {
            recognizers: RefCell::new(recognizers.into_iter().collect()),
            load_gate: RefCell::new(Some(load_gate)),
            open_gate: RefCell::new(None),
            replace_gate: RefCell::new(None),
            loads: Cell::new(0),
        }
    }

    fn with_open(self, gate: (oneshot::Sender<()>, oneshot::Receiver<()>)) -> Self {
        *self.open_gate.borrow_mut() = Some(gate);
        self
    }

    fn with_replace(self, gate: (oneshot::Sender<()>, oneshot::Receiver<()>)) -> Self {
        *self.replace_gate.borrow_mut() = Some(gate);
        self
    }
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
            http: ProviderClient::new().unwrap(),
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

fn start_runner(
    config: DesktopConfig,
    paused: bool,
    lab: SwitchLab,
    history: &str,
) -> (
    EngineLink,
    watch::Receiver<Status>,
    tokio::task::JoinHandle<()>,
) {
    let (link, ends, _) = EngineLink::wire(&config, paused);
    let status = link.status_updates();
    let running = spawn_runner(ends, config, paused, lab, history);
    (link, status, running)
}

async fn reached(gate: oneshot::Receiver<()>) {
    tokio::time::timeout(Duration::from_secs(5), gate)
        .await
        .expect("the gate was not reached")
        .expect("the gate was closed");
}

#[tokio::test(start_paused = true)]
async fn switching_the_live_recognizer_shows_loading_until_a_hold_reaches_it() {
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
                let (first_rec, _first_ctl) = thalvi_desktop::recognizer::FakeRecognizer::new();
                let (second_rec, mut second_ctl) = thalvi_desktop::recognizer::FakeRecognizer::new();
                second_ctl.fail("Could not reach the speech server.");

                let (load_entered_tx, load_entered) = oneshot::channel();
                let (load_release, load_release_rx) = oneshot::channel();
                let (open_entered_tx, open_entered) = oneshot::channel();
                let (open_release, open_release_rx) = oneshot::channel();
                let lab = SwitchLab::new(
                    [first_rec, second_rec],
                    (load_entered_tx, load_release_rx),
                )
                .with_open((open_entered_tx, open_release_rx));
                let (link, mut status, running) =
                    start_runner(on_device.clone(), false, lab, "unused-switch-history");

                wait_status(&mut status, "initial recognizer ready", |s| {
                    *s == Status::Listening
                })
                .await;

                link.begin_rebuild();
                link.send(Control::Apply(Box::new(streaming.clone())));
                assert!(matches!(link.status(), Status::Loading { .. }));

                reached(load_entered).await;
                assert!(matches!(link.status(), Status::Loading { .. }));
                if press_during_loading {
                    link.hold_input().set(true);
                    link.hold_input().set(false);
                }

                load_release.send(()).unwrap();
                reached(open_entered).await;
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

/// Saving "Start at login" or "Show in menu" sends the runner nothing, so the next saved look
/// brings the switch along.
#[tokio::test(start_paused = true)]
async fn a_look_change_after_a_login_or_menu_switch_keeps_the_engine() {
    LocalSet::new()
        .run_until(async {
            for (label, switched) in [
                (
                    "start at login",
                    DesktopConfig {
                        start_at_login: true,
                        ..feed_config()
                    },
                ),
                (
                    "show in menu",
                    DesktopConfig {
                        show_in_menu: true,
                        ..feed_config()
                    },
                ),
            ] {
                let mut script = FedRun::configured(
                    false,
                    false,
                    FedOptions {
                        rebuild: Some(OnRebuild::Fail),
                        ..FedOptions::default()
                    },
                );
                status_until(&mut script.status, "the app listened", |status| {
                    *status == Status::Listening
                })
                .await;
                script.link.send(Control::Apply(Box::new(DesktopConfig {
                    look: thalvi_desktop::config::Look::Neon,
                    ..switched
                })));
                script.checkpoint().await;
                assert_eq!(
                    *script.status.borrow(),
                    Status::Listening,
                    "{label}: the look change built a second engine"
                );
                assert_eq!(
                    script.opens.get(),
                    1,
                    "{label}: the look change reopened the microphone"
                );
                script.stop().await;
            }
        })
        .await;
}

/// A setting saved while the first engine build runs must still open the microphone once the
/// build finishes; the saved config waits as pending and `apply` opens what `start` left closed.
#[tokio::test(start_paused = true)]
async fn a_look_change_saved_while_the_engine_starts_still_opens_the_microphone() {
    LocalSet::new()
        .run_until(async {
            for (label, change) in [
                (
                    "look",
                    DesktopConfig {
                        look: thalvi_desktop::config::Look::Neon,
                        ..feed_config()
                    },
                ),
                (
                    "microphone",
                    DesktopConfig {
                        microphone: Some("USB Mic".to_owned()),
                        ..feed_config()
                    },
                ),
            ] {
                let script = FedRun::start(false, false);
                // Sent before the runner's first step, so `open_microphone` at the end of
                // `start` reads it as pending and returns without opening.
                script.link.send(Control::Apply(Box::new(change)));
                pump_until(&format!("{label}: the microphone did not open"), || {
                    matches!(&*script.status.borrow(), Status::Listening) && script.opens.get() >= 1
                })
                .await;
                script.stop().await;
            }
        })
        .await;
}

/// Settings saved while a rebuild builds must still leave the new engine listening, or paused if
/// asked: the last one waits as pending, also when it puts back the config being built.
#[tokio::test(start_paused = true)]
async fn settings_saved_while_the_engine_rebuilds_end_at_listening_or_paused() {
    LocalSet::new()
        .run_until(async {
            // A cues change rebuilds the engine; the load gate holds the rebuild.
            let cues = |wake, accepted| DesktopConfig {
                cues: thalvi_desktop::cues::Cues {
                    wake,
                    accepted,
                    ..feed_config().cues
                },
                ..feed_config()
            };
            let rebuilding = cues(false, true);
            let look = DesktopConfig {
                look: thalvi_desktop::config::Look::Neon,
                ..rebuilding.clone()
            };
            let microphone = DesktopConfig {
                microphone: Some("USB Mic".to_owned()),
                ..rebuilding.clone()
            };
            let put_back = vec![cues(false, false), rebuilding.clone()];
            for (label, saves, pause) in [
                ("look", vec![look.clone()], false),
                ("microphone", vec![microphone], false),
                ("put back", put_back.clone(), false),
                ("look, then paused", vec![look], true),
                ("put back, then paused", put_back, true),
            ] {
                let (load_entered_tx, load_entered) = oneshot::channel();
                let (load_release, load_release_rx) = oneshot::channel();
                let lab = SwitchLab::new(
                    (0..3).map(|_| thalvi_desktop::recognizer::FakeRecognizer::new().0),
                    (load_entered_tx, load_release_rx),
                );
                let (link, mut status, running) = start_runner(
                    feed_config(),
                    false,
                    lab,
                    "unused-apply-during-rebuild-history",
                );
                wait_status(&mut status, "the runner started", |s| {
                    *s == Status::Listening
                })
                .await;

                link.begin_rebuild();
                link.send(Control::Apply(Box::new(rebuilding.clone())));
                reached(load_entered).await;
                let mut current = &rebuilding;
                for save in &saves {
                    if needs_rebuild(current, save) {
                        link.begin_rebuild();
                    }
                    link.send(Control::Apply(Box::new(save.clone())));
                    current = save;
                }
                if pause {
                    link.send(Control::SetListening(false));
                }
                load_release.send(()).unwrap();

                let settled = if pause {
                    Status::Paused
                } else {
                    Status::Listening
                };
                pump_until(
                    &format!("{label}: the status did not settle after the rebuild"),
                    || link.status() == settled && !link.publisher.view().rebuilding,
                )
                .await;
                link.send(Control::Quit);
                running.await.unwrap();
            }
        })
        .await;
}
