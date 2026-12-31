//! The capture engine on a paused clock, with a fake microphone, wake word, cues and recognizer.

#![cfg(test)]

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::json;
#[cfg(target_os = "linux")]
use thalvi_desktop::audio::AudioError;
use thalvi_desktop::audio::InputGate;
use thalvi_desktop::capture::{CaptureRequest, CaptureRoute};
use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::cues::Cue;
use thalvi_desktop::engine::fakes::{
    CueControl, CueLog, FakeCuePlayer, FakeFrames, FakeWake, FrameFeed, WakeControl,
};
use thalvi_desktop::engine::{
    AudioHoldOutcome, CaptureError, CaptureOutcome, Captured, Engine, EngineHandle, EngineState,
    Feedback, FinishCancel, FrameSource, Parts, Settled, SubmitPreview, WakeTrigger,
};
use thalvi_desktop::frame::{FRAME_SAMPLES, Frame};
use thalvi_desktop::hold::{Action, HoldInput, KeyBind, KeyMode, KeyName};
use thalvi_desktop::host::WindowApp;
use thalvi_desktop::metrics::{RecordKinds, Recorder};
use thalvi_desktop::recognizer::{FakeCall, FakeControl, FakeRecognizer, RecognizerEvent};
use thalvi_desktop::wake::WakeEvent;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// A chat answer that streams `$text` and ends.
macro_rules! says {
    ($text:literal) => {
        concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"",
            $text,
            "\"}}]}\n\ndata: [DONE]\n\n"
        )
    };
}

mod capture;
mod commands;
mod endings;
mod failures;
mod fed;
mod final_text;
mod hold;
mod keys;
mod limits;
mod lock;
mod metrics;
mod polling;
mod recordings;
mod release;
mod writing;

type TestEngine = Engine<FakeRecognizer, FakeWake, FakeCuePlayer>;

const FRAME_MS: u64 = 80;

/// The paste pause the countdown tests below were written around, longer than the default.
const SLOW_PASTE: &str = r#"{"ending_pause": {"paste": 2.5}}"#;

#[derive(Clone, Copy)]
enum Kind {
    Quiet,
    /// Untagged silence, for the tail after quiet speech has been heard.
    Silence,
    Voice,
    /// Low noise the detector calls speech normally but not while an ending is pending.
    Hiss,
    /// A short word from the committed dictation fixture, attenuated to about -40 dBFS.
    QuietWord,
    /// A longer passage from that fixture, attenuated the same way.
    QuietPassage,
}

/// Speech from the committed dictation fixture, its peak at about -40 dBFS; the normal detector
/// hears it where the strict one does not.
fn quiet_speech() -> &'static [Frame] {
    static FRAMES: OnceLock<Vec<Frame>> = OnceLock::new();
    FRAMES.get_or_init(|| {
        let wav = include_bytes!("../../../../.github/scripts/e2e/fixtures/dictation-feed.wav");
        wav[44..]
            .as_chunks::<{ 2 * FRAME_SAMPLES }>()
            .0
            .iter()
            .map(|chunk| {
                std::array::from_fn(|i| i16::from_le_bytes([chunk[2 * i], chunk[2 * i + 1]]) / 100)
            })
            .collect()
    })
}

/// Silence, numbered by its `id` so a test can tell which frame reached the recognizer.
fn quiet(id: usize) -> Frame {
    let mut frame = [0; FRAME_SAMPLES];
    frame[0] = i16::try_from(id).unwrap();
    frame
}

/// A frame numbered like [`quiet`] with one sample of `peak`.
fn peaking(id: usize, peak: i16) -> Frame {
    let mut frame = quiet(id);
    frame[1] = peak;
    frame
}

/// A frame loud enough for a wake on it to count.
fn audible(id: usize) -> Frame {
    peaking(id, 1_500)
}

