//! How a capture ends or fails and why listening stops, with the plain notices the user reads.

use std::time::Duration;

use super::EndingListener;
#[cfg(doc)]
use super::EngineHandle;
use super::submit_preview::{ConfirmedSubmit, PreviewError};
use crate::audio::AudioError;
use crate::capture::{CaptureFullError, CaptureRequest, CaptureRoute};
use crate::recognizer::{RecognizerError, SpeechSource};
use crate::report::UserError;
use crate::wake::WakeError;
use crate::writing::WritingError;

/// Why a capture failed; `Display` is the plain notice for the user.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CaptureError {
    #[error(transparent)]
    Recognizer(#[from] RecognizerError),
    #[error(
        "{} was not ready after {}. Nothing was delivered. {}",
        speech.subject(),
        plain_duration(*waited),
        speech.fix()
    )]
    NotReady {
        waited: Duration,
        speech: SpeechSource,
    },
    #[error(
        "{} is still downloading ({percent}%). Nothing was delivered. Dictate again once it has finished.",
        speech.subject()
    )]
    ModelDownloading { speech: SpeechSource, percent: u8 },
    #[error(transparent)]
    Audio(#[from] AudioError),
    #[error("Microphone audio stopped. Nothing was delivered.")]
    MicStopped,
    #[error("{0} Nothing was pasted.")]
    Writing(WritingError),
    #[error("The key was released too quickly. Hold it longer and try again.")]
    HoldTooShort,
    #[error("No words were heard while the key was held. Nothing was pasted.")]
    NothingHeard,
    #[error("No words heard for {}.", plain_duration(*.0))]
    NoWords(Duration),
    #[error("{}", ending_notice(*idle, *listener))]
    NoEnding {
        idle: Duration,
        listener: EndingListener,
    },
    #[error("Stopped after {} of silence.", plain_duration(*.0))]
    HeldSilence(Duration),
    #[error("Capture stopped after {} without an ending.", plain_duration(*.0))]
    TooLong(Duration),
    #[error(transparent)]
    SubmitPreview(#[from] PreviewError),
    #[error(transparent)]
    Full(#[from] CaptureFullError),
}

impl UserError for CaptureError {
    fn headline(&self) -> String {
        match self {
            Self::Recognizer(error) => return error.headline(),
            Self::NotReady { speech, .. } if speech.is_on_device() => {
                "Speech model not ready — Settings"
            }
            Self::NotReady { .. } => "Speech server not ready — Settings",
            Self::ModelDownloading { .. } => "Speech model still downloading",
            Self::Audio(error) => return error.headline(),
            Self::Writing(error) => return error.headline(),
            Self::MicStopped => "Microphone stopped mid-capture",
            Self::HoldTooShort => "Key released too soon",
            Self::NothingHeard | Self::NoWords(_) => "No words heard",
            Self::NoEnding { .. } => "No ending heard",
            Self::HeldSilence(_) => "Stopped after silence",
            Self::TooLong(_) => "Capture too long — not delivered",
            Self::SubmitPreview(_) => "Submit needs review",
            Self::Full(_) => "Capture full — finish or cancel",
        }
        .to_owned()
    }

    fn kept_notice(&self) -> Option<String> {
        match self {
            Self::Audio(error) => error.kept_notice(),
            _ => None,
        }
    }
}

/// Whole minutes read as minutes, anything else as seconds.
fn plain_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    let (count, unit) = if seconds > 0 && seconds.is_multiple_of(60) {
        (seconds / 60, "minute")
    } else {
        (seconds, "second")
    };
    format!("{count} {unit}{}", if count == 1 { "" } else { "s" })
}

/// The ending timeout notice, with the cause and the fix when Parakeet is listening.
fn ending_notice(idle: Duration, listener: EndingListener) -> String {
    let notice = format!("Didn't hear an ending for {}.", plain_duration(idle));
    match listener {
        EndingListener::Other => notice,
        EndingListener::Parakeet => format!(
            "{notice} Parakeet may miss an English ending after other languages; add one in your language in Settings → Paste & actions → Ending phrases."
        ),
    }
}

impl CaptureOutcome {
    /// Whether the capture ended with nothing said, as after a slip on the key: nothing is
    /// delivered, so a key pressed since starts the next capture.
    #[must_use]
    pub fn heard_nothing(&self) -> bool {
        matches!(
            self,
            Self::Failed {
                error: CaptureError::HoldTooShort | CaptureError::NothingHeard,
                recoverable_text: None,
            }
        )
    }
}

impl CaptureError {
    /// A short name for the metrics, without any text.
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Recognizer(RecognizerError::Behind { .. }) => "cant_keep_up",
            Self::Recognizer(_) => "recognizer",
            Self::NotReady { .. } => "not_ready",
            Self::ModelDownloading { .. } => "model_downloading",
            Self::Audio(AudioError::ScreenLocked) => "screen_locked",
            Self::Audio(_) => "audio",
            Self::MicStopped => "mic_stopped",
            Self::Writing(_) => "writing",
            Self::HoldTooShort => "hold_too_short",
            Self::NothingHeard => "hold_empty",
            Self::NoWords(_) | Self::NoEnding { .. } => "no_ending",
            Self::HeldSilence(_) => "held_silence",
            Self::TooLong(_) => "too_long",
            Self::SubmitPreview(_) => "submit_preview",
            Self::Full(_) => "full",
        }
    }
}

