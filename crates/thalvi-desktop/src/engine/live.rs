//! One capture's private state: the live session, its hold release and why the loop stops.

use std::collections::VecDeque;
use std::time::Duration;

use futures_util::future::LocalBoxFuture;
use futures_util::stream::FuturesUnordered;
use serde_json::json;
use tokio::sync::watch;
use tokio::time::Instant;

use super::submit_preview::{ConfirmedSubmit, Presentation, SubmitPreview};
use super::{
    CaptureError, EndingListener, EngineState, FINISH_LIMIT, MIC_TIMEOUT, MIC_WATCHDOG,
    PREVIEW_WAIT, WORD_SETTLES, cue_name, millis,
};
use crate::audio::AudioError;
use crate::capture::{CaptureRequest, CaptureRoute, CaptureSession, EndingPauses};
use crate::cues::{Cue, CueError, CueTiming};
use crate::frame::{FRAME_TIME, Frame, Order, Queued};
use crate::hold::{Cutoff, KeyMode};
use crate::metrics::{Dictation, Event, Metrics};
use crate::recognizer::{Observation, RecognizerError, RecognizerEvent, RecognizerSession};

/// A key press that opened a capture, and how a key ends it.
pub(super) struct Started {
    pub(super) press: u64,
    pub(super) since: Option<Order>,
    pub(super) route: CaptureRoute,
    pub(super) mode: KeyMode,
    pub(super) at: Instant,
    /// Where the capture's audio ends: the Hold key's release, or the Stop or Toggle press that
    /// ended it.
    pub(super) end: Cutoff,
    /// The frames heard since the key went down, when it waited to be told from a chord: the
    /// capture's first words, said before it could start.
    pub(super) heard: Vec<Queued>,
}

impl Started {
    pub(super) fn action_name(&self) -> &'static str {
        match self.route {
            CaptureRoute::Paste => "dictate",
            route => route.name(),
        }
    }

    /// Whether the capture lasts while its key is down.
    pub(super) fn holds(&self) -> bool {
        self.mode == KeyMode::Hold || self.route == CaptureRoute::Control
    }
}

/// A wake word heard: when, and the folder of its recordings.
pub(super) struct Woke {
    pub(super) at: Instant,
    pub(super) dictation: Dictation,
}

/// How a cue ended.
pub(super) struct CueEnd {
    pub(super) cue: Cue,
    pub(super) played: bool,
    pub(super) took: Duration,
    /// From the event that called for the cue until it started playing.
    pub(super) waited: Duration,
    pub(super) result: Result<Option<CueTiming>, CueError>,
}

impl CueEnd {
    /// How the metrics name a cue that was left to end.
    pub(super) fn outcome(&self) -> &'static str {
        if self.result.is_ok() { "ok" } else { "error" }
    }
}

pub(super) fn cue_metric(metrics: &Metrics, event: Event, end: &CueEnd, outcome: &str) {
    if !end.played {
        return;
    }
    let mut fields = json!({"cue": cue_name(end.cue)});
    // `duration_ms` is play to drained; these tell our code, the device and the user's wait apart.
    if let Ok(Some(timing)) = &end.result {
        if timing.rebuilt {
            fields["rebuilt"] = json!(true);
        }
        fields["start_ms"] = json!(millis(timing.start));
        fields["output_ms"] = json!(timing.output.map(millis));
        fields["audible_ms"] = json!(timing.audible().map(millis));
        fields["perceived_ms"] =
            json!(timing.audible().map(|audible| millis(end.waited + audible)));
    }
    metrics.metric(event, outcome, Some(end.took), fields);
}

