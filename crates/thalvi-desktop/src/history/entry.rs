//! The recorded history entry, its on-disk form and how a capture becomes one.

use serde::{Deserialize, Serialize};

use crate::capture::CaptureRoute;
use crate::delivery::Finished;
use crate::engine::CaptureOutcome;
use crate::metrics::Dictation;

/// How a recorded capture ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    /// The text reached its destination.
    Accepted,
    Cancelled,
    /// The capture failed, or accepted text could not be delivered.
    Failed,
}

/// One recorded capture, as it is stored and shown.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// Unique and increasing; names the entry to delete.
    pub id: u64,
    pub timestamp_ms: u64,
    /// What was transcribed. Never audio.
    pub text: String,
    /// The window the capture was bound to, when there was one.
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<CaptureRoute>,
    pub outcome: Outcome,
    /// How a dictation cleanup ended, `cleaned` or `raw: <reason>`; absent when none ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<String>,
    /// The user's cleanup of the pasted span, kept beside what was heard; absent when none arrived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corrected: Option<String>,
    /// Whether the speech server cut the transcript short at its length limit.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub length_stop: bool,
    /// The capture it came from, which names its recordings and its draft; absent in entries
    /// written before it was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dictation: Option<Dictation>,
}

/// How an entry is written to disk: the fields older builds know, with the cut-short mark
/// carried in `cleanup` so a rollback can still open and append to the file. A file written
/// by an earlier version of this change with a `length_stop` key still loads.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredEntry {
    id: u64,
    timestamp_ms: u64,
    text: String,
    target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    route: Option<CaptureRoute>,
    outcome: Outcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cleanup: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    corrected: Option<String>,
    #[serde(default, skip_serializing)]
    length_stop: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dictation: Option<Dictation>,
}

const CUT_SHORT: &str = "cut short";
const CUT_SHORT_SUFFIX: &str = "; cut short";

fn stored_cleanup(cleanup: Option<String>, length_stop: bool) -> Option<String> {
    if !length_stop {
        return cleanup;
    }
    Some(match cleanup {
        Some(cleanup) => format!("{cleanup}{CUT_SHORT_SUFFIX}"),
        None => CUT_SHORT.to_owned(),
    })
}

fn loaded_cleanup(cleanup: Option<String>) -> (Option<String>, bool) {
    match cleanup {
        Some(cleanup) if cleanup == CUT_SHORT => (None, true),
        Some(cleanup) => match cleanup.strip_suffix(CUT_SHORT_SUFFIX) {
            Some(cleanup) => (Some(cleanup.to_owned()), true),
            None => (Some(cleanup), false),
        },
        None => (None, false),
    }
}

impl From<Entry> for StoredEntry {
    fn from(entry: Entry) -> Self {
        Self {
            id: entry.id,
            timestamp_ms: entry.timestamp_ms,
            text: entry.text,
            target: entry.target,
            route: entry.route,
            outcome: entry.outcome,
            cleanup: stored_cleanup(entry.cleanup, entry.length_stop),
            corrected: entry.corrected,
            length_stop: None,
            dictation: entry.dictation,
        }
    }
}

impl From<StoredEntry> for Entry {
    fn from(entry: StoredEntry) -> Self {
        let prior_length_stop = entry.length_stop.unwrap_or(false);
        let (cleanup, marked) = loaded_cleanup(entry.cleanup);
        Self {
            id: entry.id,
            timestamp_ms: entry.timestamp_ms,
            text: entry.text,
            target: entry.target,
            route: entry.route,
            outcome: entry.outcome,
            cleanup,
            corrected: entry.corrected,
            length_stop: marked || prior_length_stop,
            dictation: entry.dictation,
        }
    }
}

/// A finished capture to record; the store adds the id and the time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capture {
    pub text: String,
    pub target: Option<String>,
    pub route: Option<CaptureRoute>,
    pub outcome: Outcome,
    /// How a dictation cleanup ended; `None` when none ran.
    pub cleanup: Option<String>,
    pub dictation: Option<Dictation>,
    pub length_stop: bool,
}

impl Capture {
    /// The capture that `outcome` and its delivery came to, bound to `window`. `None` when no
    /// text was heard, so there is nothing to keep.
    #[must_use]
    pub fn of(
        outcome: &CaptureOutcome,
        finished: Option<&Finished>,
        window: Option<String>,
    ) -> Option<Self> {
        let (text, outcome, target) = match outcome {
            CaptureOutcome::Accepted(request) => {
                let outcome = if finished.is_some_and(|finished| finished.delivered) {
                    Outcome::Accepted
                } else {
                    Outcome::Failed
                };
                let target = if request.route == CaptureRoute::Task {
                    finished.and_then(|finished| finished.task_target.clone())
                } else {
                    window
                };
                (request.text.clone(), outcome, target)
            }
            CaptureOutcome::Cancelled { dictated } => {
                (dictated.clone()?, Outcome::Cancelled, window)
            }
            CaptureOutcome::Failed {
                recoverable_text, ..
            } => (recoverable_text.clone()?, Outcome::Failed, window),
        };
        (!text.trim().is_empty()).then_some(Self {
            text,
            target,
            route: None,
            outcome,
            cleanup: None,
            dictation: None,
            length_stop: false,
        })
    }
}
