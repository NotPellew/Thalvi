//! Transcript accumulation, ending phrases, scratch and cancel, and the pending silence window.

use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::time::Duration;

use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::config::Script;
use crate::tasks::{self, Task};

/// The most characters one capture holds.
pub const MAX_CAPTURE_CHARS: usize = 20_000;

/// The most characters between the delimiters of an artifact such as `[noise]`.
const ARTIFACT_BODY_MAX: usize = 32;

/// The most artifacts that may follow an ending phrase.
const ENDING_ARTIFACTS_MAX: usize = 2;

const DEFAULT_ENDINGS: [(&str, Ending); 7] = [
    ("paste that", Ending::Paste),
    ("finish dictation", Ending::Paste),
    ("write that out", Ending::Write),
    ("submit", Ending::Submit),
    ("do that", Ending::Task),
    ("scratch that", Ending::Scratch),
    ("never mind", Ending::Cancel),
];

/// What a spoken ending phrase does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Ending {
    Paste,
    /// Paste the words as proper text, written out by the writing model.
    Write,
    Submit,
    Task,
    Scratch,
    Cancel,
}

impl Ending {
    const ALL: [Self; 6] = [
        Self::Paste,
        Self::Write,
        Self::Submit,
        Self::Task,
        Self::Scratch,
        Self::Cancel,
    ];
}

/// The endings that deliver the capture; scratch and cancel never do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureRoute {
    Paste,
    /// Paste the words as proper text; the engine writes them out and delivers a paste.
    Write,
    Submit,
    Task,
    Control,
}

impl CaptureRoute {
    /// The route's name in recordings.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Paste => "paste",
            Self::Write => "write",
            Self::Submit => "submit",
            Self::Task => "task",
            Self::Control => "control",
        }
    }
}

/// Why a set of ending phrases was rejected. Messages are shown to the user as written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EndingsError {
    #[error("An ending phrase must not be empty.")]
    Empty,
    #[error("Ending phrases must be distinct.")]
    Duplicate,
    #[error("Configure paste, write, submit, task, scratch, and cancel endings.")]
    Incomplete,
}

/// The phrases that end or edit a capture, validated once: lowercase single-spaced, distinct,
/// and covering every [`Ending`].
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "BTreeMap<String, Ending>")]
pub struct Endings(Vec<(String, Ending)>);

impl TryFrom<BTreeMap<String, Ending>> for Endings {
    type Error = EndingsError;

    fn try_from(phrases: BTreeMap<String, Ending>) -> Result<Self, EndingsError> {
        let mut entries: Vec<(String, Ending)> = Vec::new();
        for (phrase, ending) in phrases {
            let phrase = phrase
                .to_lowercase()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if phrase.is_empty() {
                return Err(EndingsError::Empty);
            }
            if entries.iter().any(|(known, _)| *known == phrase) {
                return Err(EndingsError::Duplicate);
            }
            entries.push((phrase, ending));
        }
        // A set saved before the write ending existed gets its default phrase, if that is free.
        let write_phrase = DEFAULT_ENDINGS
            .iter()
            .find_map(|(phrase, ending)| (*ending == Ending::Write).then_some(*phrase));
        if let Some(write_phrase) = write_phrase
            && entries
                .iter()
                .all(|(phrase, ending)| *ending != Ending::Write && phrase != write_phrase)
        {
            entries.push((write_phrase.to_owned(), Ending::Write));
        }
        if Ending::ALL
            .iter()
            .any(|ending| entries.iter().all(|(_, known)| known != ending))
        {
            return Err(EndingsError::Incomplete);
        }
        Ok(Self::longest_first(entries))
    }
}

impl Serialize for Endings {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (phrase, ending) in &self.0 {
            map.serialize_entry(phrase, ending)?;
        }
        map.end()
    }
}

impl Default for Endings {
    fn default() -> Self {
        Self::longest_first(
            DEFAULT_ENDINGS
                .iter()
                .map(|(phrase, ending)| ((*phrase).to_owned(), *ending))
                .collect(),
        )
    }
}

impl Endings {
    /// Every phrase with its ending, longest phrase first.
    pub fn entries(&self) -> impl Iterator<Item = (&str, Ending)> {
        self.0
            .iter()
            .map(|(phrase, ending)| (phrase.as_str(), *ending))
    }

    /// Longest first, so "please submit" wins over "submit".
    fn longest_first(mut entries: Vec<(String, Ending)>) -> Self {
        entries.sort_by_key(|(phrase, _)| (Reverse(phrase.chars().count()), phrase.clone()));
        Self(entries)
    }

    /// The first ending, longest phrase first, that `text` ends with (allowing trailing
    /// artifacts), and the text before its phrase.
    fn find<'a>(&self, text: &'a str) -> Option<(Ending, &'a str)> {
        let chars: Vec<char> = text.chars().collect();
        for (phrase, ending) in &self.0 {
            let starts = (0..chars.len()).filter(|&at| at == 0 || chars[at - 1].is_whitespace());
            for start in starts {
                if let Some(end) = phrase_end(&chars, start, phrase)
                    && artifacts_to_end(&chars[end..], 0, ENDING_ARTIFACTS_MAX)
                {
                    let byte = text.char_indices().nth(start).map_or(0, |(byte, _)| byte);
                    return Some((*ending, text[..byte].trim()));
                }
            }
        }
        None
    }
}

/// The speech silence the user must keep after each delivering ending before it is delivered.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(try_from = "RawEndingPauses")]
pub struct EndingPauses {
    paste: Duration,
    submit: Duration,
    task: Duration,
}

/// A pause was outside the range the user may choose. Shown as written.
#[derive(Clone, Copy, Debug, PartialEq, thiserror::Error)]
#[error("The {ending} pause must be a number of seconds from 0 to 5.")]
pub struct PauseError {
    ending: &'static str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEndingPauses {
    paste: Option<f64>,
    submit: Option<f64>,
    task: Option<f64>,
}

impl TryFrom<RawEndingPauses> for EndingPauses {
    type Error = PauseError;

    fn try_from(raw: RawEndingPauses) -> Result<Self, PauseError> {
        let defaults = Self::default();
        let pause = |ending: &'static str, seconds: Option<f64>, default: Duration| match seconds {
            None => Ok(default),
            Some(seconds) if (0.0..=5.0).contains(&seconds) => Ok(Duration::from_secs_f64(seconds)),
            Some(_) => Err(PauseError { ending }),
        };
        Ok(Self {
            paste: pause("paste", raw.paste, defaults.paste)?,
            submit: pause("submit", raw.submit, defaults.submit)?,
            task: pause("task", raw.task, defaults.task)?,
        })
    }
}

impl Serialize for EndingPauses {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(3))?;
        map.serialize_entry("paste", &self.paste.as_secs_f64())?;
        map.serialize_entry("submit", &self.submit.as_secs_f64())?;
        map.serialize_entry("task", &self.task.as_secs_f64())?;
        map.end()
    }
}

impl Default for EndingPauses {
    fn default() -> Self {
        Self {
            paste: Duration::from_millis(700),
            submit: Duration::from_millis(2500),
            task: Duration::from_millis(2500),
        }
    }
}

impl EndingPauses {
    #[must_use]
    pub fn get(self, route: CaptureRoute) -> Duration {
        match route {
            CaptureRoute::Paste | CaptureRoute::Write => self.paste,
            CaptureRoute::Submit => self.submit,
            CaptureRoute::Task | CaptureRoute::Control => self.task,
        }
    }
}

/// How long a capture may stay open without words, and in total, before it is stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "RawCaptureLimits")]
pub struct CaptureLimits {
    idle: Duration,
    max: Duration,
}

/// A limit was outside what a capture can sensibly use. Shown as written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("The {limit} limit must be a whole number of seconds from {min} to {max}.")]
pub struct LimitError {
    limit: &'static str,
    min: u64,
    max: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCaptureLimits {
    idle: Option<u64>,
    max: Option<u64>,
}

impl TryFrom<RawCaptureLimits> for CaptureLimits {
    type Error = LimitError;