/// One capture in progress, after the recognizer is ready.
pub(super) struct Live<S> {
    pub(super) session: S,
    pub(super) dictation: Dictation,
    pub(super) text: CaptureSession,
    pub(super) partial: Option<String>,
    /// Frames the recognizer received, kept only when something will use them.
    pub(super) sent: Vec<Frame>,
    pub(super) keep_sent: bool,
    /// Frames withheld while a final-armed ending is pending, until the user is heard continuing.
    pub(super) held: VecDeque<Frame>,
    pub(super) speech_run: u8,
    pub(super) relayed: bool,
    /// Whether the latest frame was speech.
    pub(super) speech: bool,
    /// How much audio the recognizer was sent.
    pub(super) sent_audio: Duration,
    /// How much of it was sent by the end of the last speech, until a final covers that speech.
    pub(super) sent_speech: Option<Duration>,
    /// How much of the sent audio the recognizer has decoded with all its text read; `None` for one
    /// that does not say.
    pub(super) decoded: Option<Duration>,
    /// Voice frames the non-strict detector heard, and the last one's time, for the whole-clip gate.
    pub(super) voiced: u8,
    pub(super) voice_at: Option<Instant>,
    /// Frames held until the whole-clip gate passes, including the silence before the first voice.
    pub(super) unsent: Vec<Frame>,
    pub(super) last_audio: Instant,
    pub(super) started: Instant,
    /// When the recognizer last returned words.
    pub(super) last_words: Instant,
    pub(super) heard: Heard,
    pub(super) cues: FuturesUnordered<LocalBoxFuture<'static, CueEnd>>,
    pub(super) release: Release,
    /// The release or the Stop or Toggle press that ends this key capture; frames queued after it
    /// are not its speech.
    pub(super) cutoff: Option<Cutoff>,
    pub(super) since: Option<Order>,
    /// What the hold that opened this capture delivers; none for a wake-word capture.
    pub(super) hold_route: Option<CaptureRoute>,
    /// Shown with the capture until the next words are heard.
    pub(super) notice: Option<String>,
    /// For a live Submit, the overlay's confirmation that the full review text is visible.
    pub(super) submit_preview: Option<LivePreview>,
}

pub(super) struct Ready<S> {
    pub(super) live: Live<S>,
    pub(super) backlog: Vec<Queued>,
    pub(super) released: Option<Instant>,
    pub(super) interrupted: Option<Interruption>,
}

pub(super) struct Interruption {
    error: AudioError,
    pub(super) at: Instant,
}

impl Interruption {
    pub(super) fn new(error: AudioError) -> Self {
        Self {
            error,
            at: Instant::now(),
        }
    }

    pub(super) fn failed(self) -> Done {
        Done::Failed(self.error.into())
    }
}

/// What a live Submit waits for from the overlay before the quiet pause can commit.
pub(super) struct LivePreview {
    pub(super) preview: SubmitPreview,
    pub(super) watch: watch::Receiver<Presentation>,
    deadline: Instant,
}

impl LivePreview {
    pub(super) fn new(text: &str, now: Instant) -> Self {
        let preview = SubmitPreview::new(text);
        let watch = preview.watch();
        Self {
            preview,
            watch,
            deadline: now + PREVIEW_WAIT,
        }
    }

    fn waiting(&self) -> bool {
        *self.watch.borrow() == Presentation::Waiting
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.waiting().then_some(self.deadline)
    }
}

/// When speech was heard, to time the recognizer's answers to it.
#[derive(Default)]
pub(super) struct Heard {
    /// The first speech heard, until the recognizer's first words come.
    pub(super) first: Option<Instant>,
    /// Whether the recognizer has returned words in this capture.
    pub(super) words_came: bool,
    /// The latest speech heard since the recognizer's last final result.
    pub(super) last: Option<Instant>,
    /// Whether the microphone heard any speech in this capture.
    pub(super) spoke: bool,
}

