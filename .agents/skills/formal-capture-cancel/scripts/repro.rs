//! Replays cancellation after the accepted cue with recognizer close held pending.
use std::cell::RefCell;
use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use thalvi_desktop::audio::InputGate;
use thalvi_desktop::capture::CaptureRoute;
use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::control::{Focus, Permit, Service};
use thalvi_desktop::cues::{Cue, CueError, CueTiming, Mic};
use thalvi_desktop::delivery::{Bound, Delivery, Finished};
use thalvi_desktop::draft::Draft;
use thalvi_desktop::draft::Drafts;
use thalvi_desktop::engine::fakes::{FakeFrames, FakeWake};
use thalvi_desktop::engine::{CaptureOutcome, Captured, CuePlayer, Engine, FrameSource, Parts};
use thalvi_desktop::models::ListedSpeech;
use thalvi_desktop::feed::Feed;
use thalvi_desktop::frame::Frame;
use thalvi_desktop::history::{Capture, Outcome, Store as History};
use thalvi_desktop::hold::{HoldInput, KeyState, ListKey, Presses, Refusal};
use thalvi_desktop::host::{
    App, AppMatchLimit, AudioDelivery, CopyKind, Delivered, Host, HostError, InputCall, Linking, PasteKeys, PasteText, Restored,
    Reference, WebUrl, WindowApp,
};
use thalvi_desktop::learn::{FieldLimit, FieldProbe, Learning, watch};
use thalvi_desktop::metrics::{Dictation, Recorder};
use thalvi_desktop::recognizer::{
    FakeRecognizer, FakeSession, Recognizer, RecognizerError, RecognizerEvent, RecognizerSession,
};
use tokio::sync::{mpsc, oneshot, watch};

/// The app crate's overlay and lighter-model failures, which no replayed control carries.
type Failure = ();
fn note_overlay(_: &mut Option<Failure>, _: Option<Failure>) {}
fn switch_failure(_: String) -> Failure {}

mod command {
    //! The replay never starts a desktop command.
    pub type Command = std::convert::Infallible;
}