    fn try_from(raw: RawCaptureLimits) -> Result<Self, LimitError> {
        let defaults = Self::default();
        let limit =
            |limit: &'static str, range: (u64, u64), seconds: Option<u64>, default| match seconds {
                None => Ok(default),
                Some(seconds) if (range.0..=range.1).contains(&seconds) => {
                    Ok(Duration::from_secs(seconds))
                }
                Some(_) => Err(LimitError {
                    limit,
                    min: range.0,
                    max: range.1,
                }),
            };
        Ok(Self {
            idle: limit("idle", (10, 600), raw.idle, defaults.idle)?,
            max: limit("max", (60, 3600), raw.max, defaults.max)?,
        })
    }
}

impl Serialize for CaptureLimits {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry("idle", &self.idle.as_secs())?;
        map.serialize_entry("max", &self.max.as_secs())?;
        map.end()
    }
}

impl Default for CaptureLimits {
    fn default() -> Self {
        Self {
            idle: Duration::from_secs(60),
            max: Duration::from_secs(300),
        }
    }
}

impl CaptureLimits {
    /// How long a capture may go without recognized words.
    #[must_use]
    pub fn idle(self) -> Duration {
        self.idle
    }

    /// How long a capture may stay open, however many words it receives.
    #[must_use]
    pub fn max(self) -> Duration {
        self.max
    }
}

/// Where an armed ending is in its silence window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuietWindow {
    /// The ending arrived while the user was still audibly speaking; counting starts at the
    /// first quiet frame.
    WaitingForQuiet,
    /// Continuous quiet since `since`; the ending is delivered once the pause has passed.
    CountingDown { since: Instant },
}

/// What armed an ending: a recognizer's final, or a partial that a final may still settle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndingSource {
    Partial,
    Final,
}

/// An ending heard but not yet delivered: continued speech cancels it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingEnding {
    pub route: CaptureRoute,
    pub source: EndingSource,
    /// The capture without the ending phrase, as the recognizer wrote it.
    pub heard: String,
    /// What will be delivered: `heard`, rewritten by number formatting or cleanup.
    pub text: String,
    pub window: QuietWindow,
    /// The whole capture is a task and no ending was spoken.
    pub without_ending: bool,
}

/// What a delivered capture asks the caller to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureRequest {
    pub route: CaptureRoute,
    pub text: String,
}

/// What one final transcript did to the capture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FinalStep {
    /// The capture grew, was scratched, or the final was ignored; capture continues.
    /// `cancelled_pending` is true when it also cancelled an armed ending.
    Continue { cancelled_pending: bool },
    /// An ending is armed (replacing any earlier one) and its quiet window starts.
    Armed(PendingEnding),
    /// The user said "never mind": the capture is discarded.
    Cancelled {
        /// What was dictated before the phrase; nothing was delivered.
        dictated: Option<String>,
    },
}

/// What one partial transcript did to the capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartialStep {
    /// Nothing visible changed.
    Unchanged,
    /// The partial cancelled the armed ending.
    Cancelled,
}

/// What a partial's ending became after the speaker stayed quiet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Promotion {
    /// The ending is armed and its quiet window counts from the first quiet frame.
    Armed(PendingEnding),
    /// The user said "never mind": the capture is discarded.
    NeverMind { dictated: Option<String> },
}

/// What one quiet frame did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuietStep {
    Nothing,
    /// The armed ending's countdown started.
    CountdownStarted,
    Promoted(Promotion),
}

/// Quiet frames, 240 ms, an ending heard in a partial must survive before it counts.
const PROMOTION_FRAMES: u8 = 3;

/// What an ending phrase in the capture so far asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Heard {
    Deliver {
        route: CaptureRoute,
        without_ending: bool,
    },
    NeverMind,
}

/// An ending the latest partial ends in, waiting for quiet to count as armed.
#[derive(Debug)]
struct Candidate {
    heard: Heard,
    before: String,
    said: String,
    quiet_frames: u8,
    quiet_since: Option<Instant>,
}

/// An armed ending with the whole capture as it was said, phrase included.
#[derive(Debug)]
struct Armed {
    ending: PendingEnding,
    said: String,
}

/// The capture cannot take more text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("This capture is full. Finish or cancel it before continuing.")]
pub struct CaptureFullError;

/// What a wake-word capture listens for; a hold has none of it.
#[derive(Debug)]
struct Spoken {
    endings: Endings,
    /// The scripts whose phrase, spoken alone, runs without an ending.
    scripts: Vec<Script>,
    commands: bool,
}

/// One dictation: final transcripts in, an ending delivered after a quiet pause out.
/// Pure and synchronous; the caller supplies every instant.
#[derive(Debug)]
pub struct CaptureSession {
    spoken: Option<Spoken>,
    pauses: EndingPauses,
    pieces: Vec<String>,
    scratched: bool,
    pending: Option<Armed>,
    candidate: Option<Candidate>,
}

impl CaptureSession {
    #[must_use]
    pub fn new(endings: Endings, pauses: EndingPauses, scripts: Vec<Script>) -> Self {
        Self {
            spoken: Some(Spoken {
                endings,
                scripts,
                commands: false,
            }),
            pauses,
            pieces: Vec::new(),
            scratched: false,
            pending: None,
            candidate: None,
        }
    }

    pub(crate) fn control(endings: &Endings) -> Self {
        let cancel = Endings(
            endings
                .0
                .iter()
                .filter(|(_, end)| *end == Ending::Cancel)
                .cloned()
                .collect(),
        );
        Self {
            spoken: Some(Spoken {
                endings: cancel,
                scripts: Vec::new(),
                commands: true,
            }),
            ..Self::without_endings()
        }
    }

    /// A capture opened by holding the dictation key: no spoken phrase is an ending, so
    /// every word is dictated text.
    #[must_use]
    pub fn without_endings() -> Self {
        Self {
            spoken: None,
            pauses: EndingPauses::default(),
            pieces: Vec::new(),
            scratched: false,
            pending: None,
            candidate: None,
        }
    }

    /// Everything captured so far; an armed ending's phrase is still in it until delivery.
    #[must_use]
    pub fn text(&self) -> String {
        self.pieces.join(" ")
    }

    /// Keeps the finalized pieces and treats subsequent finals as dictated words.
    pub(crate) fn keep_finals(&mut self) {
        self.spoken = None;
        self.candidate = None;
        self.pending = None;
    }

    /// Whether the user said "scratch that" at any point.
    #[must_use]
    pub fn scratched(&self) -> bool {
        self.scratched
    }

    #[must_use]
    pub fn pending(&self) -> Option<&PendingEnding> {
        self.pending.as_ref().map(|armed| &armed.ending)
    }

    /// The armed ending, to replace its text with what the user will confirm.
    pub fn pending_mut(&mut self) -> Option<&mut PendingEnding> {
        self.pending.as_mut().map(|armed| &mut armed.ending)
    }

    /// When the armed ending's running countdown started; `None` until quiet starts.
    #[must_use]
    pub fn quiet_since(&self) -> Option<Instant> {
        match self.pending.as_ref()?.ending.window {
            QuietWindow::CountingDown { since } => Some(since),
            QuietWindow::WaitingForQuiet => None,
        }
    }

    /// When the armed ending is delivered if the quiet continues; `None` until quiet starts.
    #[must_use]
    pub fn ready_at(&self) -> Option<Instant> {
        let pause = self.pauses.get(self.pending.as_ref()?.ending.route);
        Some(self.quiet_since()? + pause)
    }