/// A 140 Hz buzz with harmonics and a slow swell, standing in for a voice.
fn voiced(id: usize) -> Frame {
    std::array::from_fn(|i| {
        let t = f64::from(u32::try_from(id * FRAME_SAMPLES + i).unwrap()) / 16_000.0;
        let swell = 0.6 + 0.4 * (2.0 * std::f64::consts::PI * 4.0 * t).sin();
        let buzz: f64 = (1..=12)
            .map(|h| (2.0 * std::f64::consts::PI * 140.0 * f64::from(h) * t).sin() / f64::from(h))
            .sum();
        #[expect(
            clippy::cast_possible_truncation,
            reason = "amplitude stays below 16 bits"
        )]
        let sample = (buzz * 4000.0 * swell) as i16;
        sample
    })
}

fn hiss(id: usize) -> Frame {
    let mut state = u32::try_from(id).unwrap() + 1;
    std::array::from_fn(|_| {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        i16::try_from(i32::try_from((state >> 16) % 101).unwrap() - 50).unwrap()
    })
}

impl Kind {
    fn frame(self, id: usize) -> Frame {
        match self {
            Self::Quiet => quiet(id),
            Self::Silence => [0; FRAME_SAMPLES],
            Self::Voice => voiced(id),
            Self::Hiss => hiss(id),
            Self::QuietWord | Self::QuietPassage => {
                let limit = if matches!(self, Self::QuietWord) {
                    5
                } else {
                    20
                };
                quiet_speech()
                    .get(id.saturating_sub(3))
                    .filter(|_| id.saturating_sub(3) < limit)
                    .copied()
                    .unwrap_or_else(|| quiet(id))
            }
        }
    }
}

/// The first sample of each frame, to compare frames readably.
fn tags(frames: &[Frame]) -> Vec<i16> {
    frames.iter().map(|frame| frame[0]).collect()
}

fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

async fn settle() {
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
}

struct Rig {
    feed: FrameFeed,
    wake: WakeControl,
    cues: CueControl,
    server: FakeControl,
    handle: EngineHandle,
    gate: InputGate,
    notices: Rc<RefCell<Vec<String>>>,
    /// The engine feedback the rig captured.
    status_log: StatusLog,
    /// The dictation key.
    key: HoldInput,
}

/// The engine feedback a rig captures: how often it reported a streaming hold release, and every
/// state it published.
#[derive(Clone, Default)]
struct StatusLog {
    releases: Rc<Cell<u32>>,
    states: Rc<RefCell<Vec<EngineState>>>,
}

impl StatusLog {
    fn sink(&self) -> Box<dyn Fn(Feedback<'_>)> {
        let log = self.clone();
        Box::new(move |feedback| match feedback {
            Feedback::StreamingHoldReleased => log.releases.set(log.releases.get() + 1),
            Feedback::State(state) => log.states.borrow_mut().push(state.clone()),
            Feedback::KeyRefused(_) => {}
        })
    }
}

impl Rig {
    fn new(config: &str) -> (Self, TestEngine, FakeFrames) {
        Self::recording(config, Recorder::disabled())
    }

    fn recording(config: &str, recorder: Recorder) -> (Self, TestEngine, FakeFrames) {
        let (rig, engine, frames) = Self::build(config, recorder);
        (rig, engine, frames)
    }

