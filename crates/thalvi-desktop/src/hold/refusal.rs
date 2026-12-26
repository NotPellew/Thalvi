//! Why a press of a key started nothing, in words for the user.

use super::KeyMode;
use crate::metrics::{Event, Recorder};

/// Why a press of the hold key started nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Paused,
    MicrophoneClosed,
    Delivering,
    /// A dictation by wake word was already running.
    Capturing,
    /// The key came up before anyone looked: the press was over before it could start anything.
    TooQuick,
    /// A Stop key was pressed while nothing was being dictated.
    NothingToStop,
    /// The paste-last key was pressed with no dictation to paste.
    NothingToPaste,
}

impl Refusal {
    /// How the metrics name it.
    #[must_use]
    pub fn reason(self) -> &'static str {
        match self {
            Self::Paused => "paused",
            Self::MicrophoneClosed => "microphone_closed",
            Self::Delivering => "delivering",
            Self::Capturing => "capturing",
            Self::TooQuick => "too_quick",
            Self::NothingToStop => "nothing_to_stop",
            Self::NothingToPaste => "nothing_to_paste",
        }
    }

    /// Says in plain words what happened.
    #[must_use]
    pub fn notice(self) -> &'static str {
        match self {
            Self::Paused => {
                "Thalvi is paused, so pressing the key started nothing. Resume listening first."
            }
            Self::MicrophoneClosed => {
                "The microphone is not open, so pressing the key started nothing."
            }
            Self::Delivering => {
                "Thalvi is still delivering the last dictation, so pressing the key started nothing."
            }
            Self::Capturing => {
                "A dictation is already running, so pressing the key started nothing."
            }
            Self::TooQuick => {
                "The key was pressed and released too quickly, so pressing it started nothing."
            }
            Self::NothingToStop => {
                "A stop key was pressed while nothing was being dictated, so nothing was pasted."
            }
            Self::NothingToPaste => "No dictation to paste yet.",
        }
    }

    /// `notice` as one short line for the overlay.
    #[must_use]
    pub fn headline(self) -> &'static str {
        match self {
            Self::Paused => "Paused — key ignored",
            Self::MicrophoneClosed => "Microphone closed — key ignored",
            Self::Delivering => "Delivering — key ignored",
            Self::Capturing => "Dictating — key ignored",
            Self::TooQuick => "Key released too quickly",
            Self::NothingToStop => "Nothing to stop — key ignored",
            Self::NothingToPaste => "No dictation to paste yet",
        }
    }

    /// Records `count` presses refused for this reason.
    pub fn record(self, recorder: &Recorder, count: u64, mode: Option<KeyMode>) {
        let mut fields = serde_json::json!({"reason": self.reason(), "count": count});
        if let Some(mode) = mode {
            fields["mode"] = serde_json::json!(mode);
        }
        recorder.metric(Event::HoldStart, "refused", None, fields);
    }
}