/// What the dictation key's release does to a capture.
#[derive(Clone, Copy)]
pub(super) enum Release {
    /// The key is down and its release ends the capture; or no key opened this capture.
    Down,
    /// The key came up at this instant; the last words may still arrive.
    Tail(Instant),
    /// The key came up while the recognizer was still hearing the audio from before it: the final
    /// is waited for, bounded by [`FINISH_LIMIT`].
    Behind(Instant),
    /// A wake capture's upload answered. Text may still be waiting for its ending pause, but no
    /// more words or upload timeout apply.
    Answered,
    /// Nothing more comes of the key: the capture is not a hold.
    Over,
}

pub(super) struct QuietEnding {
    pub(super) request: Option<CaptureRequest>,
    pub(super) without_ending: bool,
    pub(super) pause: Option<Duration>,
}

impl<S: RecognizerSession> Live<S> {
    /// Whether a dictation key opened this capture, so its release ends it.
    pub(super) fn is_hold(&self) -> bool {
        self.hold_route.is_some()
    }

    /// Whether a frame queued at `order` came after the key went up and is not the hold's to
    /// send.
    pub(super) fn after_release(&self, order: Order) -> bool {
        self.since.is_some_and(|start| order < start)
            || self.is_hold()
                && self
                    .cutoff
                    .as_ref()
                    .is_some_and(|cutoff| cutoff.precedes(order))
    }

    /// When a released hold stops waiting for words.
    pub(super) fn tail(&self) -> Option<Instant> {
        match self.release {
            Release::Tail(at) => Some(
                at + if self.session.buffers_audio() {
                    self.session.final_wait()
                } else {
                    self.session.release_limit()
                },
            ),
            Release::Behind(at) => Some(at + FINISH_LIMIT),
            Release::Answered | Release::Down | Release::Over => None,
        }
    }

    /// When the hold's key came up, while its last words may still be coming.
    pub(super) fn released(&self) -> Option<Instant> {
        match self.release {
            Release::Tail(at) | Release::Behind(at) => Some(at),
            _ => None,
        }
    }

    pub(super) fn extend_release_for_backlog(&mut self) -> bool {
        if let Release::Tail(at) = self.release
            && !self.session.buffers_audio()
            && self.heard.spoke
            && self.session.behind()
        {
            self.release = Release::Behind(at);
            return true;
        }
        false
    }

    pub(super) fn mic_watchdog(&self) -> Option<Instant> {
        let limit = if self.text.pending().is_some() {
            MIC_WATCHDOG
        } else {
            MIC_TIMEOUT
        };
        // After release a silent microphone no longer means lost words.
        let waiting_on_recognizer = self.released().is_some()
            && (self.session.buffers_audio() || matches!(self.release, Release::Behind(_)));
        (!waiting_on_recognizer && self.cues.is_empty()).then(|| self.last_audio + limit)
    }

    /// What the overlay shows while a released hold waits for the recognizer to finish the words
    /// said before the release.
    pub(super) fn waiting(&self) -> Option<EngineState> {
        if self.text.pending().is_some() {
            return None;
        }
        let route = self.hold_route.unwrap_or(CaptureRoute::Paste);
        Some(match self.release {
            Release::Behind(_) => EngineState::Finishing { route },
            Release::Tail(_) if self.session.buffers_audio() => {
                EngineState::TranscribingLive { route }
            }
            _ => return None,
        })
    }

    /// Takes what the recognizer reports: its text, if any, and how far it has decoded.
    pub(super) fn observe(&mut self, observation: Observation) -> Option<RecognizerEvent> {
        if let Observation::Decoded { position, event } = &observation {
            // More text of the same step may follow an event, so only a step without text settles
            // its position.
            let decoded = self.decoded.get_or_insert_default();
            match event {
                None => *decoded = *position,
                Some(RecognizerEvent::Final(_)) => {
                    self.sent_speech = self.sent_speech.filter(|spoken| *spoken > *decoded);
                }
                Some(_) => {}
            }
        }
        observation.event()
    }