    /// A rig whose writing endpoint is the app-owned chat runtime.
    fn with_chat(
        config: &DesktopConfig,
        recorder: Recorder,
        chat: thalvi_desktop::chat::Chat,
    ) -> (Self, TestEngine, FakeFrames) {
        let gate = InputGate::default();
        let (frames, feed) = FakeFrames::new(&gate);
        let (wake_detector, wake) = FakeWake::new();
        let (cue_player, cues) = FakeCuePlayer::new();
        let notices = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&notices);
        let status_log = StatusLog::default();
        let (key, hold) = HoldInput::new();
        let (recognizer, server) = FakeRecognizer::new();
        let (engine, handle) = Engine::new(
            Parts {
                recognizer,
                wake: wake_detector,
                cues: cue_player,
                gate: gate.clone(),
                chat: Some(chat),
                http: reqwest::Client::new(),
                hold,
                notice: Box::new(move |notice| sink.borrow_mut().push(notice.to_owned())),
                status: status_log.sink(),
            },
            config,
            recorder,
        );
        (
            Self {
                feed,
                wake,
                cues,
                server,
                handle,
                gate,
                notices,
                status_log,
                key,
            },
            engine,
            frames,
        )
    }

    /// A rig whose recognizer loads a model on this computer, which the test steps through.
    fn loading(config: &str, recorder: Recorder) -> (Self, TestEngine, FakeFrames) {
        Self::assemble(config, recorder, FakeRecognizer::on_device(), None)
    }

    /// Like [`loading`](Self::loading), but the microphone keeps only `limit` unread frames.
    fn loading_with_queue(
        config: &str,
        recorder: Recorder,
        limit: usize,
    ) -> (Self, TestEngine, FakeFrames) {
        Self::assemble(config, recorder, FakeRecognizer::on_device(), Some(limit))
    }

    fn build(config: &str, recorder: Recorder) -> (Self, TestEngine, FakeFrames) {
        Self::assemble(config, recorder, FakeRecognizer::new(), None)
    }

    fn assemble(
        config: &str,
        recorder: Recorder,
        (recognizer, server): (FakeRecognizer, FakeControl),
        queue: Option<usize>,
    ) -> (Self, TestEngine, FakeFrames) {
        let config = DesktopConfig::from_json_str(config).unwrap();
        let gate = InputGate::default();
        let (frames, feed) = match queue {
            Some(limit) => FakeFrames::capped(&gate, limit),
            None => FakeFrames::new(&gate),
        };
        let (wake_detector, wake) = FakeWake::new();
        let (cue_player, cues) = FakeCuePlayer::new();
        let notices = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&notices);
        let status_log = StatusLog::default();
        let (key, hold) = HoldInput::new();
        let (engine, handle) = Engine::new(
            Parts {
                recognizer,
                wake: wake_detector,
                cues: cue_player,
                gate: gate.clone(),
                chat: None,
                http: reqwest::Client::new(),
                hold,
                notice: Box::new(move |notice| sink.borrow_mut().push(notice.to_owned())),
                status: status_log.sink(),
            },
            &config,
            recorder,
        );
        (
            Self {
                feed,
                wake,
                cues,
                server,
                handle,
                gate,
                notices,
                status_log,
                key,
            },
            engine,
            frames,
        )
    }

    fn now(&self) -> u64 {
        u64::try_from(self.cues.elapsed().as_millis()).unwrap()
    }

    /// Moves the clock to `at` milliseconds from the start, letting everything due run.
    async fn at(&self, at: u64) {
        let now = self.now();
        assert!(at >= now, "time only moves forward: {at} < {now}");
        tokio::time::advance(ms(at - now)).await;
        settle().await;
    }

    /// Sends a frame every 80 ms until `until`, then moves the clock there.
    async fn feed_until(&self, until: u64, kind: Kind) {
        let mut next = (self.now() / FRAME_MS + 1) * FRAME_MS;
        while next <= until {
            self.at(next).await;
            self.feed
                .send(kind.frame(usize::try_from(next / FRAME_MS).unwrap()));
            settle().await;
            next += FRAME_MS;
        }
        self.at(until).await;
    }

    async fn finals(&self, text: &str) {
        self.server
            .emit(Ok(RecognizerEvent::Final(text.to_owned())));
        settle().await;
    }

    async fn partial(&self, text: &str) {
        self.server
            .emit(Ok(RecognizerEvent::Partial(text.to_owned())));
        settle().await;
    }

    /// The wake word is heard at the current time.
    async fn wake_word(&self) {
        self.wake.fire(WakeEvent::Capture);
        self.feed.send(audible(0));
        settle().await;
    }

    /// Wake word at 0 and the recognizer ready at once: audio flows from the end of the wake cue.
    async fn open(&mut self) {
        self.wake_word().await;
        self.server.ready();
        settle().await;
        self.at(230).await;
    }

    fn sent(&self) -> Vec<Frame> {
        frames_of(self.server.calls())
    }

    fn cue_log(&self) -> Vec<(u64, CueLog)> {
        self.cues
            .log()
            .into_iter()
            .map(|(at, log)| (u64::try_from(at.as_millis()).unwrap(), log))
            .collect()
    }

    /// When `cue` started playing, each time.
    fn started(&self, cue: Cue) -> Vec<u64> {
        self.cue_log()
            .into_iter()
            .filter(|(_, log)| *log == CueLog::Started(cue))
            .map(|(at, _)| at)
            .collect()
    }

    fn state(&self) -> EngineState {
        self.handle.state().borrow().clone()
    }

    fn notices(&self) -> Vec<String> {
        self.notices.borrow().clone()
    }
}