    /// Applies one final transcript. `speech` is whether the user is audibly speaking right now.
    ///
    /// # Errors
    /// Fails, leaving the capture unchanged, when the text would pass [`MAX_CAPTURE_CHARS`].
    pub fn on_final(
        &mut self,
        transcript: &str,
        now: Instant,
        speech: bool,
    ) -> Result<FinalStep, CaptureFullError> {
        let (closing, text, combined) = self.combined(transcript);
        if text.is_empty() || artifacts_to_end(&text.chars().collect::<Vec<_>>(), 1, 2) {
            self.close_last_piece(closing);
            return Ok(FinalStep::Continue {
                cancelled_pending: false,
            });
        }
        self.candidate = None;
        let cancelled_pending = self.pending.is_some();
        let ending = self
            .spoken
            .as_ref()
            .and_then(|spoken| spoken.endings.find(&combined));
        if ending.is_none() && combined.chars().count() > MAX_CAPTURE_CHARS {
            return Err(CaptureFullError);
        }
        self.close_last_piece(closing);
        match ending {
            Some((Ending::Cancel, before)) => {
                self.pieces.clear();
                self.pending = None;
                Ok(FinalStep::Cancelled {
                    dictated: (!before.trim().is_empty()).then(|| before.to_owned()),
                })
            }
            Some((Ending::Scratch, before)) => {
                self.scratched = true;
                let kept = kept_pieces(
                    self.pieces.iter().map(String::as_str).chain([text]),
                    before.chars().count(),
                );
                self.pieces.truncate(kept);
                self.pending = None;
                Ok(FinalStep::Continue { cancelled_pending })
            }
            Some((Ending::Paste, before)) => {
                self.arm(CaptureRoute::Paste, before, text, now, speech, false)
            }
            Some((Ending::Write, before)) => {
                self.arm(CaptureRoute::Write, before, text, now, speech, false)
            }
            Some((Ending::Submit, before)) => {
                self.arm(CaptureRoute::Submit, before, text, now, speech, false)
            }
            Some((Ending::Task, before)) => {
                self.arm(CaptureRoute::Task, before, text, now, speech, false)
            }
            None => {
                if self.is_whole_task(&combined) {
                    return self.arm(CaptureRoute::Task, &combined, text, now, speech, true);
                }
                self.pieces.push(text.to_owned());
                self.pending = None;
                Ok(FinalStep::Continue { cancelled_pending })
            }
        }
    }

    /// `transcript` split into the punctuation closing the last piece and its own words, and the
    /// capture so far with it.
    fn combined<'a>(&self, transcript: &'a str) -> (&'a str, &'a str, String) {
        let (closing, text) = closing_punctuation(transcript.trim());
        let closing = if self.pieces.is_empty() { "" } else { closing };
        let mut combined = self.pieces.join(" ");
        combined.push_str(closing);
        if !combined.is_empty() {
            combined.push(' ');
        }
        combined.push_str(text);
        (closing, text, combined)
    }

    fn close_last_piece(&mut self, closing: &str) {
        if let Some(last) = self.pieces.last_mut() {
            last.push_str(closing);
        }
    }

    /// Whether `text` alone is a task that needs no spoken ending: a configured phrase, else
    /// `open <host>`.
    fn is_whole_task(&self, text: &str) -> bool {
        self.spoken.as_ref().is_some_and(|spoken| {
            !spoken.commands
                && matches!(
                    tasks::decide(text, &spoken.scripts),
                    Ok(Task::OpenUrl { .. } | Task::FocusApp { .. })
                )
        })
    }

    fn arm(
        &mut self,
        route: CaptureRoute,
        before: &str,
        text: &str,
        now: Instant,
        speech: bool,
        without_ending: bool,
    ) -> Result<FinalStep, CaptureFullError> {
        if before.chars().count() > MAX_CAPTURE_CHARS {
            return Err(CaptureFullError);
        }
        self.pieces.push(text.to_owned());
        let said = self.text();
        let mut keeps_window = false;
        if let Some(armed) = self.pending.as_mut()
            && armed.ending.route == route
            && armed.ending.without_ending == without_ending
        {
            if armed.ending.source == EndingSource::Partial {
                // The final settles the ending a partial armed; a submit or task restarts its
                // pause because the pause confirms the text shown.
                if armed.ending.heard == before {
                    armed.ending.source = EndingSource::Final;
                    armed.said.clone_from(&said);
                    return Ok(FinalStep::Continue {
                        cancelled_pending: false,
                    });
                }
                if matches!(route, CaptureRoute::Paste | CaptureRoute::Write) {
                    armed.ending.source = EndingSource::Final;
                    before.clone_into(&mut armed.ending.heard);
                    before.clone_into(&mut armed.ending.text);
                    armed.said.clone_from(&said);
                    return Ok(FinalStep::Continue {
                        cancelled_pending: false,
                    });
                }
            } else {
                keeps_window = armed.ending.heard == before;
            }
        }
        let window = self.window(keeps_window, now, speech);
        Ok(FinalStep::Armed(self.set_pending(
            route,
            before,
            &said,
            EndingSource::Final,
            window,
            without_ending,
        )))
    }

    fn window(&self, keeps_window: bool, now: Instant, speech: bool) -> QuietWindow {
        match self.pending.as_ref().map(|armed| &armed.ending) {
            Some(pending) if keeps_window => pending.window,
            _ if speech => QuietWindow::WaitingForQuiet,
            _ => QuietWindow::CountingDown { since: now },
        }
    }

    fn set_pending(
        &mut self,
        route: CaptureRoute,
        before: &str,
        said: &str,
        source: EndingSource,
        window: QuietWindow,
        without_ending: bool,
    ) -> PendingEnding {
        let ending = PendingEnding {
            route,
            source,
            heard: before.to_owned(),
            text: before.to_owned(),
            window,
            without_ending,
        };
        self.pending = Some(Armed {
            ending: ending.clone(),
            said: said.to_owned(),
        });
        ending
    }

    /// What the capture so far asks for in its ending, if anything a partial may act on:
    /// scratch is left to finals, since a partial can still change.
    fn heard_ending(&self, combined: &str) -> Option<(Heard, String)> {
        let spoken = self.spoken.as_ref()?;
        let deliver = |route, without_ending| Heard::Deliver {
            route,
            without_ending,
        };
        let (heard, before) = match spoken.endings.find(combined) {
            Some((Ending::Paste, before)) => (deliver(CaptureRoute::Paste, false), before),
            Some((Ending::Write, before)) => (deliver(CaptureRoute::Write, false), before),
            Some((Ending::Submit, before)) => (deliver(CaptureRoute::Submit, false), before),
            Some((Ending::Task, before)) => (deliver(CaptureRoute::Task, false), before),
            Some((Ending::Cancel, before)) => (Heard::NeverMind, before),
            None if self.is_whole_task(combined) => (deliver(CaptureRoute::Task, true), combined),
            Some((Ending::Scratch, _)) | None => return None,
        };
        (before.chars().count() <= MAX_CAPTURE_CHARS).then(|| (heard, before.to_owned()))
    }

    /// Applies a partial transcript to a wake capture. An ending the capture so far ends in
    /// is only a candidate: [`Self::on_quiet_frame`] arms it after three quiet
    /// frames, so a phrase inside a sentence never acts. A partial restating the armed ending
    /// changes nothing, and one that changes a pasted or written text updates it in place; any
    /// other partial with words cancels the armed ending. Empty and artifact-only partials
    /// (`[noise]`, `uh`) never do.
    pub fn on_partial(&mut self, transcript: &str) -> PartialStep {
        if !has_words(transcript) {
            return PartialStep::Unchanged;
        }
        let (_, _, combined) = self.combined(transcript);
        let Some((heard, before)) = self.heard_ending(&combined) else {
            self.candidate = None;
            return self.cancel_pending();
        };
        if let (
            Some(armed),
            Heard::Deliver {
                route,
                without_ending,
            },
        ) = (self.pending.as_mut(), &heard)
            && armed.ending.route == *route
            && armed.ending.without_ending == *without_ending
        {
            if armed.ending.heard == before {
                return PartialStep::Unchanged;
            }
            if armed.ending.source == EndingSource::Partial
                && matches!(route, CaptureRoute::Paste | CaptureRoute::Write)
            {
                armed.ending.heard.clone_from(&before);
                armed.ending.text = before;
                return PartialStep::Unchanged;
            }
        }
        if self
            .candidate
            .as_ref()
            .is_some_and(|candidate| candidate.heard == heard && candidate.before == before)
        {
            if let Some(candidate) = self.candidate.as_mut() {
                candidate.said = combined;
            }
            return PartialStep::Unchanged;
        }
        self.candidate = Some(Candidate {
            heard,
            before,
            said: combined,
            quiet_frames: 0,
            quiet_since: None,
        });
        self.cancel_pending()
    }

    fn cancel_pending(&mut self) -> PartialStep {
        if self.pending.take().is_some() {
            PartialStep::Cancelled
        } else {
            PartialStep::Unchanged
        }
    }

    /// Reports one quiet audio frame: it starts the armed ending's countdown, or counts toward
    /// arming the ending a partial heard.
    pub fn on_quiet_frame(&mut self, now: Instant) -> QuietStep {
        if let Some(armed) = self.pending.as_mut()
            && matches!(armed.ending.window, QuietWindow::WaitingForQuiet)
        {
            armed.ending.window = QuietWindow::CountingDown { since: now };
            return QuietStep::CountdownStarted;
        }
        let Some(candidate) = self.candidate.as_mut() else {
            return QuietStep::Nothing;
        };
        let since = *candidate.quiet_since.get_or_insert(now);
        candidate.quiet_frames += 1;
        if candidate.quiet_frames < PROMOTION_FRAMES {
            return QuietStep::Nothing;
        }
        let Some(Candidate {
            heard,
            before,
            said,
            ..
        }) = self.candidate.take()
        else {
            return QuietStep::Nothing;
        };
        match heard {
            Heard::NeverMind => {
                self.pieces.clear();
                self.pending = None;
                QuietStep::Promoted(Promotion::NeverMind {
                    dictated: (!before.trim().is_empty()).then_some(before),
                })
            }
            Heard::Deliver {
                route,
                without_ending,
            } => QuietStep::Promoted(Promotion::Armed(self.set_pending(
                route,
                &before,
                &said,
                EndingSource::Partial,
                QuietWindow::CountingDown { since },
                without_ending,
            ))),
        }
    }

    /// Reports local speech; returns whether it stopped a running countdown, which restarts at
    /// the next quiet frame. It also restarts the quiet an unarmed partial ending needs. A
    /// recognized partial still cancels.
    pub fn on_local_speech(&mut self) -> bool {
        if let Some(candidate) = self.candidate.as_mut() {
            candidate.quiet_frames = 0;
            candidate.quiet_since = None;
        }
        match self.pending.as_mut() {
            Some(armed) if matches!(armed.ending.window, QuietWindow::CountingDown { .. }) => {
                armed.ending.window = QuietWindow::WaitingForQuiet;
                true
            }
            _ => false,
        }
    }

    /// Delivers the armed ending once its quiet window has lasted the whole pause. A Task whose
    /// text is no task pastes the whole capture instead, phrase included.
    pub fn poll_ready(&mut self, now: Instant) -> Option<CaptureRequest> {
        let ready_at = self.ready_at()?;
        if now < ready_at {
            return None;
        }
        let Armed {
            ending: pending,
            said,
        } = self.pending.take()?;
        let (route, text) = if pending.route == CaptureRoute::Task
            && !pending.without_ending
            && !self.is_whole_task(&pending.text)
        {
            (CaptureRoute::Paste, said)
        } else {
            (pending.route, pending.text)
        };
        self.pieces = if text.is_empty() {
            Vec::new()
        } else {
            vec![text.clone()]
        };
        Some(CaptureRequest { route, text })
    }
}

