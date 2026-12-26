//! The screen lock: it stops a paste between two pieces.

use tokio::sync::watch;

use super::{Bound, Finished};
use crate::audio::AudioError;
use crate::engine::Screen;
use crate::host::HostError;
use crate::report::UserError;

/// The screen since a window was bound; without one it never locks.
#[derive(Clone, Default)]
pub(super) struct Lock(Option<(watch::Receiver<Screen>, Screen)>);

impl Lock {
    pub(super) fn stopped(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|(screen, bound)| screen.borrow().locked_since(*bound))
    }

    /// # Errors
    /// That nothing was typed, once the screen was locked.
    pub(super) fn check(&self) -> Result<(), HostError> {
        if self.stopped() {
            return Err(HostError::NothingTyped(
                "You locked your screen.".to_owned(),
            ));
        }
        Ok(())
    }
}

impl<T> Bound<T> {
    /// Lets nothing more be pasted into the window once `screen` is locked.
    #[must_use]
    pub fn until_locked(self, screen: &watch::Receiver<Screen>) -> Self {
        let now = *screen.borrow();
        Self {
            lock: Lock(Some((screen.clone(), now))),
            ..self
        }
    }
}

impl Finished {
    /// What a paste comes to that the screen lock stopped: its whole text is only kept.
    pub(super) fn stopped_by_lock(maybe_partial: bool) -> Self {
        let part = if maybe_partial {
            " Part of the text may already be in the window."
        } else {
            ""
        };
        Self {
            maybe_partial,
            ..Self::kept(
                format!(
                    "Thalvi stopped pasting because you locked your screen.{part} The whole text is in Last dictation."
                ),
                AudioError::ScreenLocked.headline(),
            )
        }
    }
}