fn frames_of(calls: Vec<FakeCall>) -> Vec<Frame> {
    calls
        .into_iter()
        .filter_map(|call| match call {
            FakeCall::Frame(frame) => Some(*frame),
            _ => None,
        })
        .collect()
}

/// Runs a capture and finishes its words right after, as the runner does. `finishing` is given
/// what cancels the finishing, once there is one.
async fn settled(
    engine: &mut TestEngine,
    frames: &mut impl FrameSource,
    window: Option<WindowApp>,
    finishing: impl FnOnce(FinishCancel),
) -> Settled {
    match engine.capture(frames, window).await {
        Captured::Settled(settled) => settled,
        Captured::Finishing(step) => {
            finishing(step.canceller());
            step.finish(frames.locked(), || engine.end_capture()).await
        }
    }
}

/// What [`settled`] hands on for delivery, for a capture not cancelled while it is finished.
async fn capture(
    engine: &mut TestEngine,
    frames: &mut impl FrameSource,
    window: Option<WindowApp>,
) -> CaptureOutcome {
    settled(engine, frames, window, |_| {}).await.outcome
}

/// Runs a wake then a capture on the engine, as a caller would.
fn capture_task(
    engine: TestEngine,
    frames: impl FrameSource + 'static,
) -> JoinHandle<CaptureOutcome> {
    capture_in(engine, frames, WakeTrigger::Capture, None)
}

fn capture_in(
    mut engine: TestEngine,
    mut frames: impl FrameSource + 'static,
    trigger: WakeTrigger,
    window: Option<WindowApp>,
) -> JoinHandle<CaptureOutcome> {
    tokio::task::spawn_local(async move {
        assert_eq!(engine.listen(&mut frames).await.unwrap(), trigger);
        let outcome = capture(&mut engine, &mut frames, window).await;
        engine.finish().await;
        outcome
    })
}

/// Like [`capture_in`], with what cancels the finishing once the recognizer is released.
fn cancellable_task(
    mut engine: TestEngine,
    mut frames: FakeFrames,
    trigger: WakeTrigger,
) -> (JoinHandle<CaptureOutcome>, oneshot::Receiver<FinishCancel>) {
    let (send, finishing) = oneshot::channel();
    let task = tokio::task::spawn_local(async move {
        assert_eq!(engine.listen(&mut frames).await.unwrap(), trigger);
        let settled = settled(&mut engine, &mut frames, None, |cancel| {
            assert!(send.send(cancel).is_ok());
        })
        .await;
        engine.finish().await;
        settled.outcome
    });
    (task, finishing)
}

/// The result of `task`, failing instead of waiting forever when it never ends.
async fn finished<T>(task: JoinHandle<T>) -> T {
    tokio::time::timeout(Duration::from_secs(120), task)
        .await
        .expect("the task never ended")
        .unwrap()
}

fn failed(error: CaptureError) -> CaptureOutcome {
    CaptureOutcome::Failed {
        error,
        recoverable_text: None,
    }
}

fn accepted(route: CaptureRoute, text: &str) -> CaptureOutcome {
    CaptureOutcome::Accepted(CaptureRequest {
        route,
        text: text.to_owned(),
    })
}

/// Scripts for the commands that run without a spoken ending.
const COMMANDS: &str = r#"{
    "apps": {"editor": {"classes": ["Code"], "input_keys": ["ctrl", "l"]}},
    "scripts": [
        {"phrase": "open the project page", "action": "open_url",
         "destination": "https://github.com/NotPellew/Thalvi", "label": "the project page"},
        {"phrase": "switch to editor", "action": "focus_app", "destination": "editor"}
    ]
}"#;

fn pending_task(text: &str, waiting_for_quiet: bool) -> EngineState {
    EngineState::PendingEnding {
        route: CaptureRoute::Task,
        text: text.to_owned(),
        waiting_for_quiet,
        preview: None,
    }
}