/// How many leading `pieces` survive "scratch that" when `before_len` characters precede the
/// phrase: the pieces wholly inside it, minus the last one if the phrase directly followed it.
fn kept_pieces<'a>(pieces: impl Iterator<Item = &'a str>, before_len: usize) -> usize {
    let mut used = 0;
    let mut kept = 0;
    for piece in pieces {
        let end = used + piece.chars().count();
        if end > before_len {
            break;
        }
        kept += 1;
        used = end + 1;
    }
    if kept > 0 && used >= before_len {
        kept -= 1;
    }
    kept
}

/// Where `phrase`'s words end if they start at `start`, separated by any punctuation or space.
fn phrase_end(chars: &[char], start: usize, phrase: &str) -> Option<usize> {
    let mut at = start;
    for (index, word) in phrase.split(' ').enumerate() {
        if index > 0 {
            let gap = chars[at..].iter().take_while(|c| is_separator(**c)).count();
            if gap == 0 {
                return None;
            }
            at += gap;
        }
        for expected in word.chars() {
            if !chars.get(at).is_some_and(|c| same_letter(*c, expected)) {
                return None;
            }
            at += 1;
        }
    }
    Some(at)
}

fn same_letter(heard: char, expected: char) -> bool {
    heard == expected || heard.to_lowercase().eq(expected.to_lowercase())
}

/// Splits `text` into the punctuation that opens it, as a word of its own before more words, and
/// the rest. A model that keeps its context across a pause ends the previous sentence at the start
/// of the next final.
fn closing_punctuation(text: &str) -> (&str, &str) {
    let end = text
        .find(|c: char| !matches!(c, '.' | '!' | '?' | ',' | ';' | ':'))
        .unwrap_or(text.len());
    let (closing, rest) = text.split_at(end);
    if closing.is_empty() || !rest.starts_with(char::is_whitespace) || rest.trim().is_empty() {
        return ("", text);
    }
    (closing, rest.trim_start())
}

fn is_separator(c: char) -> bool {
    c.is_whitespace() || matches!(c, '.' | '!' | '?' | ',' | ';' | ':')
}

/// Whether `transcript` holds words, not only punctuation or one or two artifacts such as
/// `[noise]` or `uh`.
#[must_use]
pub fn has_words(transcript: &str) -> bool {
    let chars: Vec<char> = transcript.chars().collect();
    !chars.iter().all(|c| is_separator(*c)) && !artifacts_to_end(&chars, 1, 2)
}

/// Whether `chars` is only separators and `min..=max` artifacts, each followed by separators.
fn artifacts_to_end(chars: &[char], min: usize, max: usize) -> bool {
    let skipped = chars.iter().take_while(|c| is_separator(**c)).count();
    let rest = &chars[skipped..];
    if rest.is_empty() {
        return min == 0;
    }
    max > 0
        && artifact_lengths(rest)
            .into_iter()
            .any(|len| artifacts_to_end(&rest[len..], min.saturating_sub(1), max - 1))
}

/// Every length of an artifact that `rest` starts with: `[noise]`, `(breathing)`, `<|nospeech|>`,
/// and the filler sounds uh, um, hm, mh, ah and erm.
fn artifact_lengths(rest: &[char]) -> Vec<usize> {
    let mut lengths = Vec::new();
    delimited(rest, "[", "]", ['[', ']'], &mut lengths);
    delimited(rest, "(", ")", ['(', ')'], &mut lengths);
    delimited(rest, "<|", "|>", ['<', '>'], &mut lengths);
    for filler in ["uh", "um", "hm", "mh", "ah", "erm"] {
        filler_runs(rest, filler, 0, &mut lengths);
    }
    lengths
}

fn starts_with(chars: &[char], pattern: &str) -> bool {
    chars.len() >= pattern.len() && chars.iter().zip(pattern.chars()).all(|(a, b)| *a == b)
}

fn delimited(rest: &[char], open: &str, close: &str, banned: [char; 2], out: &mut Vec<usize>) {
    if !starts_with(rest, open) {
        return;
    }
    let body = &rest[open.len()..];
    for count in 1..=ARTIFACT_BODY_MAX {
        match body.get(count - 1) {
            Some(c) if !banned.contains(c) && !matches!(c, '\r' | '\n') => {}
            _ => return,
        }
        if starts_with(&body[count..], close) {
            out.push(open.len() + count + close.len());
        }
    }
}

