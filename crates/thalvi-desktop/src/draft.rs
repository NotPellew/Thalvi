//! The last dictation, kept in memory so the user can fix it before copying it.

use std::fmt::Display;
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::Serialize;

use crate::capture::CaptureRoute;
use crate::delivery::{Bound, Finished};
use crate::engine::CaptureOutcome;
use crate::history::{Capture, Outcome};
use crate::metrics::Dictation;

/// What the last delivery of the draft's text came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DraftOutcome {
    Delivered,
    /// The user cancelled; nothing was pasted.
    Cancelled,
    Failed,
    /// It is not known whether the paste reached the window.
    MaybePartial,
}

/// There is no draft to edit. Shown to the user as written.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("There is no dictation to work on.")]
pub struct NoDraft;

/// A draft as the UI shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftView {
    /// Changes whenever a different dictation becomes the draft, so the UI knows to reload the text.
    pub id: u64,
    pub original: String,
    /// The text as the user edited it; this is what Copy uses.
    pub text: String,
    /// The window the dictation was meant for, when one was bound.
    pub target: Option<String>,
    pub outcome: DraftOutcome,
    /// A newer dictation ended while this one had edits; deleting this one shows it.
    pub newer_waiting: bool,
    /// The words as recognized, when a cleanup pasted something else; absent when they are `original`.
    pub raw: Option<String>,
    /// The user's cleanup of the pasted span; Copy uses it when there are no edits of their own.
    pub corrected: Option<String>,
}

/// One dictation: what was heard, the user's edits and where it was meant to go.
#[derive(Clone, Debug)]
pub struct Draft {
    id: u64,
    original: String,
    text: String,
    target: Option<String>,
    outcome: DraftOutcome,
    /// The words as recognized, when they differ from what was pasted.
    raw: Option<String>,
    corrected: Option<String>,
    /// The capture it came from, which names its history entry and its recordings.
    dictation: Option<Dictation>,
    /// Whether the user edited this draft; a reverted edit frees it for a newer dictation.
    edited: bool,
}

impl Draft {
    /// The draft a finished capture leaves, bound to the window it started in. `None` when no
    /// text was heard, and for tasks, whose text is a command rather than something to paste.
    /// Keeps `raw` (the words as recognized) when a cleanup pasted something else, so a bad
    /// cleanup can be recovered.
    #[must_use]
    pub fn with_raw<T: Display>(
        outcome: &CaptureOutcome,
        finished: Option<&Finished>,
        bound: &Bound<T>,
        raw: Option<String>,
        dictation: Option<Dictation>,
    ) -> Option<Self> {
        if matches!(outcome, CaptureOutcome::Accepted(request) if matches!(request.route, CaptureRoute::Task | CaptureRoute::Control))
        {
            return None;
        }
        let capture = Capture::of(outcome, finished, bound.window())?;
        let outcome = match capture.outcome {
            Outcome::Accepted => DraftOutcome::Delivered,
            Outcome::Cancelled => DraftOutcome::Cancelled,
            Outcome::Failed if finished.is_some_and(|finished| finished.maybe_partial) => {
                DraftOutcome::MaybePartial
            }
            Outcome::Failed => DraftOutcome::Failed,
        };
        // Equal words are the pasted text itself, so the draft keeps them once.
        let raw = raw.filter(|raw| raw != &capture.text);
        Some(Self {
            id: 0,
            original: capture.text.clone(),
            text: capture.text,
            target: capture.target,
            outcome,
            raw,
            corrected: None,
            dictation,
            edited: false,
        })
    }

    /// What Copy gives: the user's edits, else the cleanup of the pasted span, else the text.
    fn copied(&self) -> &str {
        match &self.corrected {
            Some(corrected) if !self.edited => corrected,
            _ => &self.text,
        }
    }
}

#[derive(Default)]
struct Slot {
    current: Option<Draft>,
    /// The latest dictation that ended while `current` was edited.
    newer: Option<Draft>,
    last_id: u64,
}

/// The one last draft, shared between the engine that offers new dictations and the commands that
/// edit it.
#[derive(Default)]
pub struct Drafts {
    slot: Mutex<Slot>,
}