    /// Whether speech heard so far may still bring words that withdraw the pending submit or task.
    /// A recognizer that keeps up has decoded it by the end of any pause.
    pub(super) fn owes_words(&self, pauses: EndingPauses) -> bool {
        let (Some(decoded), Some(spoken), Some(pending)) =
            (self.decoded, self.sent_speech, self.text.pending())
        else {
            return false;
        };
        matches!(pending.route, CaptureRoute::Submit | CaptureRoute::Task)
            && decoded + FRAME_TIME <= spoken + WORD_SETTLES.min(pauses.get(pending.route))
    }

    /// When the pending ending is delivered if the quiet continues; `None` while its preview is not
    /// shown or the recognizer owes words.
    pub(super) fn quiet_at(&self, pauses: EndingPauses) -> Option<Instant> {
        let previewing = self
            .submit_preview
            .as_ref()
            .is_some_and(LivePreview::waiting);
        self.text
            .ready_at()
            .filter(|_| !previewing && !self.owes_words(pauses))
    }

    pub(super) fn take_quiet_ending(&mut self) -> QuietEnding {
        let now = Instant::now();
        let pause = self
            .text
            .quiet_since()
            .map(|since| now.duration_since(since));
        let without_ending = self.text.pending().is_some_and(|p| p.without_ending);
        let request = self.text.poll_ready(now);
        QuietEnding {
            request,
            without_ending,
            pause,
        }
    }
}

/// Why sending audio stopped the capture.
pub(super) enum Stop {
    Cancelled,
    Failed(CaptureError),
}

impl From<Stop> for Done {
    fn from(stop: Stop) -> Self {
        match stop {
            Stop::Cancelled => Self::Stopped,
            Stop::Failed(error) => Self::Failed(error),
        }
    }
}

/// Why the capture loop stopped.
pub(super) enum Done {
    /// [`EngineHandle::cancel`].
    Stopped,
    /// The user said "never mind".
    NeverMind(Option<String>),
    Accepted(CaptureRequest),
    Submitted(ConfirmedSubmit),
    /// A submit must be cleaned before its confirmation is shown.
    Prepare(CaptureRequest),
    Failed(CaptureError),
}

#[expect(
    clippy::large_enum_variant,
    reason = "one short-lived value per pass of the capture loop"
)]
pub(super) enum Step {
    Cancel,
    Event(Result<RecognizerEvent, RecognizerError>),
    /// The recognizer decoded further without new text.
    Decoded,
    Frame(Result<Queued, AudioError>),
    Cue(CueEnd),
    Quiet,
    Silent,
    Idle,
    TooLong,
    Tail,
    /// The dictation key changed; false when it can no longer change.
    Key(bool),
    /// The overlay reported on a live Submit preview.
    Preview(Presentation),
    /// A live Submit preview was not reported shown in time.
    PreviewTimeout,
}

/// The capture heard no new words for `idle`: words were heard but never their ending, or none at
/// all. A hold needs no spoken ending, so it only reports the silence.
pub(super) fn idle_error(
    idle: Duration,
    text: &CaptureSession,
    listener: EndingListener,
    hold: bool,
) -> CaptureError {
    if recoverable(text).is_none() {
        CaptureError::NoWords(idle)
    } else if hold {
        CaptureError::HeldSilence(idle)
    } else {
        CaptureError::NoEnding { idle, listener }
    }
}

/// The most bytes of a text still coming in that are shown. The overlay shows the end of one line,
/// and each change hands out a whole copy.
const SHOWN_MAX: usize = 16 * 1024;

/// The newest part of a text still coming in, for showing.
pub(super) fn newest(text: &str) -> &str {
    &text[text.ceil_char_boundary(text.len().saturating_sub(SHOWN_MAX))..]
}

/// What the user dictated, for recovery: the armed ending's text, else everything so far.
pub(super) fn recoverable(text: &CaptureSession) -> Option<String> {
    let kept = text
        .pending()
        .map_or_else(|| text.text(), |pending| pending.text.clone());
    (!kept.is_empty()).then_some(kept)
}
