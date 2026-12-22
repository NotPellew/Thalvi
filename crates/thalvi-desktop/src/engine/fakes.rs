//! Test doubles for the engine's seams: scripted microphone frames, wake events and cues.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::Instant;

use super::{CuePlayer, FrameSource, WakeDetector};
use crate::audio::{AudioError, InputGate};
use crate::cues::{Cue, CueError, CueTiming, Mic};
use crate::frame::{Frame, Queued};
use crate::wake::{self, WakeError, WakeEvent, WakeFrame};

/// Microphone frames a test feeds in, dropped while the gate is off or from before it changed,
/// as the capture callback does.
pub struct FakeFrames {
    gate: InputGate,
    frames: mpsc::UnboundedReceiver<(u64, Result<Queued, AudioError>)>,
    failure: Arc<Mutex<Option<AudioError>>>,
    /// Set when a feed is told to keep only this many unread frames, as the microphone queue does.
    cap: Option<Arc<Cap>>,
}

/// How many frames are waiting, and whether one more was refused.
struct Cap {
    limit: usize,
    waiting: AtomicUsize,
    overrun: AtomicBool,
}

/// Test-side handle of [`FakeFrames`].
pub struct FrameFeed {
    gate: InputGate,
    frames: mpsc::UnboundedSender<(u64, Result<Queued, AudioError>)>,
    failure: Arc<Mutex<Option<AudioError>>>,
    cap: Option<Arc<Cap>>,
}

impl FakeFrames {
    #[must_use]
    pub fn new(gate: &InputGate) -> (Self, FrameFeed) {
        Self::with_cap(gate, None)
    }

    /// Like [`new`](Self::new), but the `limit`th unread frame is kept and the next one sticks
    /// [`AudioError::Dropped`], the way the microphone queue does when nothing is reading.
    #[must_use]
    pub fn capped(gate: &InputGate, limit: usize) -> (Self, FrameFeed) {
        Self::with_cap(
            gate,
            Some(Arc::new(Cap {
                limit,
                waiting: AtomicUsize::new(0),
                overrun: AtomicBool::new(false),
            })),
        )
    }

    fn with_cap(gate: &InputGate, cap: Option<Arc<Cap>>) -> (Self, FrameFeed) {
        let (tx, rx) = mpsc::unbounded_channel();
        let failure = Arc::new(Mutex::new(None));
        (
            Self {
                gate: gate.clone(),
                frames: rx,
                failure: Arc::clone(&failure),
                cap: cap.clone(),
            },
            FrameFeed {
                gate: gate.clone(),
                frames: tx,
                failure,
                cap,
            },
        )
    }
}

impl FrameFeed {
    /// Delivers a frame captured now; lost when the gate is off.
    pub fn send(&self, frame: Frame) {
        let (enabled, epoch) = self.gate.state();
        if !enabled
            || self
                .failure
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_some()
        {
            return;
        }
        if let Some(cap) = &self.cap {
            if cap.overrun.load(Ordering::Acquire) {
                return;
            }
            // A full queue refuses this frame and every later read, as the capture callback does.
            if cap.waiting.load(Ordering::Acquire) >= cap.limit {
                cap.overrun.store(true, Ordering::Release);
                return;
            }
            cap.waiting.fetch_add(1, Ordering::AcqRel);
        }
        let _ = self.frames.send((epoch, Ok(Queued::now(frame))));
    }

    /// Fails the microphone.
    pub fn fail(&self, error: AudioError) {
        let (_, epoch) = self.gate.state();
        self.failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_with(|| error.clone());
        let _ = self.frames.send((epoch, Err(error)));
    }
}

impl FrameSource for FakeFrames {
    async fn next(&mut self) -> Result<Queued, AudioError> {
        loop {
            let failure = self.failure();
            let next = match failure {
                Some(AudioError::Closed) => return Err(AudioError::Closed),
                Some(error) => self.frames.try_recv().map_err(|_| error)?,
                None => self.frames.recv().await.ok_or(AudioError::Closed)?,
            };
            let (epoch, frame) = next;
            if let Some(cap) = &self.cap
                && frame.is_ok()
            {
                cap.waiting.fetch_sub(1, Ordering::AcqRel);
            }
            if frame.is_err() || epoch == self.gate.state().1 {
                return frame;
            }
        }
    }

