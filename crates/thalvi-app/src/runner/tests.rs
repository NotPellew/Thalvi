//! The rigs and helpers the runner's tests share; the tests sit in `tests/`, one file per concern.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::Future;
use std::rc::Rc;
use std::sync::{Arc, Mutex, mpsc as std_mpsc};
use std::time::Duration;

use serde_json::Value;
use thalvi_desktop::audio::{InputGate, Microphone};
use thalvi_desktop::chosen::{Chosen, Preload};
use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::delivery::Delivery;
use thalvi_desktop::draft::Drafts;
use thalvi_desktop::engine::{CpalCuePlayer, FrameSource};
use thalvi_desktop::history::Store as History;
use thalvi_desktop::host::{AudioDelivery, CopyKind, Host, StatusAnnouncer, WindowApp};
use thalvi_desktop::learn::Learning;
use thalvi_desktop::metrics::{Event, Metrics, Recorder};
use thalvi_desktop::secondary::client::ProviderClient;
use thalvi_desktop::wake::WakeEngine;
use tokio::sync::{mpsc, oneshot, watch};

use super::rig::{Input, Loaded, audio_thread_crashed};
use super::*;
use crate::status::{Failure, FailureKind, Status};
use crate::update::Stop;

mod fed;
mod idle;
mod loading;
mod lock;
mod microphone;
mod notices;
mod pick;
mod privacy;
mod publisher;
mod requests;
mod settle;
mod switching;

const WAIT: Duration = Duration::from_secs(5);

/// The title of every window [`TestHost`] names.
const WINDOW_TITLE: &str = "Vexillon title";

type FieldReads = VecDeque<Result<String, thalvi_desktop::learn::FieldEnd>>;

/// The reads a watched field will give.
#[derive(Clone, Default)]
struct FieldSource(Arc<Mutex<FieldReads>>);

impl FieldSource {
    fn text(&self, text: &str) {
        self.0.lock().unwrap().push_back(Ok(text.to_owned()));
    }

    fn end(&self, end: thalvi_desktop::learn::FieldEnd) {
        self.0.lock().unwrap().push_back(Err(end));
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
        self.source
            .0
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Ok(String::new()))
    }
}

#[derive(Clone, Default)]
struct TestProbe {
    source: FieldSource,
    gate: Arc<Mutex<Option<FieldGate>>>,
    limit: Option<thalvi_desktop::learn::FieldLimit>,
}