/// A capture that says "live words paste that" at 1000 and is delivered at 3500.
async fn say_the_line(rig: &mut Rig) {
    rig.open().await;
    say_the_line_after_open(rig).await;
}

/// The rest of [`say_the_line`], for a capture the test opened itself.
async fn say_the_line_after_open(rig: &mut Rig) {
    rig.feed_until(1000, Kind::Quiet).await;
    rig.finals("live words paste that").await;
    rig.feed_until(3499, Kind::Quiet).await;
    rig.at(3500).await;
}

fn record_dir(name: &str) -> std::path::PathBuf {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("engine-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn read_lines(path: &std::path::Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn events(lines: &[serde_json::Value]) -> Vec<(String, String)> {
    lines
        .iter()
        .map(|line| {
            (
                line["event"].as_str().unwrap().to_owned(),
                line["outcome"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn duration_of(lines: &[serde_json::Value], event: &str) -> f64 {
    lines.iter().find(|line| line["event"] == event).unwrap()["duration_ms"]
        .as_f64()
        .unwrap()
}

const METRICS_ONLY: RecordKinds = RecordKinds {
    metrics: true,
    text: false,
    audio: false,
};

const AUDIO_AND_METRICS: RecordKinds = RecordKinds {
    metrics: true,
    text: false,
    audio: true,
};

/// Listens until a dictation wake, then writes the recordings out.
fn listen_task(
    mut engine: TestEngine,
    mut frames: FakeFrames,
    listens: usize,
) -> JoinHandle<Vec<WakeTrigger>> {
    tokio::task::spawn_local(async move {
        let mut triggers = Vec::new();
        for _ in 0..listens {
            triggers.push(engine.listen(&mut frames).await.unwrap());
        }
        engine.finish().await;
        triggers
    })
}

/// The dictation folders (`<date>/<time>`) under `root`, in name order.
fn dictation_dirs(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let subdirs = |dir: &std::path::Path| -> Vec<std::path::PathBuf> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut paths: Vec<_> = entries
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.is_dir())
            .collect();
        paths.sort();
        paths
    };
    subdirs(root).iter().flat_map(|day| subdirs(day)).collect()
}

/// Sends frames tagged `from..=to`, none of them a wake.
async fn hear(rig: &Rig, from: usize, to: usize) {
    for id in from..=to {
        rig.feed.send(audible(id));
        settle().await;
    }
}

fn wake_lines(dir: &std::path::Path, event: &str) -> Vec<serde_json::Value> {
    read_lines(&dir.join("metrics.jsonl"))
        .into_iter()
        .filter(|line| line["event"] == event)
        .collect()
}

/// Runs a hold then its capture on the engine, as a caller would.
fn hold_task(engine: TestEngine, frames: impl FrameSource + 'static) -> JoinHandle<CaptureOutcome> {
    capture_in(engine, frames, WakeTrigger::Key, None)
}

impl Rig {
    /// The key goes down at the current time.
    async fn press(&self) {
        settle().await;
        self.key.set(true);
        settle().await;
    }

    async fn release(&self, at: u64) {
        self.at(at).await;
        self.key.set(false);
        settle().await;
    }

    /// The key goes down at 0 and the recognizer is ready at once: audio flows from the end of
    /// the start cue.
    async fn hold(&mut self) {
        self.press().await;
        self.server.ready();
        settle().await;
        self.at(230).await;
    }
}

#[derive(Clone, Copy)]
enum Say {
    Partial(&'static str),
    Final(&'static str),
}

impl Rig {
    async fn say(&self, at: u64, say: Say) {
        self.feed_until(at, Kind::Voice).await;
        match say {
            Say::Partial(text) => self.partial(text).await,
            Say::Final(text) => self.finals(text).await,
        }
    }
}

/// What the fake chat endpoint does with a request.
#[derive(Clone, Copy)]
enum Chat {
    /// Streams what the test pushes through the [`ChatFeed`].
    Live,
    Status(u16),
    /// Takes the request and never answers.
    Stall,
    /// Answers with this event stream and ends it.
    Stream(&'static str),
    /// Answers with this event stream, this many milliseconds after the request.
    After(u64, &'static str),
}

/// Pushes streamed answer text to the fake chat endpoint's client.
struct ChatFeed(tokio::sync::mpsc::UnboundedSender<Vec<u8>>);

impl ChatFeed {
    fn text(&self, piece: &str) {
        let event = json!({"choices": [{"delta": {"content": piece}}]});
        self.0
            .send(format!("data: {event}\n\n").into_bytes())
            .unwrap();
    }

    /// Streams reasoning, the way llama.cpp sends it.
    fn thinking(&self, piece: &str) {
        let event = json!({"choices": [{"delta": {"reasoning_content": piece}}]});
        self.0
            .send(format!("data: {event}\n\n").into_bytes())
            .unwrap();
    }

    fn finish(self) {
        self.0.send(b"data: [DONE]\n\n".to_vec()).unwrap();
    }
}

/// What the fake chat endpoint was asked.
struct Asked {
    path: String,
    authorization: Option<String>,
    body: serde_json::Value,
}

async fn chat(
    reply: Chat,
) -> (
    String,
    tokio::sync::mpsc::UnboundedReceiver<Asked>,
    ChatFeed,
) {
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::body::{Body, to_bytes};
    use axum::extract::Request;
    use axum::http::{StatusCode, header};
    use axum::response::{IntoResponse, Response};

    let (asked_tx, asked) = tokio::sync::mpsc::unbounded_channel();
    let (feed_tx, feed_rx) = tokio::sync::mpsc::unbounded_channel();
    let feed_rx = Arc::new(Mutex::new(Some(feed_rx)));
    let app = Router::new().fallback(move |request: Request| {
        let asked_tx = asked_tx.clone();
        let feed_rx = Arc::clone(&feed_rx);
        async move {
            let path = request.uri().path().to_owned();
            let authorization = request
                .headers()
                .get(header::AUTHORIZATION)
                .map(|value| value.to_str().unwrap().to_owned());
            let body = to_bytes(request.into_body(), usize::MAX).await.unwrap();
            let _ = asked_tx.send(Asked {
                path,
                authorization,
                body: serde_json::from_slice(&body).unwrap(),
            });
            let events = |body: Body| -> Response {
                Response::builder()
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(body)
                    .unwrap()
            };
            match reply {
                Chat::Live => {
                    let rx = feed_rx.lock().unwrap().take().unwrap();
                    events(Body::from_stream(futures_util::stream::unfold(
                        rx,
                        |mut rx| async move {
                            rx.recv()
                                .await
                                .map(|chunk| (Ok::<_, std::convert::Infallible>(chunk), rx))
                        },
                    )))
                }
                Chat::Status(code) => StatusCode::from_u16(code).unwrap().into_response(),
                Chat::Stall => std::future::pending().await,
                Chat::Stream(text) => events(Body::from(text)),
                Chat::After(delay, text) => {
                    tokio::time::sleep(ms(delay)).await;
                    events(Body::from(text))
                }
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (url, asked, ChatFeed(feed_tx))
}

/// The next request the fake chat endpoint got, failing instead of waiting forever when none comes.
async fn request(asked: &mut tokio::sync::mpsc::UnboundedReceiver<Asked>) -> Asked {
    tokio::time::timeout(Duration::from_secs(5), asked.recv())
        .await
        .expect("no request reached the writing endpoint")
        .unwrap()
}

fn with_writing(url: &str) -> String {
    format!(
        r#"{{"ending_pause": {{"paste": 2.5}}, "writing": {{"url": "{url}", "model": "m", "api_key": "k"}}}}"#
    )
}

const WORDS: &str = "tell Anna I'm late";

/// The two ways to ask for a dictation to be written out.
#[derive(Clone, Copy, Debug)]
enum Ask {
    /// The spoken ending "write that out" in a wake-word capture.
    Ending,
    /// Holding the write key.
    Key,
}

impl Rig {
    async fn press_write(&self) {
        settle().await;
        self.key.set_write(true);
        settle().await;
    }

    async fn release_write(&self, at: u64) {
        self.at(at).await;
        self.key.set_write(false);
        settle().await;
    }

    /// Waits, for a few seconds of the paused clock, until the engine is in `expected`.
    async fn state_is(&self, expected: EngineState) {
        let mut state = self.handle.state();
        let reached = tokio::time::timeout(
            Duration::from_secs(5),
            state.wait_for(|state| *state == expected),
        )
        .await;
        assert!(
            reached.is_ok(),
            "the state never became {expected:?}; it is {:?}",
            self.state()
        );
    }

    async fn show_live_submit(&self) {
        if let EngineState::PendingEnding {
            route: CaptureRoute::Submit,
            preview: Some(preview),
            ..
        } = self.state()
        {
            preview.shown();
            settle().await;
        }
    }

    /// Reports the live Submit confirmation for `text` as shown, failing clearly without one.
    async fn confirm_submit(&self, text: &str) {
        let state = self.state();
        assert!(
            matches!(
                &state,
                EngineState::PendingEnding {
                    route: CaptureRoute::Submit,
                    text: shown,
                    waiting_for_quiet: false,
                    preview: Some(_),
                } if shown == text
            ),
            "no live submit confirmation: {state:?}"
        );
        self.show_live_submit().await;
    }

    fn show_live_submit_previews(&self) -> AbortOnDrop {
        let mut states = self.handle.state();
        AbortOnDrop(tokio::task::spawn_local(async move {
            loop {
                if let EngineState::PendingEnding {
                    route: CaptureRoute::Submit,
                    preview: Some(preview),
                    ..
                } = states.borrow_and_update().clone()
                {
                    preview.shown();
                }
                if states.changed().await.is_err() {
                    break;
                }
            }
        }))
    }

    async fn live_submit_preview(
        &self,
        expected: &str,
        expected_waiting_for_quiet: bool,
    ) -> SubmitPreview {
        let mut states = self.handle.state();
        let observed = tokio::time::timeout(
            Duration::from_secs(5),
            states.wait_for(|state| {
                matches!(
                    state,
                    EngineState::PendingEnding {
                        route: CaptureRoute::Submit,
                        preview: Some(_),
                        ..
                    }
                )
            }),
        )
        .await
        .expect("the engine should ask for a live Submit preview")
        .unwrap();
        let EngineState::PendingEnding {
            route: CaptureRoute::Submit,
            text,
            waiting_for_quiet,
            preview: Some(preview),
        } = &*observed
        else {
            unreachable!()
        };
        assert_eq!(text, expected);
        assert_eq!(*waiting_for_quiet, expected_waiting_for_quiet);
        preview.clone()
    }
}

impl Ask {
    fn trigger(self) -> WakeTrigger {
        match self {
            Self::Ending => WakeTrigger::Capture,
            Self::Key => WakeTrigger::Key,
        }
    }

    fn start(
        self,
        engine: TestEngine,
        frames: impl FrameSource + 'static,
    ) -> JoinHandle<CaptureOutcome> {
        capture_in(engine, frames, self.trigger(), None)
    }

    /// Says `words` and asks for them to be written out, up to the moment the engine hands them
    /// to the writing model.
    async fn say(self, rig: &mut Rig, words: &str) {
        match self {
            Self::Ending => {
                rig.open().await;
                rig.feed_until(1000, Kind::Quiet).await;
                rig.finals(&format!("{words} write that out")).await;
                rig.feed_until(3499, Kind::Quiet).await;
                // The pause is over at 3500 and the accepted cue ends 100 ms later.
                rig.at(3600).await;
            }
            Self::Key => {
                rig.press_write().await;
                rig.server.ready();
                settle().await;
                rig.at(230).await;
                rig.feed_until(1000, Kind::Voice).await;
                rig.partial(words).await;
                rig.release_write(1200).await;
                rig.feed_until(1250, Kind::Voice).await;
                rig.finals(words).await;
                rig.at(1350).await;
            }
        }
    }
}

fn cleaning(url: &str) -> String {
    with_writing(url).replace(
        r#""model": "m""#,
        r#""model": "m", "clean_dictation": true, "prompt": "REWRITE", "openings": [{"phrase": "tell anna", "prompt": "OPENING"}], "apps": [{"app": "kitty", "prompt": "APP"}]"#,
    )
}

fn capture_flow_sources(dir: &std::path::Path) -> Vec<String> {
    read_lines(&dir.join("metrics.jsonl"))
        .iter()
        .filter(|row| row["event"] == "desktop_capture_flow")
        .map(|row| row["source"].as_str().unwrap().to_owned())
        .collect()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_native_cue_player_reports_the_latest_calls_first_sample_timing() {
    use std::io::Write;
    use std::time::Instant;
    use thalvi_desktop::cues::{CueError, Cues, Mic};
    use thalvi_desktop::engine::{CpalCuePlayer, CuePlayer};

    const TEST: &str = "the_native_cue_player_reports_the_latest_calls_first_sample_timing";
    const CHECKED: &str = "Checked the native cue timing";
    if std::env::var_os("THALVI_PRIVATE_ALSA_TEST").is_some() {
        let player = CpalCuePlayer::new(Cues::default(), InputGate::default());
        let called = Instant::now();
        assert_eq!(player.timing_since(called), None);
        let outcome = player.play(Cue::Wake, Mic::Open).await;
        let timing = player
            .timing_since(called)
            .expect("the output callback reported the first sample");
        match outcome {
            Ok(returned) => assert_eq!(returned, Some(timing)),
            // ALSA's null output may reject pausing after the sample has arrived.
            Err(CueError::Failed(error)) if error.to_string().contains("snd_pcm_pause") => {}
            Err(error) => panic!("{error}"),
        }
        assert_eq!(player.timing_since(Instant::now()), None);
        println!("{CHECKED}");
        return;
    }

    // ALSA reads its configuration process-wide, so only the child gets a software output.
    let config = std::env::temp_dir().join(format!("thalvi-cue-alsa-{}.conf", std::process::id()));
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
    let result = result
        .expect("the native cue timing test finished")
        .unwrap();
    let stdout = String::from_utf8_lossy(&result.stdout);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        result.status.success() && stdout.contains(CHECKED),
        "{stdout}\n{stderr}"
    );
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A key row the tests press, as Settings → Listening & keys → Keys holds it.
fn bind(action: Action, mode: KeyMode, key: &str) -> KeyBind {
    KeyBind::new(action, mode, KeyName::parse(key).unwrap())
}

impl Rig {
    /// The key of row `row` goes down at the current time, as a bind or the hook reports it.
    async fn press_row(&self, row: usize, bind: &KeyBind) {
        settle().await;
        self.key.key(row, bind, true);
        settle().await;
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_closed_microphone_reports_its_failure_through_the_frame_source_trait() {
    use std::io::Write;
    use thalvi_desktop::audio::Microphone;

    const TEST: &str = "a_closed_microphone_reports_its_failure_through_the_frame_source_trait";
    const CHECKED: &str = "Checked the trait's failure report";
    if std::env::var_os("THALVI_NULL_INPUT_TEST").is_some() {
        let (mut microphone, mut frames) = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let mut microphone =
                        Microphone::new(InputGate::default(), None, Recorder::disabled().metrics());
                    let frames = microphone.open().expect("the null input opens");
                    (microphone, frames)
                })
                .join()
                .unwrap()
        });
        microphone.pause();
        assert_eq!(
            FrameSource::failure(&mut frames),
            Some(AudioError::Closed),
            "the trait impl must report what the microphone's Frames report"
        );
        println!("{CHECKED}");
        return;
    }

    // ALSA reads its configuration process-wide, so only the child gets the software input.
    let config =
        std::env::temp_dir().join(format!("thalvi-input-alsa-{}.conf", std::process::id()));
    std::fs::File::create_new(&config)
        .unwrap()
        .write_all(b"pcm.!default { type null }\n")
        .unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--nocapture"])
            .env("ALSA_CONFIG_PATH", &config)
            .env("THALVI_NULL_INPUT_TEST", "1")
            .kill_on_drop(true)
            .output(),
    )
    .await;
    std::fs::remove_file(&config).unwrap();
    let result = result.expect("the null-input trait test finished").unwrap();
    let stdout = String::from_utf8_lossy(&result.stdout);
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        result.status.success() && stdout.contains(CHECKED),
        "{stdout}\n{stderr}"
    );
}