impl Drafts {
    fn slot(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes `draft` the last dictation, unless the current one was edited: then it waits until
    /// the user deletes the current one.
    pub fn offer(&self, mut draft: Draft) -> u64 {
        let mut slot = self.slot();
        slot.last_id += 1;
        draft.id = slot.last_id;
        if slot.current.as_ref().is_some_and(|current| current.edited) {
            slot.newer = Some(draft);
        } else {
            slot.current = Some(draft);
            slot.newer = None;
        }
        slot.last_id
    }

    /// Sets the user's cleanup on the draft a watch was started for.
    pub fn set_corrected(&self, id: u64, corrected: String) {
        let mut slot = self.slot();
        if let Some(draft) = slot.current.as_mut().filter(|draft| draft.id == id) {
            draft.corrected = Some(corrected);
        } else if let Some(draft) = slot.newer.as_mut().filter(|draft| draft.id == id) {
            draft.corrected = Some(corrected);
        }
    }

    #[must_use]
    pub fn view(&self) -> Option<DraftView> {
        let slot = self.slot();
        slot.current.as_ref().map(|draft| DraftView {
            id: draft.id,
            original: draft.original.clone(),
            text: draft.copied().to_owned(),
            target: draft.target.clone(),
            outcome: draft.outcome,
            newer_waiting: slot.newer.is_some(),
            raw: draft.raw.clone(),
            corrected: draft.corrected.clone(),
        })
    }

    /// Stores the edited `text`; nothing is recognized, copied or sent.
    ///
    /// # Errors
    /// [`NoDraft`] when there is no draft.
    pub fn edit(&self, text: String) -> Result<(), NoDraft> {
        self.slot()
            .current
            .as_mut()
            .map(|draft| {
                draft.edited = text != draft.original;
                draft.text = text;
            })
            .ok_or(NoDraft)
    }

    /// What the paste-last key pastes: the newest dictation as Copy gives it, even one waiting
    /// behind an edited draft; `None` when it was cancelled or is blank.
    #[must_use]
    pub fn to_paste(&self) -> Option<String> {
        let slot = self.slot();
        let draft = slot.newer.as_ref().or(slot.current.as_ref())?;
        let text = draft.copied();
        (draft.outcome != DraftOutcome::Cancelled && !text.trim().is_empty())
            .then(|| text.to_owned())
    }

    /// The capture draft `id` came from.
    pub(crate) fn dictation(&self, id: u64) -> Option<Dictation> {
        let slot = self.slot();
        let mut drafts = slot.current.iter().chain(&slot.newer);
        drafts.find(|draft| draft.id == id)?.dictation.clone()
    }

    /// The draft `dictation` left, shown or waiting.
    pub(crate) fn of(&self, dictation: &Dictation) -> Option<u64> {
        let slot = self.slot();
        let mut drafts = slot.current.iter().chain(&slot.newer);
        drafts
            .find(|draft| draft.dictation.as_ref() == Some(dictation))
            .map(|draft| draft.id)
    }

    /// Drops draft `id`; a newer dictation that waited behind it takes its place.
    pub(crate) fn discard(&self, id: u64) {
        let mut slot = self.slot();
        if slot.current.as_ref().is_some_and(|draft| draft.id == id) {
            slot.current = slot.newer.take();
        } else {
            slot.newer.take_if(|draft| draft.id == id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::CaptureRequest;
    use crate::config::DesktopConfig;
    use crate::delivery::{Delivery, fakes::FakeHost};
    use crate::engine::CaptureError;
    use crate::host::HostError;
    use crate::metrics::Recorder;

    fn outcome_text(outcome: &CaptureOutcome) -> Option<&str> {
        match outcome {
            CaptureOutcome::Accepted(request) => Some(&request.text),
            _ => None,
        }
    }

    fn paste_outcome(text: &str) -> CaptureOutcome {
        CaptureOutcome::Accepted(CaptureRequest {
            route: CaptureRoute::Paste,
            text: text.to_owned(),
        })
    }

    fn cancelled(text: &str) -> CaptureOutcome {
        CaptureOutcome::Cancelled {
            dictated: Some(text.to_owned()),
        }
    }

    /// The draft a capture that ended with `outcome` leaves on `host`, after its delivery.
    async fn left_by(
        host: FakeHost,
        outcome: &CaptureOutcome,
    ) -> (Option<Draft>, Delivery<FakeHost>) {
        let delivery = Delivery::new(host);
        let config = DesktopConfig::from_json_str("{}").unwrap();
        let bound = delivery.bind(&Recorder::disabled()).await;
        let finished = delivery
            .finish(outcome, &bound, &config, &Recorder::disabled())
            .await;
        let raw = (outcome_text(outcome) == Some("Ship it on Friday."))
            .then(|| "I think we should ship it on Friday".to_owned());
        (
            Draft::with_raw(outcome, finished.as_ref(), &bound, raw, None),
            delivery,
        )
    }

    async fn offered(host: FakeHost, outcome: &CaptureOutcome) -> (Drafts, Delivery<FakeHost>) {
        let (draft, delivery) = left_by(host, outcome).await;
        let drafts = Drafts::default();
        if let Some(draft) = draft {
            drafts.offer(draft);
        }
        (drafts, delivery)
    }

    async fn newer(text: &str) -> Draft {
        left_by(FakeHost::default(), &cancelled(text))
            .await
            .0
            .unwrap()
    }

    #[tokio::test]
    async fn each_way_a_capture_ends_leaves_a_draft_with_the_outcome_observed() {
        let failed = |text: Option<&str>| CaptureOutcome::Failed {
            error: CaptureError::MicStopped,
            recoverable_text: text.map(str::to_owned),
        };
        let deliver_fails = |error| FakeHost::default().failing("deliver", error);
        for (label, host, outcome, expected) in [
            (
                "delivered",
                FakeHost::default(),
                paste_outcome("hello"),
                Some(DraftOutcome::Delivered),
            ),
            (
                "paste refused",
                deliver_fails(HostError::NothingTyped("Gone.".to_owned())),
                paste_outcome("hello"),
                Some(DraftOutcome::Failed),
            ),
            (
                "paste may or may not have happened",
                deliver_fails(HostError::MaybePartial("Partway.".to_owned())),
                paste_outcome("hello"),
                Some(DraftOutcome::MaybePartial),
            ),
            (
                "capture failed with text",
                FakeHost::default(),
                failed(Some("hello")),
                Some(DraftOutcome::Failed),
            ),
            (
                "cancelled with text",
                FakeHost::default(),
                cancelled("hello"),
                Some(DraftOutcome::Cancelled),
            ),
            (
                "cancelled without text",
                FakeHost::default(),
                CaptureOutcome::Cancelled { dictated: None },
                None,
            ),
            (
                "failed without text",
                FakeHost::default(),
                failed(None),
                None,
            ),
            ("blank text", FakeHost::default(), paste_outcome("  "), None),
            (
                "cleaned text keeps the raw words",
                FakeHost::default(),
                paste_outcome("Ship it on Friday."),
                Some(DraftOutcome::Delivered),
            ),
            (
                "a task",
                FakeHost::default(),
                CaptureOutcome::Accepted(CaptureRequest {
                    route: CaptureRoute::Task,
                    text: "switch to editor".to_owned(),
                }),
                None,
            ),
        ] {
            let view = offered(host, &outcome).await.0.view();
            assert_eq!(view.as_ref().map(|view| view.outcome), expected, "{label}");
            if let Some(view) = view {
                let heard = if label == "cleaned text keeps the raw words" {
                    "Ship it on Friday."
                } else {
                    "hello"
                };
                assert_eq!(
                    (
                        view.original.as_str(),
                        view.text.as_str(),
                        view.target.as_deref()
                    ),
                    (heard, heard, Some("the editor")),
                    "{label}"
                );
                let raw = (label == "cleaned text keeps the raw words")
                    .then_some("I think we should ship it on Friday");
                assert_eq!(view.raw.as_deref(), raw, "{label}");
            }
        }
    }

    #[tokio::test]
    async fn a_late_watch_sets_the_fix_the_draft_copies_unless_the_user_edited_it() {
        let drafts = Drafts::default();
        let draft = left_by(FakeHost::default(), &paste_outcome("cyber x2"))
            .await
            .0
            .expect("the pasted dictation has a draft");
        let id = drafts.offer(draft);
        let unfixed = serde_json::to_value(drafts.view().expect("the draft is shown")).unwrap();
        assert_eq!(unfixed.get("corrected"), Some(&serde_json::Value::Null));
        drafts.set_corrected(id, "Cybrex2".to_owned());
        let view = drafts.view().expect("the draft is still shown");
        assert_eq!(
            (
                view.original.as_str(),
                view.text.as_str(),
                view.corrected.as_deref()
            ),
            ("cyber x2", "Cybrex2", Some("Cybrex2"))
        );
        drafts.edit("my own fix".to_owned()).unwrap();
        assert_eq!(drafts.view().unwrap().text, "my own fix");
        drafts.edit("cyber x2".to_owned()).unwrap();
        assert_eq!(drafts.view().unwrap().text, "Cybrex2", "a reverted edit");
    }

    #[tokio::test]
    async fn editing_keeps_the_original_and_calls_nothing_and_discard_drops_the_draft() {
        let (drafts, delivery) = offered(FakeHost::default(), &cancelled("hello wrld")).await;
        let before = delivery.host().calls();
        drafts.edit("hello world".to_owned()).unwrap();
        let view = drafts.view().unwrap();
        assert_eq!(
            (view.original.as_str(), view.text.as_str(), view.outcome),
            ("hello wrld", "hello world", DraftOutcome::Cancelled)
        );
        assert_eq!(delivery.host().calls(), before);

        let (discarded, _) = offered(FakeHost::default(), &cancelled("hello")).await;
        discarded.discard(1);
        assert_eq!(discarded.view(), None);
        assert_eq!(discarded.edit("x".to_owned()), Err(NoDraft));
    }

    #[tokio::test]
    async fn the_paste_last_key_takes_the_newest_dictation_as_copied_unless_cancelled_or_blank() {
        let failed = CaptureOutcome::Failed {
            error: CaptureError::MicStopped,
            recoverable_text: Some("kept".to_owned()),
        };
        let refused =
            FakeHost::default().failing("deliver", HostError::NothingTyped("Gone.".to_owned()));
        for (label, host, outcome, edit, expected) in [
            (
                "delivered",
                FakeHost::default(),
                paste_outcome("hello"),
                None,
                Some("hello"),
            ),
            (
                "edited",
                FakeHost::default(),
                paste_outcome("helo"),
                Some("hello"),
                Some("hello"),
            ),
            (
                "edited to blank",
                FakeHost::default(),
                paste_outcome("hello"),
                Some("  "),
                None,
            ),
            (
                "paste refused",
                refused,
                paste_outcome("hello"),
                None,
                Some("hello"),
            ),
            (
                "capture failed",
                FakeHost::default(),
                failed,
                None,
                Some("kept"),
            ),
            (
                "cancelled",
                FakeHost::default(),
                cancelled("hello"),
                None,
                None,
            ),
        ] {
            let (drafts, _) = offered(host, &outcome).await;
            if let Some(edit) = edit {
                drafts.edit(edit.to_owned()).unwrap();
            }
            assert_eq!(drafts.to_paste().as_deref(), expected, "{label}");
        }
        assert_eq!(Drafts::default().to_paste(), None, "no dictation yet");

        let (drafts, _) = offered(FakeHost::default(), &paste_outcome("old")).await;
        drafts.edit("old fixed".to_owned()).unwrap();
        drafts.offer(
            left_by(FakeHost::default(), &paste_outcome("new"))
                .await
                .0
                .unwrap(),
        );
        assert_eq!(
            drafts.to_paste().as_deref(),
            Some("new"),
            "a newer dictation waiting"
        );
    }

    #[tokio::test]
    async fn a_newer_dictation_waits_while_the_draft_is_edited() {
        let shown = |drafts: &Drafts| drafts.view().map(|view| (view.text, view.newer_waiting));
        let some = |text: &str, waiting| Some((text.to_owned(), waiting));

        // Without edits the newer dictation replaces it, even when the first was never delivered.
        let (drafts, _) = offered(FakeHost::default(), &cancelled("first")).await;
        drafts.offer(newer("second").await);
        assert_eq!(shown(&drafts), some("second", false));

        // With edits it waits; the latest waiting one is shown once the edited draft is discarded.
        drafts.edit("second fixed".to_owned()).unwrap();
        drafts.offer(newer("third").await);
        drafts.offer(newer("fourth").await);
        assert_eq!(shown(&drafts), some("second fixed", true));
        drafts.discard(2);
        assert_eq!(shown(&drafts), some("fourth", false));
        drafts.discard(2);
        assert_eq!(
            shown(&drafts),
            some("fourth", false),
            "an earlier draft's id"
        );
        drafts.discard(4);
        assert_eq!(shown(&drafts), None);

        // Edits to a delivered dictation count too; reverting them frees the draft.
        let (drafts, _) = offered(FakeHost::default(), &paste_outcome("sent")).await;
        drafts.edit("sent fixed".to_owned()).unwrap();
        drafts.offer(newer("next").await);
        assert_eq!(shown(&drafts), some("sent fixed", true));
        drafts.edit("sent".to_owned()).unwrap();
        drafts.offer(newer("after revert").await);
        assert_eq!(shown(&drafts), some("after revert", false));
    }
}