impl thalvi_desktop::learn::FieldProbe for TestProbe {
    fn field(
        self: Box<Self>,
        _pasted: &str,
    ) -> Result<Box<dyn thalvi_desktop::learn::Field>, thalvi_desktop::learn::FieldLimit> {
        if let Some(limit) = self.limit {
            return Err(limit);
        }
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

enum AudioFault {
    Busy(oneshot::Sender<std::path::PathBuf>),
    FocusLost,
}

type NextAudioFault = Arc<Mutex<Option<AudioFault>>>;

/// What happens while the next pull request is linked, which then succeeds.
type WhileLinking = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

struct DeliverGate {
    entered: oneshot::Sender<()>,
    release: std_mpsc::Receiver<()>,
}

type DeliverGateSlot = Arc<Mutex<Option<DeliverGate>>>;

/// The window and the calls a host saw.
#[derive(Clone, Default)]
pub(super) struct TestHost(
    pub(super) Arc<Mutex<Vec<&'static str>>>,
    pub(super) Arc<Mutex<Vec<String>>>,
    Arc<Mutex<Option<TestProbe>>>,
    Arc<Mutex<Option<thalvi_desktop::learn::FieldLimit>>>,
    NextAudioFault,
    Option<super::command::Toggle>,
    Front,
    WhileLinking,
    DeliverGateSlot,
);

/// The window in front.
#[derive(Clone)]
struct Front(Arc<Mutex<&'static str>>);

impl Default for Front {
    fn default() -> Self {
        Self(Arc::new(Mutex::new("Editor")))
    }
}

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
                limit: None,
            }))),
            Arc::new(Mutex::new(None)),
            NextAudioFault::default(),
            None,
            Front::default(),
            WhileLinking::default(),
            DeliverGateSlot::default(),
        )
    }

    fn gated(source: FieldSource, gate: FieldGate) -> Self {
        Self(
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Some(TestProbe {
                source,
                gate: Arc::new(Mutex::new(Some(gate))),
                limit: None,
            }))),
            Arc::new(Mutex::new(None)),
            NextAudioFault::default(),
            None,
            Front::default(),
            WhileLinking::default(),
            DeliverGateSlot::default(),
        )
    }

    /// The limit comes at the paste, or `later` from looking for the field.
    fn limit(limit: thalvi_desktop::learn::FieldLimit, later: bool) -> Self {
        let host = Self::default();
        if later {
            *host.2.lock().unwrap() = Some(TestProbe {
                limit: Some(limit),
                ..TestProbe::default()
            });
        } else {
            *host.3.lock().unwrap() = Some(limit);
        }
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
            WINDOW_TITLE,
        ))
    }

    fn overlay_takes_clicks(&self) -> bool {
        false
    }

    fn recent_app(&self) -> Result<Option<WindowApp>, thalvi_desktop::host::AppMatchLimit> {
        Ok(Some(WindowApp::new("Editor", "")))
    }

    fn capture_target(&self) -> Result<String, thalvi_desktop::host::HostError> {
        Ok((*self.6.0.lock().unwrap()).to_owned())
    }

    fn deliver(
        &self,
        _: &String,
        text: &thalvi_desktop::host::PasteText,
        _: bool,
    ) -> Result<thalvi_desktop::host::Delivered, thalvi_desktop::host::HostError> {
        self.called("deliver");
        if let Some(gate) = self.8.lock().unwrap().take() {
            let _ = gate.entered.send(());
            gate.release
                .recv_timeout(WAIT)
                .expect("the test released delivery");
        }
        self.1.lock().unwrap().push(text.as_str().to_owned());
        Ok(thalvi_desktop::host::Delivered::InWindow)
    }

    fn link_reference(
        &self,
        _: &String,
        _: thalvi_desktop::host::Reference,
        _: &dyn Fn() -> bool,
    ) -> Result<thalvi_desktop::host::Linking, thalvi_desktop::host::HostError> {
        self.called("link_reference");
        Ok(match self.7.lock().unwrap().take() {
            Some(happens) => {
                happens();
                thalvi_desktop::host::Linking::Linked
            }
            None => thalvi_desktop::host::Linking::NotOffered,
        })
    }

    fn audio_target(&self) -> Result<Option<String>, thalvi_desktop::host::HostError> {
        self.called("audio_target");
        Ok(Some("T3 Code".to_owned()))
    }

    fn copy_audio(
        &self,
        path: &std::path::Path,
        into: Option<&String>,
    ) -> Result<AudioDelivery, thalvi_desktop::host::HostError> {
        let fault = self.4.lock().unwrap().take();
        let paste = into.is_some() && !matches!(fault, Some(AudioFault::FocusLost));
        self.called(if paste { "paste_audio" } else { "copy_audio" });
        if let Some(AudioFault::Busy(refuse)) = fault {
            refuse.send(path.to_owned()).unwrap();
            return Err(thalvi_desktop::host::HostError::NothingTyped(
                "The clipboard is busy.".to_owned(),
            ));
        }
        self.1.lock().unwrap().push(path.display().to_string());
        Ok(if paste {
            AudioDelivery::PasteRequested
        } else {
            AudioDelivery::Copied
        })
    }

    fn copy(&self, text: &str, _kind: CopyKind) -> Result<(), thalvi_desktop::host::HostError> {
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

    fn list_keys(&self, on: bool) -> Result<(), thalvi_desktop::host::HostError> {
        self.called(if on { "list_keys:on" } else { "list_keys:off" });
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

    fn focus_service(
        &self,
        service: thalvi_desktop::control::Service,
        permit: &thalvi_desktop::control::Permit,
    ) -> thalvi_desktop::control::Focus {
        use thalvi_desktop::control::{Focus, Service};
        permit
            .step("Foreground change", || {
                self.called("focus_service");
                if let Some(key) = &self.5 {
                    key.press().unwrap();
                }
                match service {
                    Service::Spotify => Focus::Unconfirmed,
                    Service::YouTube => Focus::Unsupported,
                }
            })
            .unwrap_or_else(Focus::Stopped)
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
    fail_rebuild: bool,
    cancel_on_audio_error: Option<mpsc::UnboundedSender<Control>>,
    /// Holds the next open of the microphone until the test sends; dropping the sender crashes it.
    held_open: Rc<RefCell<Option<oneshot::Receiver<()>>>>,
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
    held_open: Rc<RefCell<Option<oneshot::Receiver<()>>>>,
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
        } else if self.fail_rebuild {
            return std::future::ready(Err(Failure {
                kind: FailureKind::Recognizer,
                notice: "The engine could not be rebuilt.".to_owned(),
                headline: "Engine failed".to_owned(),
                causes: Vec::new(),
            }));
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
            http: ProviderClient::new().unwrap(),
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
            held_open: Rc::clone(&self.held_open),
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
        self.wait_while_held().await?;
        Ok(self.open_stream())
    }

    async fn replace(self) -> Result<(Self, Result<Self::Frames, Failure>), Failure> {
        self.wait_while_held().await?;
        Ok(self.open_stream())
    }
}

impl LabMic {
    /// Waits in a task of its own, as the real microphone opens; a dropped sender panics it.
    async fn wait_while_held(&self) -> Result<(), Failure> {
        let held = self.held_open.borrow_mut().take();
        if let Some(held) = held {
            tokio::spawn(async move { held.await.unwrap() })
                .await
                .map_err(|error| audio_thread_crashed(&error))?;
        }
        Ok(())
    }

    fn open_stream(mut self) -> (Self, Result<LabFrames, Failure>) {
        self.opens.set(self.opens.get() + 1);
        if self.missing.get() {
            assert!(
                self.opens.get() < 100,
                "a missing microphone was opened again and again"
            );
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
            failed_reads: 0,
        };
        (self, Ok(frames))
    }
}

struct LabFrames {
    frames: thalvi_desktop::engine::fakes::FakeFrames,
    cancel_on_audio_error: Option<mpsc::UnboundedSender<Control>>,
    /// Reads that returned the stream's failure; a runner that keeps reading a stopped microphone is spinning.
    failed_reads: u32,
}

impl FrameSource for LabFrames {
    async fn next(
        &mut self,
    ) -> Result<thalvi_desktop::frame::Queued, thalvi_desktop::audio::AudioError> {
        let next = self.frames.next().await;
        if next.is_err() {
            self.failed_reads += 1;
            assert!(
                self.failed_reads < 100,
                "a microphone that stopped was read again and again"
            );
            if let Some(control) = self.cancel_on_audio_error.take() {
                control.send(Control::Cancel).unwrap();
            }
        }
        next
    }
}

fn feed_config() -> DesktopConfig {
    DesktopConfig::from_json_str(r#"{"ending_pause":{"paste":0},"history":{"enabled":false}}"#)
        .unwrap()
}

fn spawn_runner<S: Rig<Host = TestHost> + 'static>(
    ends: RunnerEnds,
    config: DesktopConfig,
    paused: bool,
    rig: S,
    history: impl Into<std::path::PathBuf>,
) -> tokio::task::JoinHandle<()> {
    tokio::task::spawn_local(ends.run(
        config,
        paused,
        rig,
        Arc::new(Delivery::new(TestHost::default())),
        Arc::new(History::at(history)),
        Arc::new(Drafts::default()),
    ))
}

struct FedRun {
    link: EngineLink,
    running: tokio::task::JoinHandle<()>,
    wake: thalvi_desktop::engine::fakes::WakeControl,
    server: thalvi_desktop::recognizer::FakeControl,
    cues: thalvi_desktop::engine::fakes::CueControl,
    opens: Rc<Cell<u32>>,
    /// Whether the next open finds no microphone.
    missing: Rc<Cell<bool>>,
    /// The next open waits for this.
    held_open: Rc<RefCell<Option<oneshot::Receiver<()>>>>,
    feed: Rc<RefCell<Option<thalvi_desktop::engine::fakes::FrameFeed>>>,
    host_calls: Arc<Mutex<Vec<&'static str>>>,
    audio_fault: NextAudioFault,
    front: Front,
    while_linking: WhileLinking,
    deliver_gate: DeliverGateSlot,
    texts: Arc<Mutex<Vec<String>>>,
    status: watch::Receiver<Status>,
    audio: watch::Receiver<AudioStatus>,
    feeding: watch::Receiver<bool>,
}

#[derive(Clone, Copy)]
enum OnRebuild {
    Pause,
    Fail,
}

struct FedOptions {
    config: DesktopConfig,
    history: Arc<History>,
    drafts: Arc<Drafts>,
    recorder: Recorder,
    local: Option<Arc<dyn Preload>>,
    rebuild: Option<OnRebuild>,
    cancel_on_audio_error: bool,
    stop_during_focus: bool,
    held_open: Option<oneshot::Receiver<()>>,
    announcer: Option<Arc<dyn StatusAnnouncer>>,
    switches: HostSwitches,
}

impl Default for FedOptions {
    fn default() -> Self {
        Self {
            config: feed_config(),
            history: Arc::new(History::at("unused-scripted-feed")),
            drafts: Arc::default(),
            recorder: Recorder::disabled(),
            local: None,
            rebuild: None,
            cancel_on_audio_error: false,
            stop_during_focus: false,
            held_open: None,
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

        // Before the runner can log: a line first logged while the capture starts can stay off.
        take_warnings();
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
        let missing = Rc::new(Cell::new(missing));
        let held_open = Rc::new(RefCell::new(options.held_open));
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
            missing: Rc::clone(&missing),
            feed: Rc::clone(&feed),
            wake: RefCell::new(Some(wake_detector)),
            recognizer: RefCell::new(Some(recognizer)),
            cues: RefCell::new(Some(cues)),
            local: options.local,
            recorder: RefCell::new(Some(options.recorder)),
            pause_on_rebuild: matches!(options.rebuild, Some(OnRebuild::Pause))
                .then(|| link.control.clone()),
            fail_rebuild: matches!(options.rebuild, Some(OnRebuild::Fail)),
            cancel_on_audio_error: options.cancel_on_audio_error.then(|| link.control.clone()),
            held_open: Rc::clone(&held_open),
        };
        let host_calls = Arc::new(Mutex::new(Vec::new()));
        let texts = Arc::new(Mutex::new(Vec::new()));
        let audio_fault = NextAudioFault::default();
        let front = Front::default();
        let while_linking = WhileLinking::default();
        let deliver_gate = DeliverGateSlot::default();
        let host = TestHost(
            Arc::clone(&host_calls),
            Arc::clone(&texts),
            Arc::new(Mutex::new(None)),
            Arc::new(Mutex::new(None)),
            Arc::clone(&audio_fault),
            options.stop_during_focus.then(|| link.command.clone()),
            front.clone(),
            Arc::clone(&while_linking),
            Arc::clone(&deliver_gate),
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
            options.drafts,
        ));
        Self {
            link,
            running,
            wake,
            server,
            cues: cue_control,
            opens,
            missing,
            held_open,
            feed,
            host_calls,
            audio_fault,
            front,
            while_linking,
            deliver_gate,
            texts,
            status,
            audio,
            feeding,
        }
    }

    fn send_frame(&self, frame: &thalvi_desktop::frame::Frame) {
        self.feed
            .borrow()
            .as_ref()
            .expect("the microphone was not open")
            .send(*frame);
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

    async fn listening(&self) {
        yield_until("listening never started", || {
            matches!(&*self.status.borrow(), Status::Listening)
        })
        .await;
    }

    async fn checkpoint(&self) {
        let (reply, done) = oneshot::channel();
        self.link.send(Control::RestartIfIdle(Restart::new(
            |_| Err(Stop::Refused("Observation only.".to_owned())),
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

thread_local! {
    static WARNINGS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Keeps each warning on the thread that logged it, apart from the tests running beside it.
struct ThreadLog;

impl std::io::Write for ThreadLog {
    fn write(&mut self, line: &[u8]) -> std::io::Result<usize> {
        WARNINGS.with_borrow_mut(|warnings| {
            warnings.push(String::from_utf8_lossy(line).into_owned());
        });
        Ok(line.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Takes the warnings this thread logged since the last call or [`FedRun`]; the first call in the
/// process starts keeping them.
fn take_warnings() -> Vec<String> {
    static KEEPING: std::sync::Once = std::sync::Once::new();
    KEEPING.call_once(|| {
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_writer(|| ThreadLog)
            .without_time()
            .try_init()
            .ok();
    });
    WARNINGS.take()
}

fn recorded_events(dir: &std::path::Path, event: Event) -> Vec<Value> {
    let log = std::fs::read_to_string(dir.join("metrics.jsonl")).unwrap();
    log.lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|line| line["event"] == event.name())
        .collect()
}
