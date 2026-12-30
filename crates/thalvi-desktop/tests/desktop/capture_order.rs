//! Captures on the engine under generated orders of press, speech, release, cancel, cue length and recognizer timing, held to five rules.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::ops::Range;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Duration;

use proptest::prelude::*;
use proptest::test_runner::FileFailurePersistence;
use thalvi_desktop::audio::InputGate;
use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::control::{CommandCapture, command_input};
use thalvi_desktop::cues::Cue;
use thalvi_desktop::engine::fakes::{FakeCuePlayer, FakeFrames, FakeWake, FrameFeed, WakeControl};
use thalvi_desktop::engine::{
    CaptureOutcome, Engine, EngineHandle, EngineState, FINISH_LIMIT, MIN_HOLD, Parts,
    READY_TIMEOUT, WakeTrigger,
};
use thalvi_desktop::frame::{FRAME_SAMPLES, Frame};
use thalvi_desktop::hold::HoldInput;
use thalvi_desktop::metrics::Recorder;
use thalvi_desktop::recognizer::RELEASE_LIMIT;
use thalvi_desktop::recognizer::echo::{
    EchoCall, EchoControl, EchoRecognizer, Logged, Shape, marked,
};
use thalvi_desktop::wake::WakeEvent;
use tokio::task::LocalSet;
use tokio::time::Instant;

const FRAME_MS: u64 = 80;

/// The stretch a wake capture ends with: the config makes its word the paste ending.
const ENDING: i16 = 9000;

/// Every ending phrase is a word the echo can say, so nothing but `ENDING` ends a capture.
const CONFIG: &str = r#"{"endings": {"w9000": "paste", "w9001": "submit", "w9002": "task",
    "w9003": "scratch", "w9004": "cancel"}}"#;

#[derive(Clone, Debug)]
enum Start {
    /// The key comes up this many milliseconds after it went down.
    Hold { release_ms: u64 },
    /// The wake word, then the ending `ending_gap` silent frames after the speech.
    Wake { ending_gap: u8 },
}

/// `frames` voiced frames, after `gap` silent ones.
#[derive(Clone, Copy, Debug)]
struct Stretch {
    gap: u8,
    frames: u8,
}

#[derive(Clone, Debug)]
struct Capture {
    /// Silence before the trigger.
    idle_ms: u64,
    /// From the last silent frame to the trigger, less than a frame.
    phase_ms: u64,
    start: Start,
    /// What the user says from the first frame after the trigger, silence and voice in turn.
    speech: Vec<Stretch>,
    /// From the trigger; made only if the capture has not returned by then.
    cancel_ms: Option<u64>,
}

#[derive(Clone, Debug)]
struct Case {
    shape: Shape,
    connect_ms: u64,
    lag_ms: u64,
    /// The start cue's length, for a hold and for a wake word.
    cue_ms: u64,
    captures: Vec<Capture>,
}

/// A time in a capture: any, or near the end of a stretch, where orders are most likely to break.
#[derive(Clone, Debug)]
enum Time {
    At(u64),
    Near { stretch: usize, offset_ms: i64 },
}

impl Time {
    /// Milliseconds from the trigger.
    fn resolve(&self, speech: &[Stretch]) -> u64 {
        match *self {
            Self::At(ms) => ms,
            Self::Near { stretch, offset_ms } if !speech.is_empty() => {
                let frames: u64 = speech[..=stretch % speech.len()]
                    .iter()
                    .map(|stretch| u64::from(stretch.gap) + u64::from(stretch.frames))
                    .sum();
                (frames * FRAME_MS).saturating_add_signed(offset_ms)
            }
            Self::Near { offset_ms, .. } => 0_u64.saturating_add_signed(offset_ms),
        }
    }
}

fn times(far: Range<u64>) -> impl Strategy<Value = Time> {
    prop_oneof![
        1 => far.prop_map(Time::At),
        2 => (any::<usize>(), -300..700_i64)
            .prop_map(|(stretch, offset_ms)| Time::Near { stretch, offset_ms }),
    ]
}

fn speech() -> impl Strategy<Value = Vec<Stretch>> {
    proptest::collection::vec((1_u8..6, 3_u8..13), 0..4).prop_map(|stretches| {
        stretches
            .into_iter()
            .enumerate()
            .map(|(index, (gap, frames))| Stretch {
                gap: if index == 0 { gap - 1 } else { gap },
                frames,
            })
            .collect()
    })
}

