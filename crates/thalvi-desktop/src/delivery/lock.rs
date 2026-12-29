//! The screen lock: it stops a paste between two pieces.

use std::future::pending;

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

    /// Resolves once the screen was locked since the window was bound.
    pub async fn locked(&self) {
        if let Some((screen, bound)) = &self.lock.0 {
            let locked = |screen: &Screen| screen.locked_since(*bound);
            if screen.clone().wait_for(locked).await.is_ok() {
                return;
            }
        }
        pending::<()>().await;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{CaptureRequest, CaptureRoute};
    use crate::config::DesktopConfig;
    use crate::delivery::fakes::FakeHost;
    use crate::engine::{CaptureError, CaptureOutcome};

    #[tokio::test]
    async fn a_lock_before_delivery_keeps_words_out_of_the_clipboard_and_the_notice() {
        let config = DesktopConfig::from_json_str(
            r#"{
            "scripts": [{"phrase":"open the project page","action":"open_url",
                "destination":"https://github.com/NotPellew/Thalvi","label":"the project page"}]
        }"#,
        )
        .unwrap();
        let recorder = Recorder::disabled();
        let text = "open the project page";
        for outcome in [
            CaptureOutcome::Failed {
                error: CaptureError::MicStopped,
                recoverable_text: Some(text.to_owned()),
            },
            CaptureOutcome::Accepted(CaptureRequest {
                route: CaptureRoute::Task,
                text: text.to_owned(),
            }),
            CaptureOutcome::Accepted(CaptureRequest {
                route: CaptureRoute::Paste,
                text: text.to_owned(),
            }),
        ] {
            let delivery = Delivery::new(FakeHost::default());
            let (sender, screen) = watch::channel(Screen::default());
            let bound = delivery.bind(&recorder).await.until_locked(&screen);
            sender.send_modify(|state| state.set(true));
            sender.send_modify(|state| state.set(false));
            let finished = delivery
                .finish(&outcome, &bound, &config, &recorder)
                .await
                .unwrap();
            assert_eq!(delivery.host().calls(), ["capture_target"]);
            assert!(!finished.delivered);
            assert!(finished.notice.contains("Last dictation"));
            assert!(!finished.notice.contains(text));
        }
    }
}
