//! The rigs and helpers the runner's tests share; the tests sit in `tests/`, one file per concern.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::Future;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use thalvi_desktop::audio::{InputGate, Microphone};
use thalvi_desktop::chosen::{Chosen, Preload};
use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::delivery::Delivery;
use thalvi_desktop::draft::Drafts;
use thalvi_desktop::engine::{CpalCuePlayer, FrameSource};
use thalvi_desktop::history::Store as History;
use thalvi_desktop::host::{Host, StatusAnnouncer, WindowApp};
use thalvi_desktop::learn::Learning;
use thalvi_desktop::metrics::{Event, Metrics, Recorder};
use thalvi_desktop::wake::WakeEngine;
use tokio::sync::{mpsc, oneshot, watch};

use super::rig::{Input, Loaded};
use super::*;
use crate::status::{Failure, Status};
use crate::update::Stop;

mod fed;
mod loading;
mod microphone;
mod notices;
mod publisher;
mod requests;
mod settle;
mod switching;

const WAIT: Duration = Duration::from_secs(5);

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

fn recorded_events(dir: &std::path::Path, event: Event) -> Vec<Value> {
    let log = std::fs::read_to_string(dir.join("metrics.jsonl")).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    log.lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|line| line["event"] == event.name())
        .collect()
}