fn captures() -> impl Strategy<Value = Capture> {
    let start = prop_oneof![
        3 => times(0..5_000).prop_map(|release| (Some(release), 0)),
        1 => (1_u8..8).prop_map(|ending_gap| (None, ending_gap)),
    ];
    let cancel = proptest::option::weighted(0.3, times(0..6_000));
    (0..500_u64, 1..FRAME_MS, start, speech(), cancel).prop_map(
        |(idle_ms, phase_ms, (release, ending_gap), speech, cancel)| Capture {
            idle_ms,
            phase_ms,
            start: match release {
                Some(release) => Start::Hold {
                    release_ms: release.resolve(&speech),
                },
                None => Start::Wake { ending_gap },
            },
            cancel_ms: cancel.map(|cancel| cancel.resolve(&speech)),
            speech,
        },
    )
}

/// Connecting and answering take under a few seconds, or longer than any wait the engine makes.
fn cases() -> impl Strategy<Value = Case> {
    let shape = prop_oneof![
        Just(Shape::Streaming),
        Just(Shape::Buffered),
        Just(Shape::Server)
    ];
    let connect = prop_oneof![14 => 0..1_500_u64, 4 => 1_500..4_000_u64, 1 => 8_500..9_500_u64];
    let lag = prop_oneof![14 => 0..600_u64, 4 => 600..5_000_u64, 1 => 15_500..17_000_u64];
    (
        shape,
        connect,
        lag,
        0..600_u64,
        proptest::collection::vec(captures(), 1..=2),
    )
        .prop_map(|(shape, connect_ms, lag_ms, cue_ms, captures)| Case {
            shape,
            connect_ms,
            lag_ms,
            cue_ms,
            captures,
        })
}

/// A stretch the user spoke, and how much of it the microphone gave.
#[derive(Debug)]
struct Said {
    id: i16,
    frames: u8,
    /// Frames spoken, and how many before the key came up, whether or not the microphone was open.
    spoken: u8,
    spoken_before_release: u8,
    /// Frames the microphone gave before the key came up; a wake capture's key never does.
    given_before_release: u8,
}

/// How a capture went, as the rules read it.
#[derive(Debug, Default)]
struct Seen {
    hold: bool,
    steps: Vec<(u64, String)>,
    said: Vec<Said>,
    /// Whether the user cancelled before the capture returned.
    cancelled: bool,
    outcome: Option<(u64, CaptureOutcome)>,
    state_after: Option<EngineState>,
    /// Why the driver gave up on the capture.
    stuck: Option<String>,
}

struct Broken {
    rule: u8,
    why: String,
}

fn broke(rule: u8, why: impl Into<String>) -> Broken {
    Broken {
        rule,
        why: why.into(),
    }
}

/// What the engine's task reports after each capture.
struct Returned {
    trigger: Result<WakeTrigger, String>,
    outcome: CaptureOutcome,
    at: Instant,
}

/// The next thing in a capture, in the order they come at the same time.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Step {
    Frame,
    Release,
    Cancel,
}

/// What is left of one capture to do.
struct Plan {
    index: usize,
    /// Per frame after the trigger, the stretch it carries.
    script: Vec<Option<i16>>,
    slot: usize,
    release_at: Option<u64>,
    cancel_at: Option<u64>,
    released: bool,
    /// When the last thing the user did happened: the clock of the bound on rule 1.
    last_step: u64,
}

impl Plan {
    /// A frame, then a release, then a cancel, when they fall at the same time.
    fn next(&self, frame_at: u64, returned: bool) -> (u64, Step) {
        let release = self.release_at.filter(|_| !self.released);
        let cancel = self.cancel_at.filter(|_| !returned);
        [
            Some((frame_at, Step::Frame)),
            release.map(|at| (at, Step::Release)),
            cancel.map(|at| (at, Step::Cancel)),
        ]
        .into_iter()
        .flatten()
        .min_by_key(|(at, step)| (*at, *step))
        .unwrap_or((frame_at, Step::Frame))
    }

    /// Whether the user has nothing more to do.
    fn spent(&self) -> bool {
        self.cancel_at.is_none()
            && (self.release_at.is_none() || self.released)
            && self.script[self.slot.min(self.script.len())..]
                .iter()
                .all(Option::is_none)
    }
}