/// Lengths of `rest`'s prefixes made of one or more repeats of each letter of `letters` in turn.
fn filler_runs(rest: &[char], letters: &str, used: usize, out: &mut Vec<usize>) {
    let Some(letter) = letters.chars().next() else {
        out.push(used);
        return;
    };
    let run = rest[used..]
        .iter()
        .take_while(|c| c.eq_ignore_ascii_case(&letter))
        .count();
    for take in 1..=run {
        filler_runs(rest, &letters[1..], used + take, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> CaptureSession {
        CaptureSession::new(Endings::default(), EndingPauses::default(), Vec::new())
    }

    fn partial(session: &mut CaptureSession, text: &str) -> PartialStep {
        session.on_partial(text)
    }

    type Armed = Option<(CaptureRoute, &'static str, bool)>;
    type Delivered = Option<(CaptureRoute, &'static str)>;

    /// `frames` quiet frames 80 ms apart from `base`; the last step.
    fn quiet(session: &mut CaptureSession, base: Instant, frames: u64) -> QuietStep {
        (0..frames)
            .map(|frame| session.on_quiet_frame(ms(base, frame * 80)))
            .last()
            .unwrap()
    }

    fn promoted(step: QuietStep) -> PendingEnding {
        match step {
            QuietStep::Promoted(Promotion::Armed(pending)) => pending,
            other => panic!("not armed: {other:?}"),
        }
    }

    fn ms(base: Instant, millis: u64) -> Instant {
        base + Duration::from_millis(millis)
    }

    fn endings(entries: &[(&str, Ending)]) -> Result<Endings, EndingsError> {
        Endings::try_from(
            entries
                .iter()
                .map(|(phrase, ending)| ((*phrase).to_owned(), *ending))
                .collect::<BTreeMap<_, _>>(),
        )
    }

    /// Feeds finals with no speech and returns the last step.
    fn feed(session: &mut CaptureSession, finals: &[&str]) -> FinalStep {
        let now = Instant::now();
        let mut step = FinalStep::Continue {
            cancelled_pending: false,
        };
        for text in finals {
            step = session.on_final(text, now, false).unwrap();
        }
        step
    }

    fn armed(route: CaptureRoute, text: &str) -> (CaptureRoute, String) {
        (route, text.to_owned())
    }

    fn cancelled(dictated: &str) -> FinalStep {
        FinalStep::Cancelled {
            dictated: Some(dictated.to_owned()),
        }
    }

    fn armed_parts(step: &FinalStep) -> (CaptureRoute, String) {
        match step {
            FinalStep::Armed(pending) => (pending.route, pending.text.clone()),
            other => panic!("expected an armed ending, got {other:?}"),
        }
    }

    #[test]
    fn an_ending_delivers_the_capture_only_after_the_whole_pause() {
        let explained = "Explain how to submit a change. Then show the next test.";
        let sentences: &[&str] = &[
            "Explain how to submit a change.",
            "Then show the next test.",
        ];
        // (finals before the ending, ending, armed route, armed text, pause, delivered)
        for (finals, ending, route, before, pause, delivered) in [
            (
                sentences,
                "paste that",
                CaptureRoute::Paste,
                explained,
                700,
                (CaptureRoute::Paste, explained),
            ),
            (
                sentences,
                "Paste that.",
                CaptureRoute::Paste,
                explained,
                700,
                (CaptureRoute::Paste, explained),
            ),
            (
                sentences,
                "write that out",
                CaptureRoute::Write,
                explained,
                700,
                (CaptureRoute::Write, explained),
            ),
            (
                sentences,
                "SUBMIT!",
                CaptureRoute::Submit,
                explained,
                2500,
                (CaptureRoute::Submit, explained),
            ),
            (
                sentences,
                "do that.",
                CaptureRoute::Task,
                explained,
                2500,
                (
                    CaptureRoute::Paste,
                    "Explain how to submit a change. Then show the next test. do that.",
                ),
            ),
            (
                &[],
                "Yeah, we should definitely do that.",
                CaptureRoute::Task,
                "Yeah, we should definitely",
                2500,
                (CaptureRoute::Paste, "Yeah, we should definitely do that."),
            ),
            (
                &[],
                "open example.com do that",
                CaptureRoute::Task,
                "open example.com",
                2500,
                (CaptureRoute::Task, "open example.com"),
            ),
        ] {
            let mut session = session();
            let base = Instant::now();
            for text in finals {
                assert_eq!(
                    session.on_final(text, base, false),
                    Ok(FinalStep::Continue {
                        cancelled_pending: false
                    })
                );
            }
            let step = session.on_final(ending, base, false).unwrap();
            assert_eq!(armed_parts(&step), armed(route, before), "{ending}");
            assert_eq!(session.poll_ready(ms(base, pause - 1)), None, "{ending}");
            assert_eq!(
                session.poll_ready(ms(base, pause)),
                Some(CaptureRequest {
                    route: delivered.0,
                    text: delivered.1.to_owned()
                }),
                "{ending}"
            );
            assert_eq!(session.pending(), None);
            assert_eq!(session.text(), delivered.1);
        }
    }

    #[test]
    fn an_ending_armed_during_speech_counts_down_from_the_first_quiet_frame() {
        let base = Instant::now();
        let mut session = session();
        let step = session
            .on_final("hello paste that", ms(base, 100), true)
            .unwrap();
        assert_eq!(
            step,
            FinalStep::Armed(PendingEnding {
                source: EndingSource::Final,
                route: CaptureRoute::Paste,
                heard: "hello".to_owned(),
                text: "hello".to_owned(),
                window: QuietWindow::WaitingForQuiet,
                without_ending: false,
            })
        );
        assert_eq!(session.ready_at(), None);
        assert_eq!(session.poll_ready(ms(base, 100_000)), None);

        assert_eq!(
            session.on_quiet_frame(ms(base, 10_000)),
            QuietStep::CountdownStarted
        );
        assert_eq!(session.on_quiet_frame(ms(base, 10_080)), QuietStep::Nothing);
        assert_eq!(
            session.pending().map(|pending| pending.window),
            Some(QuietWindow::CountingDown {
                since: ms(base, 10_000)
            })
        );
        assert_eq!(session.ready_at(), Some(ms(base, 10_700)));
        assert_eq!(session.poll_ready(ms(base, 10_699)), None);
        assert_eq!(
            session
                .poll_ready(ms(base, 10_700))
                .map(|request| request.text),
            Some("hello".to_owned())
        );
    }

    #[test]
    fn local_speech_stops_a_running_countdown_until_quiet_returns() {
        let base = Instant::now();
        let mut session = session();
        assert!(!session.on_local_speech(), "no ending pending");
        session
            .on_final("hello paste that", ms(base, 0), false)
            .unwrap();
        assert!(session.on_local_speech());
        assert!(!session.on_local_speech(), "already waiting for quiet");
        assert_eq!(session.ready_at(), None);
        assert_eq!(session.poll_ready(ms(base, 100_000)), None);

        assert_eq!(
            session.on_quiet_frame(ms(base, 3_000)),
            QuietStep::CountdownStarted
        );
        assert_eq!(session.poll_ready(ms(base, 3_699)), None);
        assert!(session.poll_ready(ms(base, 3_700)).is_some());
    }

    #[test]
    fn continued_speech_cancels_an_ending_and_a_new_one_restarts_the_pause() {
        let base = Instant::now();
        let mut session = session();
        session
            .on_final("hello submit", ms(base, 10_000), false)
            .unwrap();
        assert_eq!(partial(&mut session, ""), PartialStep::Unchanged);
        assert_eq!(partial(&mut session, "[noise]"), PartialStep::Unchanged);
        assert!(session.pending().is_some());
        assert_eq!(partial(&mut session, "more"), PartialStep::Cancelled);
        assert_eq!(session.pending(), None);
        assert_eq!(session.poll_ready(ms(base, 12_500)), None);
        assert_eq!(partial(&mut session, "more again"), PartialStep::Unchanged);

        assert_eq!(
            session.on_final("  ", ms(base, 11_000), false),
            Ok(FinalStep::Continue {
                cancelled_pending: false
            })
        );
        assert_eq!(session.poll_ready(ms(base, 13_500)), None);
        session
            .on_final("more words submit", ms(base, 13_000), false)
            .unwrap();
        assert_eq!(session.poll_ready(ms(base, 15_499)), None);
        assert_eq!(
            session.poll_ready(ms(base, 15_500)),
            Some(CaptureRequest {
                route: CaptureRoute::Submit,
                text: "hello submit more words".to_owned()
            })
        );
    }

    #[test]
    fn a_partial_ending_arms_after_quiet_and_a_final_settles_it() {
        let base = Instant::now();
        let mut session = session();
        feed(&mut session, &["first piece"]);
        assert_eq!(
            partial(&mut session, "second paste that"),
            PartialStep::Unchanged
        );
        assert_eq!(session.pending(), None, "a candidate is silent until quiet");
        assert_eq!(quiet(&mut session, base, 2), QuietStep::Nothing);
        let pending = promoted(session.on_quiet_frame(ms(base, 160)));
        assert_eq!(
            (pending.route, pending.source, pending.heard.as_str()),
            (
                CaptureRoute::Paste,
                EndingSource::Partial,
                "first piece second"
            )
        );
        assert_eq!(
            pending.window,
            QuietWindow::CountingDown { since: base },
            "the window counts from the first quiet frame"
        );
        assert_eq!(
            session.text(),
            "first piece",
            "a partial is never kept as text"
        );

        // A restated partial changes nothing, whatever the engine made of the text.
        session.pending_mut().unwrap().text = "rewritten".to_owned();
        assert_eq!(
            partial(&mut session, "second paste that."),
            PartialStep::Unchanged
        );
        assert_eq!(session.pending().unwrap().text, "rewritten");
        // A changed text for the same pasted route is taken in place, keeping the window.
        assert_eq!(
            partial(&mut session, "third paste that"),
            PartialStep::Unchanged
        );
        let pending = session.pending().unwrap();
        assert_eq!(pending.text, "first piece third");
        assert_eq!(pending.window, QuietWindow::CountingDown { since: base });

        // A final with the same heard text settles it without re-arming.
        assert_eq!(
            session.on_final("third paste that", ms(base, 400), true),
            Ok(FinalStep::Continue {
                cancelled_pending: false
            })
        );
        let pending = session.pending().unwrap();
        assert_eq!(
            (pending.source, pending.window),
            (
                EndingSource::Final,
                QuietWindow::CountingDown { since: base }
            )
        );
        assert_eq!(session.text(), "first piece third paste that");
    }

    #[test]
    fn a_final_differing_from_a_partial_submit_restarts_its_window() {
        let base = Instant::now();
        let mut session = session();
        partial(&mut session, "hello submit");
        quiet(&mut session, base, 3);
        let step = session
            .on_final("hello there submit", ms(base, 1_000), false)
            .unwrap();
        let FinalStep::Armed(pending) = step else {
            panic!("not armed: {step:?}");
        };
        assert_eq!(
            (pending.heard.as_str(), pending.source, pending.window),
            (
                "hello there",
                EndingSource::Final,
                QuietWindow::CountingDown {
                    since: ms(base, 1_000)
                }
            )
        );
    }

    #[test]
    fn an_ending_in_a_partial_acts_only_after_quiet_and_only_when_a_final_would_deliver() {
        let base = Instant::now();
        // (said, what it became after three quiet frames, what was delivered)
        let cases: [(&str, Armed, Delivered); 6] = [
            (
                "hello submit",
                Some((CaptureRoute::Submit, "hello", false)),
                Some((CaptureRoute::Submit, "hello")),
            ),
            (
                "hello write that out",
                Some((CaptureRoute::Write, "hello", false)),
                Some((CaptureRoute::Write, "hello")),
            ),
            (
                "open google.com",
                Some((CaptureRoute::Task, "open google.com", true)),
                Some((CaptureRoute::Task, "open google.com")),
            ),
            (
                "Yeah, we should definitely do that.",
                Some((CaptureRoute::Task, "Yeah, we should definitely", false)),
                Some((CaptureRoute::Paste, "Yeah, we should definitely do that.")),
            ),
            ("hello scratch that", None, None),
            ("hello", None, None),
        ];
        for (said, armed, delivered) in cases {
            let mut session = session();
            partial(&mut session, said);
            let step = quiet(&mut session, base, 3);
            match armed {
                Some((route, heard, without_ending)) => {
                    let pending = promoted(step);
                    assert_eq!(
                        (
                            pending.route,
                            pending.heard.as_str(),
                            pending.without_ending
                        ),
                        (route, heard, without_ending),
                        "{said:?}"
                    );
                }
                None => assert_eq!(step, QuietStep::Nothing, "{said:?}"),
            }
            assert_eq!(session.text(), "", "{said:?}");
            if let Some((route, text)) = delivered {
                assert_eq!(
                    session.poll_ready(ms(base, 2_600)),
                    Some(CaptureRequest {
                        route,
                        text: text.to_owned()
                    }),
                    "{said:?}"
                );
            }
        }

        // Speech restarts the quiet; a changed partial drops the candidate.
        let mut session = session();
        partial(&mut session, "hello paste that");
        quiet(&mut session, base, 2);
        assert!(!session.on_local_speech());
        assert_eq!(quiet(&mut session, base, 2), QuietStep::Nothing);
        assert_eq!(session.pending(), None);
        promoted(session.on_quiet_frame(ms(base, 160)));
        let mut session = self::session();
        partial(&mut session, "hello paste that");
        quiet(&mut session, base, 2);
        partial(&mut session, "hello paste that into the doc");
        assert_eq!(quiet(&mut session, base, 3), QuietStep::Nothing);
        assert_eq!(session.pending(), None);

        // Never mind acts at promotion and keeps what was dictated.
        let mut session = self::session();
        feed(&mut session, &["first"]);
        partial(&mut session, "second never mind");
        assert_eq!(
            quiet(&mut session, base, 3),
            QuietStep::Promoted(Promotion::NeverMind {
                dictated: Some("first second".to_owned())
            })
        );
        assert_eq!(session.text(), "");

        // Another ending cancels the armed one; a hold has no endings.
        let mut session = self::session();
        partial(&mut session, "hello submit");
        quiet(&mut session, base, 3);
        assert_eq!(
            partial(&mut session, "hello paste that"),
            PartialStep::Cancelled
        );
        let mut hold = CaptureSession::without_endings();
        partial(&mut hold, "hello submit");
        assert_eq!(quiet(&mut hold, base, 3), QuietStep::Nothing);
    }

    #[test]
    fn a_later_ending_replaces_the_earlier_one_and_restarts_the_pause() {
        let base = Instant::now();
        let mut session = session();
        session
            .on_final("hello submit", ms(base, 10_000), false)
            .unwrap();
        session
            .on_final("more words do that", ms(base, 11_000), false)
            .unwrap();
        assert_eq!(session.poll_ready(ms(base, 13_499)), None);
        assert_eq!(
            session.poll_ready(ms(base, 13_500)),
            Some(CaptureRequest {
                route: CaptureRoute::Paste,
                text: "hello submit more words do that".to_owned()
            })
        );
    }

    #[test]
    fn a_final_that_leaves_the_ending_unchanged_keeps_its_pause() {
        let base = Instant::now();
        let mut session = session();
        session.on_final("Keep this submit", base, false).unwrap();
        let step = session.on_final("...", ms(base, 1_000), true).unwrap();
        assert_eq!(armed_parts(&step), armed(CaptureRoute::Submit, "Keep this"));
        assert_eq!(
            session.poll_ready(ms(base, 2_500)),
            Some(CaptureRequest {
                route: CaptureRoute::Submit,
                text: "Keep this".to_owned()
            })
        );
    }

    #[test]
    fn dictation_after_an_ending_cancels_it_and_stays_in_the_capture() {
        let base = Instant::now();
        let mut session = session();
        session.on_final("hello submit", base, false).unwrap();
        assert_eq!(
            session.on_final("more words", base, false),
            Ok(FinalStep::Continue {
                cancelled_pending: true
            })
        );
        assert_eq!(session.pending(), None);
        assert_eq!(session.text(), "hello submit more words");
    }

    #[test]
    fn artifact_finals_neither_cancel_nor_restart_an_armed_ending() {
        let base = Instant::now();
        for artifact in ["[noise] uh", "(breathing)", "<|nospeech|>", "um...", "   "] {
            let mut session = session();
            session
                .on_final("hello submit", ms(base, 10_000), false)
                .unwrap();
            assert_eq!(
                session.on_final(artifact, ms(base, 11_000), false),
                Ok(FinalStep::Continue {
                    cancelled_pending: false
                }),
                "{artifact}"
            );
            assert_eq!(session.poll_ready(ms(base, 12_499)), None, "{artifact}");
            assert_eq!(
                session
                    .poll_ready(ms(base, 12_500))
                    .map(|request| request.text),
                Some("hello".to_owned()),
                "{artifact}"
            );
        }
    }

    #[test]
    fn punctuation_alone_is_not_words_and_cannot_cancel_an_armed_ending() {
        let base = Instant::now();
        for noise in [".", "...", " ? ", ",", "!?", "\n"] {
            assert!(!has_words(noise), "{noise:?}");
            let mut session = session();
            session
                .on_final("hello submit", ms(base, 10_000), false)
                .unwrap();
            assert_eq!(
                partial(&mut session, noise),
                PartialStep::Unchanged,
                "{noise:?}"
            );
            assert_eq!(
                session
                    .poll_ready(ms(base, 12_500))
                    .map(|request| request.text),
                Some("hello".to_owned()),
                "{noise:?}"
            );
        }
        assert!(has_words("a."));
    }

    #[test]
    fn an_artifact_final_does_not_revive_a_cancelled_ending_or_whole_text_task() {
        let base = Instant::now();
        let mut session = session();
        session
            .on_final("hello submit", ms(base, 10_000), false)
            .unwrap();
        assert_eq!(partial(&mut session, "more"), PartialStep::Cancelled);
        session
            .on_final("[noise]", ms(base, 11_000), false)
            .unwrap();
        assert_eq!(session.pending(), None);
        assert_eq!(session.poll_ready(ms(base, 20_000)), None);
        assert_eq!(session.text(), "hello submit");
        let scripts = crate::config::DesktopConfig::from_json_str("{}")
            .unwrap()
            .scripts;
        let mut task_session =
            CaptureSession::new(Endings::default(), EndingPauses::default(), scripts);
        let now = Instant::now();
        let armed_task = task_session
            .on_final("open google.com", now, false)
            .unwrap();
        assert!(
            matches!(&armed_task, FinalStep::Armed(pending) if pending.without_ending),
            "{armed_task:?}"
        );
        assert_eq!(
            partial(&mut task_session, "and also"),
            PartialStep::Cancelled
        );
        assert_eq!(task_session.pending(), None);
        task_session.on_final("[noise]", now, false).unwrap();
        assert_eq!(task_session.pending(), None);
    }

    #[test]
    fn endings_span_final_boundaries_and_inserted_punctuation() {
        for (finals, expected) in [
            (
                ["Keep this paste.", "that!"],
                Some(armed(CaptureRoute::Paste, "Keep this")),
            ),
            (
                ["Keep this finish", "dictation."],
                Some(armed(CaptureRoute::Paste, "Keep this")),
            ),
            (
                ["Keep this do", "that."],
                Some(armed(CaptureRoute::Task, "Keep this")),
            ),
            (
                ["Keep this", "submit."],
                Some(armed(CaptureRoute::Submit, "Keep this")),
            ),
            (["Keep this never.", "mind"], None),
            (
                ["Keep this", ". Paste that"],
                Some(armed(CaptureRoute::Paste, "Keep this.")),
            ),
            (
                ["Keep this", "? submit"],
                Some(armed(CaptureRoute::Submit, "Keep this?")),
            ),
        ] {
            let mut session = session();
            let step = feed(&mut session, &finals);
            match expected {
                Some(expected) => assert_eq!(armed_parts(&step), expected, "{finals:?}"),
                None => assert!(matches!(step, FinalStep::Cancelled { .. }), "{finals:?}"),
            }
        }
        for (finals, text) in [
            (
                vec!["First part", ". Second part"],
                "First part. Second part",
            ),
            (vec!["First part", "?! next"], "First part?! next"),
            (vec![". Alone"], "Alone"),
            (vec!["Use", ".NET"], "Use .NET"),
        ] {
            let mut session = session();
            feed(&mut session, &finals);
            assert_eq!(session.text(), text, "{finals:?}");
        }
    }

    #[test]
    fn endings_tolerate_up_to_two_trailing_artifacts() {
        for (ending, route) in [
            ("paste that", CaptureRoute::Paste),
            ("submit", CaptureRoute::Submit),
            ("do that", CaptureRoute::Task),
        ] {
            for tail in [
                "...",
                " [noise]",
                " (breathing)",
                " <|nospeech|>",
                " uh",
                ", um... [MUSIC]",
            ] {
                let mut session = session();
                let step = feed(&mut session, &[&format!("Keep this {ending}{tail}")]);
                assert_eq!(
                    armed_parts(&step),
                    armed(route, "Keep this"),
                    "{ending}{tail}"
                );
            }
        }
    }

    #[test]
    fn near_matches_stay_literal_dictation() {
        for text in [
            "taste that.",
            "finish dictation later",
            "Please paste that into the document",
            "submitter",
            "submit um okay",
            "submit um uh hmm",
        ] {
            let mut session = session();
            assert_eq!(
                feed(&mut session, &[text]),
                FinalStep::Continue {
                    cancelled_pending: false
                },
                "{text}"
            );
            assert_eq!(session.text(), text);
        }
    }

    #[test]
    fn configured_endings_match_whole_phrases_longest_first() {
        let custom = endings(&[
            ("  Send   THIS ", Ending::Submit),
            ("so send this", Ending::Paste),
            ("paste", Ending::Paste),
            ("write it", Ending::Write),
            ("do it", Ending::Task),
            ("scratch", Ending::Scratch),
            ("cancel", Ending::Cancel),
        ])
        .unwrap();
        let mut session = CaptureSession::new(custom, EndingPauses::default(), Vec::new());
        let now = Instant::now();
        for literal in ["Resend this", "A literal send this inside the sentence"] {
            assert_eq!(
                session.on_final(literal, now, false),
                Ok(FinalStep::Continue {
                    cancelled_pending: false
                })
            );
        }
        let step = session
            .on_final("Final words SEND THIS.", now, false)
            .unwrap();
        assert_eq!(
            armed_parts(&step),
            armed(
                CaptureRoute::Submit,
                "Resend this A literal send this inside the sentence Final words"
            )
        );
        let step = session.on_final("ok so send this", now, false).unwrap();
        assert_eq!(armed_parts(&step).0, CaptureRoute::Paste);
    }

    #[test]
    fn scratch_discards_the_latest_piece_and_never_mind_discards_everything() {
        for (finals, expected) in [
            (vec!["scratch that"], "First"),
            (vec!["scratch.", "that"], "First"),
            (vec!["Discard this scratch", "that"], "First Second"),
            (vec!["Discard this scratch that"], "First Second"),
        ] {
            let mut session = session();
            feed(&mut session, &["First", "Second"]);
            assert_eq!(
                feed(&mut session, &finals),
                FinalStep::Continue {
                    cancelled_pending: false
                },
                "{finals:?}"
            );
            assert_eq!(session.text(), expected, "{finals:?}");
        }
        let mut session = session();
        feed(&mut session, &["Keep the first thought."]);
        feed(&mut session, &["Throw this away scratch that."]);
        assert_eq!(session.text(), "Keep the first thought.");
        assert!(session.scratched());
        feed(&mut session, &["Second thought."]);
        feed(&mut session, &["scratch that"]);
        assert_eq!(session.text(), "Keep the first thought.");
        assert_eq!(
            feed(&mut session, &["never mind"]),
            cancelled("Keep the first thought.")
        );
        assert_eq!(session.text(), "");
    }

    #[test]
    fn scratch_after_an_armed_ending_removes_its_piece_and_cancels_it() {
        let mut session = session();
        feed(&mut session, &["first piece"]);
        feed(&mut session, &["second submit"]);
        assert_eq!(partial(&mut session, "more"), PartialStep::Cancelled);
        feed(&mut session, &["scratch that"]);
        assert_eq!(session.text(), "first piece");

        feed(&mut session, &["third submit"]);
        assert_eq!(
            feed(&mut session, &["scratch that"]),
            FinalStep::Continue {
                cancelled_pending: true
            }
        );
        assert_eq!(session.pending(), None);
        assert_eq!(session.text(), "first piece");
    }

    #[test]
    fn a_session_without_endings_keeps_every_ending_phrase_as_text() {
        for phrase in [
            "paste that",
            "finish dictation",
            "submit",
            "do that",
            "scratch that",
            "never mind",
        ] {
            let mut session = CaptureSession::without_endings();
            let said = format!("fix the bug {phrase}");
            assert_eq!(
                session.on_final(&said, Instant::now(), false),
                Ok(FinalStep::Continue {
                    cancelled_pending: false
                }),
                "{phrase}"
            );
            assert_eq!(session.text(), said, "{phrase}");
            assert_eq!(session.pending(), None, "{phrase}");
            assert!(!session.scratched(), "{phrase}");
            assert_eq!(
                session.poll_ready(Instant::now() + Duration::from_secs(100)),
                None,
                "{phrase}"
            );
        }
    }

    #[test]
    fn never_mind_discards_the_capture_and_any_armed_ending() {
        for spoken in ["never mind", "Never mind."] {
            let mut session = session();
            feed(&mut session, &["Draft words", "hello submit"]);
            assert_eq!(
                feed(&mut session, &[spoken]),
                cancelled("Draft words hello submit"),
                "{spoken}"
            );
            assert_eq!(session.pending(), None);
            assert_eq!(session.text(), "");
        }
    }

    #[test]
    fn a_capture_accepts_exactly_the_limit_and_refuses_one_character_more() {
        let x = |count: usize| "x".repeat(count);
        let cases: Vec<(usize, String, bool)> = vec![
            (19_990, x(9), false),
            (19_990, x(10), true),
            (0, "é".repeat(20_000), false),
            (0, "é".repeat(20_001), true),
            // The ending phrase does not count toward the limit.
            (19_990, "paste that".to_owned(), false),
            (19_990, "y".repeat(9) + " paste that", false),
            (19_990, "y".repeat(10) + " paste that", true),
        ];
        for (existing, next, refused) in cases {
            let mut session = session();
            if existing > 0 {
                feed(&mut session, &[&x(existing)]);
            }
            let result = session.on_final(&next, Instant::now(), false);
            if refused {
                assert_eq!(result, Err(CaptureFullError), "{existing} + {}", next.len());
                assert_eq!(session.text().chars().count(), existing);
                assert_eq!(session.pending(), None);
            } else {
                assert!(result.is_ok(), "{existing} + {}", next.len());
            }
        }
    }

    #[test]
    fn a_full_capture_can_still_deliver_what_it_holds() {
        let mut session = session();
        feed(&mut session, &[&"x".repeat(19_990)]);
        assert_eq!(
            session.on_final(&"y".repeat(20), Instant::now(), false),
            Err(CaptureFullError)
        );
        let step = feed(&mut session, &["paste that"]);
        assert_eq!(
            armed_parts(&step),
            armed(CaptureRoute::Paste, &"x".repeat(19_990))
        );
    }

    #[test]
    fn endings_reject_empty_duplicate_and_incomplete_sets() {
        let complete = [
            ("paste", Ending::Paste),
            ("write", Ending::Write),
            ("send", Ending::Submit),
            ("do it", Ending::Task),
            ("scratch", Ending::Scratch),
            ("cancel", Ending::Cancel),
        ];
        let with = |extra: (&'static str, Ending)| {
            let mut entries = complete.to_vec();
            entries.push(extra);
            endings(&entries)
        };
        assert!(endings(&complete).is_ok());
        assert_eq!(with(("   ", Ending::Paste)), Err(EndingsError::Empty));
        assert_eq!(with(("Do  IT", Ending::Task)), Err(EndingsError::Duplicate));
        assert_eq!(endings(&complete[..5]), Err(EndingsError::Incomplete));
        let without_write: Vec<_> = complete
            .iter()
            .copied()
            .filter(|(_, ending)| *ending != Ending::Write)
            .collect();
        let mut filled = without_write.clone();
        filled.push(("write that out", Ending::Write));
        assert_eq!(endings(&without_write), endings(&filled));
        let mut taken = without_write.clone();
        taken.push(("write that out", Ending::Paste));
        assert_eq!(endings(&taken), Err(EndingsError::Incomplete));
        assert_eq!(Endings::default(), endings(&DEFAULT_ENDINGS).unwrap());
    }

    #[test]
    fn each_ending_has_its_own_pause_from_zero_to_five_seconds() {
        let ms = |paste, submit, task| Ok([paste, submit, task].map(Duration::from_millis));
        for (json, expected) in [
            ("{}", ms(700, 2500, 2500)),
            (
                r#"{"paste": 0, "submit": 5, "task": 1.5}"#,
                ms(0, 5000, 1500),
            ),
            (r#"{"submit": 0.7}"#, ms(700, 700, 2500)),
            (
                r#"{"paste": -0.001}"#,
                Err("The paste pause must be a number of seconds from 0 to 5."),
            ),
            (r#"{"submit": 5.001}"#, Err("submit pause must be")),
            (r#"{"task": 6}"#, Err("task pause must be")),
            (r#"{"paste": "0.7"}"#, Err("invalid type")),
            (r#"{"task": null, "paste": true}"#, Err("invalid type")),
            ("2.5", Err("invalid type")),
            (r#"{"scratch": 1}"#, Err("unknown field `scratch`")),
        ] {
            let result = serde_json::from_str::<EndingPauses>(json);
            match (result, expected) {
                (Ok(pauses), Ok(expected)) => {
                    assert_eq!(
                        pauses.get(CaptureRoute::Write),
                        pauses.get(CaptureRoute::Paste),
                        "{json}: writing waits as long as a paste"
                    );
                    assert_eq!(
                        [
                            CaptureRoute::Paste,
                            CaptureRoute::Submit,
                            CaptureRoute::Task
                        ]
                        .map(|route| pauses.get(route)),
                        expected,
                        "{json}"
                    );
                }
                (Err(error), Err(expected)) => {
                    assert!(error.to_string().contains(expected), "{json}: {error}");
                }
                (result, expected) => panic!("{json}: {result:?} vs {expected:?}"),
            }
        }
    }

    #[test]
    fn the_capture_limits_have_their_own_ranges() {
        let secs = |idle, max| Ok([idle, max].map(Duration::from_secs));
        for (json, expected) in [
            ("{}", secs(60, 300)),
            (r#"{"idle": 10, "max": 3600}"#, secs(10, 3600)),
            (r#"{"idle": 600, "max": 60}"#, secs(600, 60)),
            (r#"{"idle": 90}"#, secs(90, 300)),
            (r#"{"max": 900}"#, secs(60, 900)),
            (
                r#"{"idle": 9}"#,
                Err("The idle limit must be a whole number of seconds from 10 to 600."),
            ),
            (r#"{"idle": 601}"#, Err("idle limit must be")),
            (
                r#"{"max": 59}"#,
                Err("The max limit must be a whole number of seconds from 60 to 3600."),
            ),
            (r#"{"max": 3601}"#, Err("max limit must be")),
            (r#"{"idle": "60"}"#, Err("invalid type")),
            (r#"{"max": 60.5}"#, Err("invalid type")),
            (r#"{"idle": -1}"#, Err("invalid value")),
            ("60", Err("invalid type")),
            (r#"{"min": 1}"#, Err("unknown field `min`")),
        ] {
            let result = serde_json::from_str::<CaptureLimits>(json);
            match (result, expected) {
                (Ok(limits), Ok(expected)) => {
                    assert_eq!([limits.idle(), limits.max()], expected, "{json}");
                }
                (Err(error), Err(expected)) => {
                    assert!(error.to_string().contains(expected), "{json}: {error}");
                }
                (result, expected) => panic!("{json}: {result:?} vs {expected:?}"),
            }
        }
    }
}
