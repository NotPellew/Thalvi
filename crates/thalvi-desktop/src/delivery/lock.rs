//! The screen lock: it stops a paste between two pieces.

use tokio::sync::watch;

use super::{Bound, Delivery, Finished};
use crate::audio::AudioError;
use crate::engine::Screen;
use crate::host::{Host, HostError};
use crate::metrics::Recorder;
use crate::report::UserError;

/// The screen since a window was bound; without one it never locks.
#[derive(Clone, Default)]
pub(super) struct Lock(Option<(watch::Receiver<Screen>, Screen)>);

impl Lock {
    pub(super) fn watch(screen: &watch::Receiver<Screen>) -> Self {
        Self(Some((screen.clone(), *screen.borrow())))
    }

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
        Self {
            lock: Lock::watch(screen),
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

impl<H: Host + 'static> Delivery<H> {
    /// What a paste that failed with `error` comes to: its text is on the clipboard, or only kept
    /// when the screen was locked.
    pub(super) async fn unpasted(
        &self,
        recorder: &Recorder,
        bound: &Bound<H::Target>,
        text: &str,
        error: &HostError,
    ) -> Finished {
        let maybe_partial = matches!(error, HostError::MaybePartial(_));
        if bound.lock.stopped() {
            if maybe_partial {
                self.restore_later(recorder.metrics());
            }
            return Finished::stopped_by_lock(maybe_partial);
        }
        Finished {
            maybe_partial,
            ..self.keep(recorder, &bound.lock, text, error).await
        }
    }
}