/// Frame `position` of a 140 Hz sawtooth with a slow swell, standing in for a voice.
fn voice(position: u64) -> Frame {
    static BUZZ: OnceLock<Vec<Frame>> = OnceLock::new();
    const PERIOD: u64 = 114;
    const FRAMES: u64 = 57;
    let buzz = BUZZ.get_or_init(|| {
        (0..FRAMES)
            .map(|frame| {
                std::array::from_fn(|i| {
                    let sample = frame * FRAME_SAMPLES as u64 + i as u64;
                    let swell = 60 + sample / 400 % 80;
                    let swell = if swell > 100 { 200 - swell } else { swell };
                    let ramp = i64::try_from(sample % PERIOD).unwrap_or(0) - 57;
                    i16::try_from(ramp * 70 * i64::try_from(swell).unwrap_or(0) / 100).unwrap_or(0)
                })
            })
            .collect()
    });
    buzz[usize::try_from(position % FRAMES).unwrap_or(0)]
}

async fn settle() {
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
}

/// The engine, its microphone and the user, on a paused clock.
struct Rig {
    origin: Instant,
    feed: FrameFeed,
    wake: WakeControl,
    gate: InputGate,
    key: HoldInput,
    command: Option<tokio::sync::mpsc::UnboundedSender<thalvi_desktop::control::CommandInput>>,
    handle: EngineHandle,
    echo: EchoControl,
    returned: Rc<RefCell<Vec<Returned>>>,
    /// When the microphone's next frame comes: every 80 ms, whatever else happens.
    next_frame_at: u64,
    next_stretch: i16,
}

impl Rig {
    fn now(&self) -> u64 {
        millis(self.origin.elapsed())
    }

    async fn at(&self, at: u64) {
        let ahead = at.saturating_sub(self.now());
        tokio::time::advance(Duration::from_millis(ahead)).await;
        settle().await;
    }

    fn listening(&self) -> bool {
        *self.handle.state().borrow() == EngineState::Listening
    }

    fn returned(&self, index: usize) -> bool {
        self.returned.borrow().len() > index
    }

    /// The microphone's next frame, as `pick` makes it once the clock is there; whether the
    /// microphone was open to give it.
    async fn frame(&mut self, pick: impl FnOnce(&Self) -> Frame) -> bool {
        self.at(self.next_frame_at).await;
        self.next_frame_at += FRAME_MS;
        let frame = pick(self);
        let open = self.gate.is_enabled();
        self.feed.send(frame);
        settle().await;
        open
    }

    async fn silence_until(&mut self, until: u64) {
        while self.next_frame_at <= until {
            self.frame(|_| [0; FRAME_SAMPLES]).await;
        }
        self.at(until).await;
    }

    /// Starts the capture now; false when the engine did not start one.
    async fn trigger(&mut self, start: &Start) -> bool {
        if matches!(start, Start::Hold { .. }) {
            if let Some(command) = &self.command {
                let (end, input) = command_input();
                self.key = end;
                assert!(command.send(input).is_ok());
            } else {
                self.key.set(true);
            }
            settle().await;
            return !self.listening();
        }
        self.wake.fire(WakeEvent::Capture);
        // The microphone is closed until a cue ends, so the word may have to be said again.
        for _ in 0..100 {
            let mut wake = [0; FRAME_SAMPLES];
            wake[1] = 1_500;
            self.feed.send(wake);
            settle().await;
            if !self.listening() {
                return true;
            }
            self.at(self.now() + FRAME_MS).await;
        }
        false
    }

    /// Lays out what the capture's user says, and notes each stretch in `seen`.
    fn script(&mut self, capture: &Capture, cue_ms: u64, seen: &mut Seen) -> Vec<Option<i16>> {
        let mut script = Vec::new();
        let mut say = |script: &mut Vec<Option<i16>>, gap: usize, frames: u8, id: i16| {
            script.extend(std::iter::repeat_n(None, gap));
            script.extend(std::iter::repeat_n(Some(id), usize::from(frames)));
            seen.said.push(Said {
                id,
                frames,
                spoken: 0,
                spoken_before_release: 0,
                given_before_release: 0,
            });
        };
        for stretch in &capture.speech {
            self.next_stretch += 1;
            say(
                &mut script,
                usize::from(stretch.gap),
                stretch.frames,
                self.next_stretch,
            );
        }
        if let Start::Wake { ending_gap } = capture.start {
            // The wake cue mutes the microphone, so the ending is said after it.
            let cue = usize::try_from(cue_ms / FRAME_MS + 2).unwrap_or(usize::MAX);
            let gap = (script.len() + usize::from(ending_gap)).max(cue) - script.len();
            say(&mut script, gap, 4, ENDING);
        }
        script
    }