    fn failure(&mut self) -> Option<AudioError> {
        self.failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .or_else(|| {
                self.cap
                    .as_ref()
                    .is_some_and(|cap| cap.overrun.load(Ordering::Acquire))
                    .then_some(AudioError::Dropped)
            })
    }
}

/// A wake detector that reports the event a test sets for the next frame.
pub struct FakeWake {
    next: Rc<Cell<Option<Result<WakeEvent, ()>>>>,
    score: Rc<Cell<f32>>,
    inference: Rc<Cell<Duration>>,
    resets: Rc<Cell<u32>>,
    scored: Rc<Cell<u32>>,
}

/// Test-side handle of [`FakeWake`].
pub struct WakeControl {
    next: Rc<Cell<Option<Result<WakeEvent, ()>>>>,
    score: Rc<Cell<f32>>,
    inference: Rc<Cell<Duration>>,
    resets: Rc<Cell<u32>>,
    scored: Rc<Cell<u32>>,
}

impl FakeWake {
    #[must_use]
    pub fn new() -> (Self, WakeControl) {
        let next = Rc::new(Cell::new(None));
        let score = Rc::new(Cell::new(0.0));
        let inference = Rc::new(Cell::new(Duration::ZERO));
        let resets = Rc::new(Cell::new(0));
        let scored = Rc::new(Cell::new(0));
        (
            Self {
                next: Rc::clone(&next),
                score: Rc::clone(&score),
                inference: Rc::clone(&inference),
                resets: Rc::clone(&resets),
                scored: Rc::clone(&scored),
            },
            WakeControl {
                next,
                score,
                inference,
                resets,
                scored,
            },
        )
    }
}

impl WakeControl {
    /// The next frame scored reports `event`.
    pub fn fire(&self, event: WakeEvent) {
        self.next.set(Some(Ok(event)));
    }

    /// The frames scored from now on get this dictation score.
    pub fn score(&self, score: f32) {
        self.score.set(score);
    }

    /// Scores a frame and lets the dictation threshold decide whether it wakes.
    pub fn score_and_detect(&self, score: f32, threshold: f32) {
        self.score.set(score);
        self.next
            .set(wake::dictation_event(score, threshold).map(Ok));
    }

    /// The frames scored from now on report taking `took`.
    pub fn inference(&self, took: Duration) {
        self.inference.set(took);
    }

    /// The next frame scored fails.
    pub fn fail(&self) {
        self.next.set(Some(Err(())));
    }

    /// How many frames the wake detector has scored so far.
    #[must_use]
    pub fn scored(&self) -> u32 {
        self.scored.get()
    }

    /// How many times the engine forgot the audio so far.
    #[must_use]
    pub fn resets(&self) -> u32 {
        self.resets.get()
    }
}

impl WakeDetector for FakeWake {
    fn process(&mut self, _frame: &Frame) -> Result<WakeFrame, WakeError> {
        self.scored.set(self.scored.get() + 1);
        let event = match self.next.take() {
            Some(Err(())) => return Err(WakeError::Inference("scripted failure".to_owned())),
            Some(Ok(event)) => Some(event),
            None => None,
        };
        let capture = self.score.get();
        Ok(WakeFrame {
            capture,
            inference: self.inference.get(),
            event,
        })
    }

    fn reset(&mut self) {
        self.resets.set(self.resets.get() + 1);
    }
}

/// What a [`FakeCuePlayer`] did to a cue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CueLog {
    Started(Cue),
    Finished(Cue),
    /// Dropped before it finished, as when the capture is cancelled.
    Cut(Cue),
    /// The output was replaced between cues.
    Renewed,
}

type Log = Rc<RefCell<Vec<(Duration, CueLog)>>>;

struct CueScript {
    lengths: Vec<(Cue, Option<Duration>)>,
    failing: Vec<Cue>,
    timing: CueTiming,
    /// The microphone gate a muted cue turns off while it plays, once a test hands it over.
    gate: Option<InputGate>,
}

/// A cue player whose cues take the lengths a test sets on the runtime's clock.
pub struct FakeCuePlayer {
    origin: Instant,
    log: Log,
    script: Rc<RefCell<CueScript>>,
}

/// Test-side handle of [`FakeCuePlayer`].
pub struct CueControl {
    origin: Instant,
    log: Log,
    script: Rc<RefCell<CueScript>>,
}