#[derive(Clone, Default)]
struct RecordingHost(Arc<Mutex<Vec<&'static str>>>);
impl RecordingHost {
    fn called(&self, call: &'static str) {
        self.0.lock().unwrap().push(call);
    }
}
impl Host for RecordingHost {
    type Target = String;
    fn overlay_takes_clicks(&self) -> bool {
        false
    }
    fn copies_only(&self) -> bool {
        false
    }
    fn is_terminal(&self, _target: &String) -> bool {
        false
    }
    fn watch_field(&self, _target: &String) -> Result<Box<dyn FieldProbe>, FieldLimit> {
        self.called("watch_field");
        Err(FieldLimit::NoAccessibility)
    }
    fn learn_fields(&self, on: bool) -> Result<(), FieldLimit> {
        self.called(if on { "learn_fields:true" } else { "learn_fields:false" });
        Ok(())
    }
    fn writing_target(&self, target: &String) -> Result<WindowApp, AppMatchLimit> {
        Ok(WindowApp::new(target.clone(), ""))
    }
    fn recent_app(&self) -> Result<Option<WindowApp>, AppMatchLimit> {
        Ok(None)
    }
    fn capture_target(&self) -> Result<String, HostError> {
        Ok("Editor".to_owned())
    }
    fn deliver(&self, _: &String, _: &PasteText, _: bool) -> Result<Delivered, HostError> {
        self.called("deliver");
        Ok(Delivered::InWindow)
    }
    fn audio_target(&self) -> Result<Option<String>, HostError> {
        Ok(None)
    }
    fn copy_audio(&self, _: &std::path::Path, _: Option<&String>) -> Result<AudioDelivery, HostError> {
        self.called("copy_audio");
        Ok(AudioDelivery::Copied)
    }
    fn link_reference(
        &self,
        _: &String,
        _: Reference,
        _: &dyn Fn() -> bool,
    ) -> Result<Linking, HostError> {
        self.called("link_reference");
        Ok(Linking::NotOffered)
    }
    fn copy(&self, _: &str, _: CopyKind) -> Result<(), HostError> {
        self.called("copy");
        Ok(())
    }
    fn list_keys(&self, _: bool) -> Result<(), HostError> {
        unreachable!()
    }

    fn paste_keys(&self, _: bool) -> Result<(), HostError> {
        Err(HostError::Unsupported("The replay opens no input session.".to_owned()))
    }
    fn paste_keys_switch(&self) -> PasteKeys {
        PasteKeys::NotOffered
    }
    fn release_keys(&self) -> Result<(), HostError> {
        Err(HostError::Unsupported("The replay opens no input session.".to_owned()))
    }
    fn take_input_calls(&self) -> Vec<InputCall> {
        Vec::new()
    }
    fn restore_clipboard(&self) -> Result<Restored, HostError> {
        Ok(Restored::Nothing)
    }
    fn focus_service(&self, _: Service, _: &Permit) -> Focus {
        self.called("focus_service");
        Focus::Unsupported
    }
    fn focus_app(&self, _: &App) -> Result<String, HostError> {
        self.called("focus_app");
        Ok("App".to_owned())
    }
    fn open_url(&self, _: &WebUrl) -> Result<(), HostError> {
        self.called("open_url");
        Ok(())
    }
    fn open_folder(&self, _: &std::path::Path) -> Result<(), HostError> {
        self.called("open_folder");
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Stop {
    Stopped,
    Busy,
    Refused(String),
}
enum Flow {
    Continue,
    Quit,
}
// INSERT_RUNNER_SOURCE

struct ReloadEngine {
    presses: Presses,
}
impl ReloadEngine {
    fn stop_listening(&mut self) -> Presses {
        self.presses.clone()
    }
    fn resume_listening(&mut self, presses: Presses) {
        self.presses = presses;
    }

    fn set_recordings(&mut self, _: thalvi_desktop::metrics::RecordKinds) {}

    fn set_wake_words(&mut self, _: bool) {}

    async fn retune(&mut self, _: &DesktopConfig) {}
}
/// What `Runner::apply` tells the status; this replay does not read it.
struct ReloadView {
    wake_words: bool,
}
struct ReloadPublisher;
impl ReloadPublisher {
    fn update(&self, change: impl FnOnce(&mut ReloadView)) {
        change(&mut ReloadView { wake_words: true });
    }
}
struct ReloadSession {
    engine: ReloadEngine,
    frames: Option<()>,
}
struct ReloadRunner {
    config: DesktopConfig,
    session: Option<ReloadSession>,
    paused: bool,
    stopping: bool,
    learning: Option<bool>,
    learn_fields: RefCell<Vec<bool>>,
    key_state: watch::Receiver<KeyState>,
    refused: RefCell<Vec<(Refusal, u64)>>,
    entered: Option<oneshot::Sender<()>>,
    release: Option<oneshot::Receiver<bool>>,
    publisher: ReloadPublisher,
}
impl ReloadRunner {
    // INSERT_RELOAD_SOURCE

    fn set_learning(&mut self, on: bool) {
        if self.learning != Some(on) {
            self.learning = Some(on);
            self.learn_fields.borrow_mut().push(on);
        }
    }

    fn set_paste_keys(&self, _: bool) {}

    fn take_history(&self, _: &DesktopConfig) {}
    fn refuse_press(&self, refusal: Refusal, count: u64) {
        self.refused.borrow_mut().push((refusal, count));
    }
    async fn rebuild(&mut self, config: DesktopConfig) {
        self.entered.take().unwrap().send(()).unwrap();
        if self.release.take().unwrap().await.unwrap() {
            self.config = config;
        }
    }
}

#[tokio::test]
async fn settings_apply_reports_presses_during_successful_and_failed_rebuilds() {
    let config = DesktopConfig::from_json_str("{}").unwrap();
    let next = DesktopConfig::from_json_str(
        r#"{"stt":{"entries":[{"kind":"realtime","id":"r","name":"Realtime","active":true,"address":"ws://127.0.0.1:9012","model":"m"}]}}"#,
    )
    .unwrap();
    for rebuilt in [true, false] {
        for (tapped, before_apply) in [(true, false), (false, false), (true, true), (false, true)] {
            let (input, key) = HoldInput::new();
            let mut presses = Presses::new(key.clone());
            presses.skip();
            let (entered, started) = oneshot::channel();
            let (finish, release) = oneshot::channel();
            let mut runner = ReloadRunner {
                config: config.clone(),
                session: Some(ReloadSession {
                    engine: ReloadEngine { presses },
                    frames: Some(()),
                }),
                paused: false,
                stopping: false,
                learning: None,
                learn_fields: RefCell::default(),
                key_state: key,
                refused: RefCell::default(),
                entered: Some(entered),
                release: Some(release),
                publisher: ReloadPublisher,
            };
            if before_apply {
                input.set(true);
                if tapped {
                    input.set(false);
                }
            }
            tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(runner.apply_engine(next.clone()), async {
                    started.await.unwrap();
                    if !before_apply {
                        input.set(true);
                        if tapped {
                            input.set(false);
                        }
                    }
                    finish.send(rebuilt).unwrap();
                });
            })
            .await
            .unwrap();
            assert_eq!(
                *runner.refused.borrow(),
                [(Refusal::MicrophoneClosed, 1)],
                "RELOAD_PRESS_SILENTLY_DROPPED: rebuilt={rebuilt}, tapped={tapped}"
            );
            assert_eq!(
                runner.config,
                if rebuilt {
                    next.clone()
                } else {
                    config.clone()
                }
            );
            let engine = &mut runner.session.as_mut().unwrap().engine;
            assert_eq!(pressed(&mut engine.presses), 0, "RELOAD_PRESS_RECOUNTED");
            if !tapped {
                input.set(false);
            }
            input.set(true);
            assert!(
                engine.presses.take().is_some(),
                "RELOAD_FRESH_PRESS_DISCARDED"
            );
            assert_eq!(engine.presses.take_lost(), 0);
        }
    }
}

struct ImmediateCues;
impl CuePlayer for ImmediateCues {
    fn timing_since(&self, _: std::time::Instant) -> Option<CueTiming> {
        None
    }

    fn renew(&self) {}

    async fn play(&self, _: Cue, _: Mic) -> Result<Option<CueTiming>, CueError> {
        Ok(None)
    }
}

struct CloseGate {
    entered: oneshot::Sender<()>,
    release: oneshot::Receiver<()>,
}
struct HeldRecognizer {
    inner: FakeRecognizer,
    gate: Mutex<Option<CloseGate>>,
}
struct HeldSession {
    inner: FakeSession,
    gate: CloseGate,
}
impl Recognizer for HeldRecognizer {
    type Session = HeldSession;
    async fn connect(&self) -> Result<Self::Session, RecognizerError> {
        let gate = self.gate.lock().unwrap().take().unwrap();
        Ok(HeldSession {
            inner: self.inner.connect().await?,
            gate,
        })
    }
}
impl RecognizerSession for HeldSession {
    async fn send_frame(&mut self, frame: &Frame) -> Result<(), RecognizerError> {
        self.inner.send_frame(frame).await
    }
    async fn next_event(&mut self) -> Result<RecognizerEvent, RecognizerError> {
        self.inner.next_event().await
    }
    async fn cancel(self) {
        self.inner.cancel().await;
    }
    async fn close(self) {
        self.gate.entered.send(()).unwrap();
        self.gate.release.await.unwrap();
        self.inner.close().await;
    }
}

#[tokio::test(start_paused = true)]
async fn cancellation_before_close_returns_must_not_deliver() {
    closing_capture(true).await;
}

#[tokio::test(start_paused = true)]
async fn a_press_while_close_is_pending_is_reported_without_losing_delivery() {
    closing_capture(false).await;
}

async fn closing_capture(cancel: bool) {
    tokio::task::LocalSet::new().run_until(closing_capture_local(cancel)).await;
}

async fn closing_capture_local(cancel: bool) {
    let config = DesktopConfig::from_json_str(r#"{"ending_pause":{"paste":0}}"#).unwrap();
    let (inner, mut server) = FakeRecognizer::new();
    let (entered_tx, entered) = oneshot::channel();
    let (release, release_rx) = oneshot::channel();
    let recognizer = HeldRecognizer {
        inner,
        gate: Mutex::new(Some(CloseGate {
            entered: entered_tx,
            release: release_rx,
        })),
    };
    let gate = InputGate::default();
    let (mut frames, _feed) = FakeFrames::new(&gate);
    let (wake, _wake_control) = FakeWake::new();
    let (hold_input, hold) = HoldInput::new();
    let runner_key = hold.clone();
    let (mut engine, handle) = Engine::new(
        Parts {
            recognizer,
            wake,
            cues: ImmediateCues,
            gate,
            http: reqwest::Client::new(),
            chat: None,
            hold,
            notice: Box::new(|_| {}),
            status: Box::new(|_| {}),
        },
        &config,
        Recorder::disabled(),
    );
    server.ready();
    server.emit(Ok(RecognizerEvent::Final("keep me paste that".to_owned())));
    let (send, mut controls) = mpsc::unbounded_channel();
    let (consumed, consumed_rx) = oneshot::channel();
    let consumed = Mutex::new(Some(consumed));
    let mut requests = Requests::default();
    let driven = drive(
        async {
            match engine.capture(&mut frames, None).await {
                Captured::Settled(settled) => settled.outcome,
                Captured::Finishing(step) => {
                    let over = || engine.end_capture();
                    step.finish(frames.locked(), over).await.outcome
                }
            }
        },
        &mut controls,
        || {
            handle.cancel();
            if let Some(signal) = consumed.lock().unwrap().take() {
                signal.send(()).unwrap();
            }
        },
        &mut requests,
    );
    let ordering = async {
        entered.await.unwrap();
        if cancel {
            send.send(Control::Cancel).unwrap();
            consumed_rx.await.unwrap();
        } else {
            hold_input.set(true);
            hold_input.set(false);
        }
        release.send(()).unwrap();
        // Keep the channel open until drive finishes; disconnection is a separate Quit input.
        send
    };
    let (outcome, _sender) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(driven, ordering)
    })
    .await
    .expect("the event-driven replay must finish");
    assert_eq!(
        engine.take_ignored(),
        if cancel {
            vec![]
        } else {
            vec![Refusal::Capturing]
        },
        "PRESS_DURING_CLOSE_SILENTLY_DROPPED"
    );
    let host = RecordingHost::default();
    let delivery = Delivery::new(host.clone());
    let recorder = Recorder::disabled();
    let bound = delivery.bind(&recorder).await;
    let history = Arc::new(History::at(
        std::env::temp_dir().join(format!("formal-cancel-history-{cancel}.json")),
    ));
    let drafts = Arc::new(Drafts::default());
    let mut key = Presses::new(runner_key);
    let learning = Arc::new(Learning::default());
    let (watch_enabled, _) = watch::channel(false);
    let mut watch_cancel = None;
    let finished = if let Some(outcome) = &outcome {
        Settling {
            delivery: &delivery,
            history: &history,
            drafts: &drafts,
            config: &config,
            recorder: &recorder,
            dictation: None,
            length_stop: false,
            learning: &learning,
            watch_enabled: &watch_enabled,
            watch_cancel: &mut watch_cancel,
        }
        .settle(outcome, None, requests.ended, &bound, &mut key, |_, _| {})
        .await
    } else {
        None
    };
    let delivered = finished.as_ref().is_some_and(|finished| finished.delivered);
    let calls = host.0.lock().unwrap().clone();
    eprintln!(
        "Cancel consumed while close pending; outcome={outcome:?}; ended={}; delivered={delivered}; host calls={calls:?}",
        requests.ended
    );
    assert!(
        if cancel {
            !delivered && calls.is_empty()
        } else {
            delivered && calls == ["deliver"]
        },
        "CANCEL_REACHED_DELIVERY: a consumed Cancel must prevent host delivery"
    );
    // The history is written on a blocking thread: wait for the one entry, bounded.
    let entries = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let entries = history.list().unwrap();
            if !entries.is_empty() {
                return entries;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the cancelled capture's text was not kept");
    assert_eq!(
        (entries.len(), entries[0].outcome, entries[0].text.as_str()),
        (
            1,
            if cancel {
                Outcome::Cancelled
            } else {
                Outcome::Accepted
            },
            "keep me"
        ),
        "a consumed Cancel keeps the dictated text once, as cancelled"
    );
    assert_eq!(
        drafts.view().map(|draft| draft.original),
        Some("keep me".to_owned())
    );
}

#[tokio::test(start_paused = true)]
async fn no_rebuild_apply_handoff_keeps_holds_and_reports_taps() {
    let config = DesktopConfig::from_json_str("{}").unwrap();
    for retune in [false, true] {
        for tapped in [false, true] {
            let gate = InputGate::default();
            let (mut frames, _feed) = FakeFrames::new(&gate);
            let (wake, wake_control) = FakeWake::new();
            let (recognizer, _server) = FakeRecognizer::new();
            let (input, hold) = HoldInput::new();
            let mut runner = ReloadRunner {
                config: config.clone(),
                session: Some(ReloadSession {
                    engine: ReloadEngine {
                        presses: Presses::new(hold.clone()),
                    },
                    frames: Some(()),
                }),
                paused: false,
                stopping: false,
                learning: None,
                learn_fields: RefCell::default(),
                key_state: hold.clone(),
                refused: RefCell::default(),
                entered: None,
                release: None,
                publisher: ReloadPublisher,
            };
            let notices = Arc::new(Mutex::new(Vec::new()));
            let recorded = Arc::clone(&notices);
            let (mut engine, _) = Engine::new(
                Parts {
                    recognizer,
                    wake,
                    cues: ImmediateCues,
                    gate,
                    http: reqwest::Client::new(),
                    chat: None,
                    hold,
                    notice: Box::new(move |notice| recorded.lock().unwrap().push(notice.to_owned())),
                    status: Box::new(|_| {}),
                },
                &config,
                Recorder::disabled(),
            );
            let (send, mut control) = mpsc::unbounded_channel::<Control>();
            let mut first = Box::pin(engine.listen(&mut frames));
            tokio::select! {
                biased;
                result = &mut first => panic!("listener ended: {result:?}"),
                () = std::future::ready(()) => {}
            }
            assert_eq!(wake_control.resets(), 1);
            let mut next = config.clone();
            if retune {
                next.recordings.metrics = !next.recordings.metrics;
            }
            send.send(Control::Apply(Box::new(next))).unwrap();
            let apply = tokio::select! {
                _ = &mut first => panic!("unexpected trigger"),
                message = control.recv() => message.unwrap(),
            };
            drop(first);
            input.set(true);
            if tapped {
                input.set(false);
            }
            if let Control::Apply(config) = apply {
                runner.apply_engine(*config).await;
            }
            assert!(runner.refused.borrow().is_empty());
            let result =
                tokio::time::timeout(Duration::from_millis(5), engine.listen(&mut frames)).await;
            if tapped {
                assert!(result.is_err(), "a released tap must not capture");
                assert_eq!(
                    *notices.lock().unwrap(),
                    vec![Refusal::TooQuick.notice().to_owned()],
                    "HANDOFF_PRESS_SILENTLY_DROPPED"
                );
                assert!(engine.take_ignored().is_empty());
            } else {
                assert_eq!(
                    result.unwrap().unwrap(),
                    thalvi_desktop::engine::WakeTrigger::Key,
                    "HANDOFF_PRESS_SILENTLY_DROPPED"
                );
                assert!(engine.take_ignored().is_empty());
                assert!(notices.lock().unwrap().is_empty());
            }
        }
    }
}