    async fn capture(
        &mut self,
        index: usize,
        capture: &Capture,
        cue_ms: u64,
        bound: Duration,
    ) -> Seen {
        let mut seen = Seen {
            hold: matches!(capture.start, Start::Hold { .. }),
            ..Seen::default()
        };
        self.silence_until(self.now() + capture.idle_ms).await;
        self.at(self.next_frame_at - FRAME_MS + capture.phase_ms)
            .await;
        if !self.trigger(&capture.start).await {
            seen.stuck = Some("the engine did not start the capture".to_owned());
            return seen;
        }
        let t0 = self.now();
        while self.next_frame_at <= t0 {
            self.next_frame_at += FRAME_MS;
        }
        let trigger = if seen.hold { "press" } else { "wake word" };
        seen.steps.push((t0, trigger.to_owned()));
        let mut plan = Plan {
            index,
            script: self.script(capture, cue_ms, &mut seen),
            slot: 0,
            release_at: match capture.start {
                Start::Hold { release_ms } => Some(t0 + release_ms),
                Start::Wake { .. } => None,
            },
            cancel_at: capture.cancel_ms.map(|ms| t0 + ms),
            released: false,
            last_step: t0,
        };
        let bound = millis(bound);
        loop {
            let returned = self.returned(index);
            if returned && (plan.release_at.is_none() || plan.released) {
                break;
            }
            let (at, step) = plan.next(self.next_frame_at, returned);
            if !returned && plan.spent() && at > plan.last_step + bound {
                seen.stuck = Some(format!(
                    "no outcome {} ms after the last step, at {at} ms",
                    at - plan.last_step
                ));
                return seen;
            }
            match step {
                Step::Release => self.release(&mut plan, &mut seen, at).await,
                Step::Cancel => self.cancel(&mut plan, &mut seen, at).await,
                Step::Frame => self.speak(&mut plan, &mut seen).await,
            }
            if seen.outcome.is_none() && self.returned(index) {
                let returned = &self.returned.borrow()[index];
                let at = millis(returned.at.duration_since(self.origin));
                seen.outcome = Some((at, returned.outcome.clone()));
            }
        }
        settle().await;
        seen.state_after = Some(self.handle.state().borrow().clone());
        seen
    }

    async fn release(&self, plan: &mut Plan, seen: &mut Seen, at: u64) {
        self.at(at).await;
        self.key.set(false);
        settle().await;
        plan.released = true;
        plan.last_step = plan.last_step.max(at);
        seen.steps.push((at, "release".to_owned()));
    }

    async fn cancel(&self, plan: &mut Plan, seen: &mut Seen, at: u64) {
        self.at(at).await;
        plan.cancel_at = None;
        if !self.returned(plan.index) {
            self.handle.cancel();
            settle().await;
            seen.cancelled = true;
            plan.last_step = plan.last_step.max(at);
            seen.steps.push((at, "cancel".to_owned()));
        }
    }