impl FakeCuePlayer {
    /// Cues take 230 ms for the wake cue and 100 ms for the others, and report starting after
    /// 25 ms with a 15 ms device delay.
    #[must_use]
    pub fn new() -> (Self, CueControl) {
        let origin = Instant::now();
        let log = Log::default();
        let script = Rc::new(RefCell::new(CueScript {
            lengths: vec![(Cue::Wake, Some(Duration::from_millis(230)))],
            failing: Vec::new(),
            gate: None,
            timing: CueTiming {
                start: Duration::from_millis(25),
                output: Some(Duration::from_millis(15)),
                rebuilt: false,
            },
        }));
        (
            Self {
                origin,
                log: Rc::clone(&log),
                script: Rc::clone(&script),
            },
            CueControl {
                origin,
                log,
                script,
            },
        )
    }
}

impl CueControl {
    /// Turns `gate` off while a [`Mic::Muted`] cue plays and back on after, as the real player does.
    pub fn mutes(&self, gate: &InputGate) {
        self.script.borrow_mut().gate = Some(gate.clone());
    }

    /// How long `cue` takes to play.
    pub fn set_length(&self, cue: Cue, length: Duration) {
        self.script.borrow_mut().lengths.push((cue, Some(length)));
    }

    /// Keeps a cue playing until it is cancelled.
    pub fn never_finishes(&self, cue: Cue) {
        self.script.borrow_mut().lengths.push((cue, None));
    }

    /// What every cue reports as the timing of its first sample.
    pub fn set_timing(&self, timing: CueTiming) {
        self.script.borrow_mut().timing = timing;
    }

    /// `cue` fails to play, after its length.
    pub fn fail(&self, cue: Cue) {
        self.script.borrow_mut().failing.push(cue);
    }

    /// Every cue event so far, with the time since the player was made.
    #[must_use]
    pub fn log(&self) -> Vec<(Duration, CueLog)> {
        self.log.borrow().clone()
    }

    /// The time since the player was made.
    #[must_use]
    pub fn elapsed(&self) -> Duration {
        self.origin.elapsed()
    }
}

/// Keeps a gate off while it lives and turns it back on after, if it was on.
struct MutedGate {
    gate: InputGate,
    was_enabled: bool,
}

impl MutedGate {
    fn new(gate: InputGate) -> Self {
        let was_enabled = gate.is_enabled();
        gate.set_enabled(false);
        Self { gate, was_enabled }
    }
}

impl Drop for MutedGate {
    fn drop(&mut self) {
        if self.was_enabled {
            self.gate.set_enabled(true);
        }
    }
}

/// Logs a cue as cut unless disarmed.
struct CutOnDrop<'a> {
    player: &'a FakeCuePlayer,
    cue: Cue,
    done: bool,
}

impl Drop for CutOnDrop<'_> {
    fn drop(&mut self) {
        if !self.done {
            self.player.record(CueLog::Cut(self.cue));
        }
    }
}

impl FakeCuePlayer {
    fn record(&self, entry: CueLog) {
        self.log.borrow_mut().push((self.origin.elapsed(), entry));
    }
}

impl CuePlayer for FakeCuePlayer {
    fn timing_since(&self, _: std::time::Instant) -> Option<CueTiming> {
        matches!(self.log.borrow().last(), Some((_, CueLog::Started(_))))
            .then(|| self.script.borrow().timing)
    }

    fn renew(&self) {
        self.record(CueLog::Renewed);
    }

    async fn play(&self, cue: Cue, mic: Mic) -> Result<Option<CueTiming>, CueError> {
        let (length, fails, timing, gate) = {
            let script = self.script.borrow();
            let length = script
                .lengths
                .iter()
                .rev()
                .find(|(known, _)| *known == cue)
                .map_or(Some(Duration::from_millis(100)), |(_, length)| *length);
            let gate = script.gate.clone().filter(|_| mic == Mic::Muted);
            (length, script.failing.contains(&cue), script.timing, gate)
        };
        let _muted = gate.map(MutedGate::new);
        self.record(CueLog::Started(cue));
        let mut cut = CutOnDrop {
            player: self,
            cue,
            done: false,
        };
        match length {
            Some(length) => tokio::time::sleep(length).await,
            None => std::future::pending().await,
        }
        cut.done = true;
        self.record(CueLog::Finished(cue));
        if fails {
            return Err(CueError::NoOutputDevice);
        }
        Ok(Some(timing))
    }
}