/// How a capture ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureOutcome {
    /// The user ended the capture; nothing has been delivered yet.
    Accepted(CaptureRequest),
    /// The user saw the whole text and let it be sent.
    Submitted(ConfirmedSubmit),
    /// The user cancelled it, by voice or through [`EngineHandle::cancel`].
    Cancelled {
        /// What the user had dictated before cancelling; nothing was delivered.
        dictated: Option<String>,
    },
    Failed {
        error: CaptureError,
        /// What the user had dictated so far, for the caller to keep.
        recoverable_text: Option<String>,
    },
}

impl CaptureOutcome {
    /// How an accepted capture ends and its text; `None` for one that was cancelled or failed.
    #[must_use]
    pub fn accepted(&self) -> Option<(CaptureRoute, &str)> {
        match self {
            Self::Accepted(request) => Some((request.route, &request.text)),
            Self::Submitted(confirmed) => Some((CaptureRoute::Submit, confirmed.text())),
            Self::Cancelled { .. } | Self::Failed { .. } => None,
        }
    }

    /// A cancelled capture that had dictated `text`.
    pub(super) fn cancelled_with(text: String) -> Self {
        Self::Cancelled {
            dictated: (!text.is_empty()).then_some(text),
        }
    }

    /// The outcome once a screen lock, not the user, cancelled what was left of the capture.
    pub(super) fn stopped_by_lock(self) -> Self {
        match self {
            Self::Cancelled { dictated } => Self::Failed {
                error: AudioError::ScreenLocked.into(),
                recoverable_text: dictated,
            },
            outcome => outcome,
        }
    }

    /// The line kept of it with the capture's recorded text.
    pub(super) fn summary(&self) -> String {
        if let Some((route, text)) = self.accepted() {
            return format!("accepted ({}): {text}", route.name());
        }
        match self {
            Self::Failed { error, .. } => format!("failed: {error}"),
            _ => "cancelled".to_owned(),
        }
    }
}

/// Why listening stopped; `Display` is the plain notice for the user.
#[derive(Debug, thiserror::Error)]
pub enum ListenError {
    #[error(transparent)]
    Audio(#[from] AudioError),
    #[error(transparent)]
    Wake(#[from] WakeError),
}

impl UserError for ListenError {
    fn headline(&self) -> String {
        match self {
            Self::Audio(error) => error.headline(),
            Self::Wake(error) => error.headline(),
        }
    }
}