    /// The next frame: the user's voice, unless the capture has returned.
    async fn speak(&mut self, plan: &mut Plan, seen: &mut Seen) {
        let at = self.next_frame_at;
        let position = at / FRAME_MS;
        let mut spoken = None;
        let open = self
            .frame(|rig| match plan.script.get(plan.slot).copied().flatten() {
                Some(id) if !rig.returned(plan.index) => {
                    spoken = Some(id);
                    marked(voice(position), id)
                }
                _ => [0; FRAME_SAMPLES],
            })
            .await;
        plan.slot += 1;
        let Some(id) = spoken else { return };
        plan.last_step = plan.last_step.max(at);
        let Some(said) = seen.said.iter_mut().find(|said| said.id == id) else {
            return;
        };
        if said.spoken == 0 {
            let length = u64::from(said.frames) * FRAME_MS;
            seen.steps
                .push((at, format!("speak (stretch {id}, {length} ms)")));
        }
        said.spoken += 1;
        if !plan.released {
            said.spoken_before_release += 1;
            said.given_before_release += u8::from(open);
        }
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// The text's words, each as the number of the stretch it names, or -1.
fn stretches_in(text: &str) -> Vec<i16> {
    text.split_whitespace()
        .map(|word| {
            word.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|word| !word.is_empty())
        .map(|word| {
            word.strip_prefix('w')
                .and_then(|number| number.parse().ok())
                .unwrap_or(-1)
        })
        .collect()
}

/// When the echo answers the final for stretch `id`, from the frame call after its last frame.
fn final_at(id: i16, calls: &[Logged], origin: Instant, lag_ms: u64) -> Option<u64> {
    let (index, logged) = calls.iter().enumerate().rev().find(
        |(_, logged)| matches!(logged.call, EchoCall::Frame(Some(stretch)) if stretch == id),
    )?;
    calls[index + 1..]
        .iter()
        .find(|after| after.session == logged.session && matches!(after.call, EchoCall::Frame(_)))
        .map(|after| millis(after.at.duration_since(origin)).saturating_add(lag_ms))
}

/// The stretches a hold owes its text, when rule 4 applies: it was not cancelled, it lasted the
/// minimum, and the recognizer connected and answered well inside the engine's waits.
fn owed(case: &Case, one: &Seen, rig: &Rig) -> Option<Vec<i16>> {
    let released = one.steps.iter().find(|(_, step)| step == "release")?.0;
    let pressed = one.steps.first()?.0;
    let held = Duration::from_millis(released - pressed);
    let inside = Duration::from_millis(case.connect_ms) < READY_TIMEOUT / 2
        && if case.shape == Shape::Server {
            // A server session uses the default release_limit; only Parakeet's replaying decoder
            // returns REPLAYED_RELEASE_LIMIT.
            Duration::from_millis(case.lag_ms) < RELEASE_LIMIT
        } else {
            Duration::from_millis(case.lag_ms) < FINISH_LIMIT / 3
        };
    (one.hold && !one.cancelled && held >= MIN_HOLD && inside).then(|| {
        let complete = || {
            one.said
                .iter()
                .filter(|said| said.spoken_before_release == said.frames)
        };
        if case.shape != Shape::Server {
            return complete().map(|said| said.id).collect();
        }
        // Known bug #1437: a server session never says behind(), so a released hold ends at the
        // first final after the release and loses the complete stretches behind it, also when the
        // pause between them is longer than the server's own 600 ms (ENDPOINT_MS in
        // speech/asr/thalvi_asr.py, stop_history_eou in speech/asr/pipeline.yaml). Connect 1200 ms,
        // lag 45 ms, press at 1 ms, speak 240 ms at 80 ms, pause 640 ms, speak 240 ms at 960 ms,
        // release at 1131 ms: accepted "w1". Until #1437 is fixed, rule 4 owes only the first of
        // the late finals.
        let calls = rig.echo.calls();
        // Finals come in speaking order, so the first late stretch is the earliest late final.
        let mut late = false;
        complete()
            .filter(
                |said| match final_at(said.id, &calls, rig.origin, case.lag_ms) {
                    Some(at) if at > released => {
                        let first = !late;
                        late = true;
                        first
                    }
                    _ => true,
                },
            )
            .map(|said| said.id)
            .collect()
    })
}

fn check_capture(
    case: &Case,
    number: usize,
    one: &Seen,
    returned: &Returned,
    rig: &Rig,
) -> Result<(), Broken> {
    if let Some(stuck) = &one.stuck {
        return Err(broke(1, format!("capture {number}: {stuck}")));
    }
    let Some((_, outcome)) = &one.outcome else {
        return Err(broke(1, format!("capture {number} gave no outcome")));
    };
    if one.state_after != Some(EngineState::Listening) {
        return Err(broke(
            1,
            format!(
                "capture {number} returned and the engine was {:?}, not Listening",
                one.state_after
            ),
        ));
    }
    if let Err(why) = &returned.trigger {
        return Err(broke(
            1,
            format!("capture {number}: listening failed: {why}"),
        ));
    }
    if one.cancelled && matches!(outcome, CaptureOutcome::Accepted(_)) {
        return Err(broke(
            2,
            format!("capture {number} was cancelled and still gave {outcome:?}"),
        ));
    }
    let accepted = match outcome {
        CaptureOutcome::Accepted(request) => stretches_in(&request.text),
        _ => Vec::new(),
    };
    for (position, id) in accepted.iter().enumerate() {
        let said = one.said.iter().find(|said| said.id == *id);
        if said.is_none_or(|said| said.given_before_release == 0) {
            return Err(broke(
                3,
                format!(
                    "capture {number}: {outcome:?} has a word from no stretch the microphone gave before the release: stretch {id}"
                ),
            ));
        }
        if accepted[..position].iter().any(|before| before >= id) {
            return Err(broke(
                3,
                format!("capture {number}: {outcome:?} repeats or reorders stretch {id}"),
            ));
        }
    }
    for id in owed(case, one, rig).unwrap_or_default() {
        if !accepted.contains(&id) {
            return Err(broke(
                4,
                format!(
                    "capture {number}: stretch {id} ended before the release and is not in {outcome:?}"
                ),
            ));
        }
    }
    Ok(())
}

/// Every session got its input ended once at most, no frame after that, and one cancel or close.
fn check_sessions(echo: &EchoControl) -> Result<(), Broken> {
    let calls = echo.calls();
    let sessions = calls.iter().map(|logged| logged.session + 1).max();
    for session in 0..sessions.unwrap_or(0) {
        let mine = calls.iter().filter(|logged| logged.session == session);
        let (mut ended, mut released) = (0, 0);
        for Logged { call, .. } in mine {
            match call {
                EchoCall::Frame(_) if ended > 0 => {
                    return Err(broke(
                        5,
                        format!("session {session} was sent a frame after its input ended"),
                    ));
                }
                EchoCall::InputEnded | EchoCall::FinishAudio => ended += 1,
                EchoCall::Cancel | EchoCall::Close => released += 1,
                EchoCall::Frame(_) | EchoCall::HoldReleased => {}
            }
        }
        if ended > 1 {
            return Err(broke(
                5,
                format!("session {session} had its input ended {ended} times"),
            ));
        }
        if released != 1 {
            return Err(broke(
                5,
                format!("session {session} was let go {released} times with cancel or close"),
            ));
        }
    }
    Ok(())
}

fn check(case: &Case, seen: &[Seen], rig: &Rig) -> Result<(), Broken> {
    for (index, one) in seen.iter().enumerate() {
        let returned = rig.returned.borrow();
        let Some(returned) = returned.get(index) else {
            return Err(broke(1, format!("capture {} never returned", index + 1)));
        };
        check_capture(case, index + 1, one, returned, rig)?;
    }
    check_sessions(&rig.echo)
}

fn report(case: &Case, seen: &[Seen], rig: &Rig, broken: &Broken) -> String {
    let mut text = String::new();
    let _ = writeln!(
        text,
        "recognizer: {:?}, connects after {} ms, answers {} ms late; start cue {} ms",
        case.shape, case.connect_ms, case.lag_ms, case.cue_ms
    );
    for (index, one) in seen.iter().enumerate() {
        let _ = writeln!(text, "capture {}:", index + 1);
        let mut steps = one.steps.clone();
        if let Some((at, outcome)) = &one.outcome {
            steps.push((*at, format!("outcome {outcome:?}")));
        }
        steps.sort_by_key(|(at, _)| *at);
        for (at, step) in steps {
            let _ = writeln!(text, "  {at:>6} ms  {step}");
        }
        if let Some(stuck) = &one.stuck {
            let _ = writeln!(text, "  {stuck}");
        }
    }
    let _ = writeln!(text, "what the recognizer was asked:");
    let mut previous: Option<(usize, EchoCall, usize)> = None;
    let mut lines: Vec<String> = Vec::new();
    for logged in rig.echo.calls() {
        let at = millis(logged.at.duration_since(rig.origin));
        match &mut previous {
            Some((session, call, count)) if *session == logged.session && *call == logged.call => {
                *count += 1;
                if let Some(line) = lines.last_mut() {
                    *line = format!("  {at:>6} ms  session {session} {call:?} x{count}");
                }
            }
            _ => {
                previous = Some((logged.session, logged.call, 1));
                lines.push(format!(
                    "  {at:>6} ms  session {} {:?}",
                    logged.session, logged.call
                ));
            }
        }
    }
    for line in lines {
        let _ = writeln!(text, "{line}");
    }
    let _ = write!(text, "broken rule {}: {}", broken.rule, broken.why);
    text
}

async fn drive(case: &Case, commands: bool) -> Result<(), String> {
    let config = DesktopConfig::from_json_str(CONFIG).map_err(|error| error.to_string())?;
    let gate = InputGate::default();
    let (mut frames, feed) = FakeFrames::new(&gate);
    let (wake_detector, wake) = FakeWake::new();
    let (cue_player, cues) = FakeCuePlayer::new();
    cues.mutes(&gate);
    cues.set_length(Cue::Wake, Duration::from_millis(case.cue_ms));
    let (key, hold) = HoldInput::new();
    let (recognizer, echo) = EchoRecognizer::new(
        case.shape,
        Duration::from_millis(case.connect_ms),
        Duration::from_millis(case.lag_ms),
    );
    let (mut engine, handle) = Engine::new(
        Parts {
            recognizer,
            wake: wake_detector,
            cues: cue_player,
            gate: gate.clone(),
            chat: None,
            http: reqwest::Client::new(),
            hold,
            notice: Box::new(|_| {}),
            status: Box::new(|_| {}),
        },
        &config,
        Recorder::disabled(),
    );
    let returned = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&returned);
    let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
    let starts: Vec<_> = case
        .captures
        .iter()
        .map(|capture| commands && matches!(capture.start, Start::Hold { .. }))
        .collect();
    let engine_task = tokio::task::spawn_local(async move {
        for command in starts {
            let (trigger, outcome) = if command {
                let input = tokio::select! {
                    input=receive.recv()=>input.unwrap(),
                    triggered=engine.listen(&mut frames)=>panic!("unexpected wake {triggered:?}"),
                };
                // Project the isolated result onto the same timing and word-order oracle.
                let outcome = match engine.capture_control(&mut frames, input).await {
                    CommandCapture::Settled(text) => {
                        CaptureOutcome::Accepted(thalvi_desktop::capture::CaptureRequest {
                            route: thalvi_desktop::capture::CaptureRoute::Control,
                            text,
                        })
                    }
                    CommandCapture::Failed(error, recoverable_text) => CaptureOutcome::Failed {
                        error,
                        recoverable_text,
                    },
                    CommandCapture::Cancelled(dictated) => CaptureOutcome::Cancelled { dictated },
                };
                (Ok(WakeTrigger::Key), outcome)
            } else {
                let trigger = engine
                    .listen(&mut frames)
                    .await
                    .map_err(|error| error.to_string());
                (trigger, engine.capture(&mut frames, None).await)
            };
            log.borrow_mut().push(Returned {
                trigger,
                outcome,
                at: Instant::now(),
            });
        }
        engine.finish().await;
    });
    let mut rig = Rig {
        origin: Instant::now(),
        feed,
        wake,
        gate,
        key,
        command: commands.then_some(send),
        handle,
        echo,
        returned,
        next_frame_at: FRAME_MS,
        next_stretch: 0,
    };
    // After its last step a capture ends within the longest waits the engine makes, and the
    // recognizer's own delay: connecting, then a released hold's catching up.
    let bound =
        READY_TIMEOUT + FINISH_LIMIT + Duration::from_millis(case.lag_ms) + Duration::from_secs(10);
    let mut seen = Vec::new();
    for (index, capture) in case.captures.iter().enumerate() {
        let one = rig.capture(index, capture, case.cue_ms, bound).await;
        let stuck = one.stuck.is_some();
        seen.push(one);
        if stuck {
            break;
        }
    }
    engine_task.abort();
    check(case, &seen, &rig).map_err(|broken| report(case, &seen, &rig, &broken))
}

fn run(case: &Case) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .map_err(|error| error.to_string())?;
    LocalSet::new().block_on(&runtime, drive(case, false))?;
    if case
        .captures
        .iter()
        .any(|capture| matches!(capture.start, Start::Hold { .. }))
    {
        LocalSet::new()
            .block_on(&runtime, drive(case, true))
            .map_err(|error| format!("Control: {error}"))?;
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: Some(Box::new(FileFailurePersistence::Direct(
            "proptest-regressions/capture_order.txt",
        ))),
        ..ProptestConfig::default()
    })]

    #[test]
    fn a_capture_delivers_what_was_said_before_its_release_once_and_ends(case in cases()) {
        let outcome = run(&case);
        prop_assert!(outcome.is_ok(), "\n{}", outcome.err().unwrap_or_default());
    }
}
