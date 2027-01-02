//! The desktop's report that it has shown the full final Submit text.

use std::sync::Arc;

use tokio::sync::watch;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PreviewError {
    #[error("The full text did not fit in the Submit preview. Nothing was submitted.")]
    TooLong,
    #[error("The Submit preview could not be shown. Nothing was submitted.")]
    Unavailable,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Presentation {
    #[default]
    Waiting,
    Shown,
    Failed(PreviewError),
}

/// One final Submit text and the desktop's report on showing it.
#[derive(Clone, Debug)]
pub struct SubmitPreview {
    text: Arc<str>,
    state: watch::Sender<Presentation>,
}

/// A text that was on screen in full before the user let it be sent. Only a shown
/// [`SubmitPreview`] makes one, and only delivering one presses Enter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmedSubmit(Arc<str>);

impl ConfirmedSubmit {
    #[must_use]
    pub fn text(&self) -> &str {
        &self.0
    }
}

impl SubmitPreview {
    #[must_use]
    pub fn new(text: &str) -> Self {
        Self {
            text: text.into(),
            state: watch::Sender::default(),
        }
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Its text, once the desktop has shown it and for as long as it stays shown.
    #[must_use]
    pub fn confirmed(&self) -> Option<ConfirmedSubmit> {
        (*self.state.borrow() == Presentation::Shown).then(|| ConfirmedSubmit(self.text.clone()))
    }

    pub(super) fn watch(&self) -> watch::Receiver<Presentation> {
        self.state.subscribe()
    }

    /// The desktop attached a frame with the full text.
    pub fn shown(&self) {
        self.state.send_if_modified(|state| {
            if *state != Presentation::Waiting {
                return false;
            }
            *state = Presentation::Shown;
            true
        });
    }

    /// What the desktop has reported: nothing yet, shown, or why it cannot show the text.
    #[must_use]
    pub fn outcome(&self) -> Option<Result<(), PreviewError>> {
        match *self.state.borrow() {
            Presentation::Waiting => None,
            Presentation::Shown => Some(Ok(())),
            Presentation::Failed(error) => Some(Err(error)),
        }
    }

    /// The full text cannot fit, or its surface could not be presented.
    pub fn failed(&self, error: PreviewError) {
        self.state.send_if_modified(|state| {
            if matches!(state, Presentation::Failed(_)) {
                return false;
            }
            *state = Presentation::Failed(error);
            true
        });
    }
}

impl PartialEq for SubmitPreview {
    fn eq(&self, other: &Self) -> bool {
        self.state.same_channel(&other.state)
    }
}

impl Eq for SubmitPreview {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_preview_that_is_shown_confirms_its_text() {
        let preview = SubmitPreview::new("Run tests");
        assert_eq!(preview.confirmed(), None, "not shown yet");
        preview.shown();
        let confirmed = preview.confirmed();
        assert_eq!(
            confirmed.as_ref().map(ConfirmedSubmit::text),
            Some("Run tests")
        );
        preview.failed(PreviewError::Unavailable);
        assert_eq!(preview.confirmed(), None, "no longer on screen");
    }
}
