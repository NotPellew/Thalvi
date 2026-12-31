//! Sets off a dictation that continues another in the same window.

use std::borrow::Cow;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

use super::{Bound, Delivery};
use crate::host::Host;

/// How long after a paste the next one into the same window counts as its continuation.
const CONTINUES_FOR: Duration = Duration::from_mins(5);

/// The windows whose last paste the next one may continue, and when that was.
pub(super) struct Continuable<T>(Mutex<Vec<(T, Instant)>>);

impl<T> Default for Continuable<T> {
    fn default() -> Self {
        Self(Mutex::new(Vec::new()))
    }
}

impl<H: Host + 'static> Delivery<H> {
    /// `text`, set off with a space when it continues an earlier paste into the bound window.
    pub(super) fn spaced<'a>(&self, bound: &Bound<H::Target>, text: &'a str) -> Cow<'a, str> {
        let pastes = self
            .continuable
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let continues = bound.result.as_ref().is_ok_and(|target| {
            pastes
                .iter()
                .any(|(window, at)| window == target && at.elapsed() < CONTINUES_FOR)
        });
        if continues {
            continued(text)
        } else {
            Cow::Borrowed(text)
        }
    }

    /// Notes that the user pressed Enter: the next dictation into the window in front starts a line
    /// or a message, so it continues nothing.
    pub async fn enter_pressed(&self) {
        let pastes = || {
            self.continuable
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        };
        if pastes().is_empty() {
            return;
        }
        let host = Arc::clone(&self.host);
        let front = tokio::task::spawn_blocking(move || host.capture_target()).await;
        if let Ok(Ok(front)) = front {
            pastes().retain(|(window, _)| *window != front);
        }
    }

    /// Notes a paste that reached the bound window. Nothing continues one that Enter sent or that
    /// ends in a space or line break, or one on a desktop that cannot tell windows apart.
    pub(super) fn note_paste(&self, bound: &Bound<H::Target>, text: &str, enter: bool) {
        let Ok(target) = &bound.result else { return };
        let mut pastes = self
            .continuable
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        pastes.retain(|(window, at)| window != target && at.elapsed() < CONTINUES_FOR);
        if !enter
            && !text.ends_with(char::is_whitespace)
            && self.host.writing_target(target).is_ok()
        {
            pastes.push((target.clone(), Instant::now()));
        }
    }
}

/// `text` as it follows other text: after a space, unless it starts with one or with punctuation
/// that belongs to the word before.
fn continued(text: &str) -> Cow<'_, str> {
    let joins =
        |c: char| c.is_whitespace() || matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | ')' | '…');
    if text.is_empty() || text.starts_with(joins) {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(format!(" {text}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{CaptureRequest, CaptureRoute};
    use crate::config::DesktopConfig;
    use crate::delivery::fakes::{FakeHost, FakeWindow};
    use crate::delivery::lock::Lock;
    use crate::engine::CaptureOutcome;
    use crate::metrics::Recorder;

    fn accepted(route: CaptureRoute, text: &str) -> CaptureOutcome {
        CaptureOutcome::Accepted(CaptureRequest {
            route,
            text: text.to_owned(),
        })
    }

    #[tokio::test(start_paused = true)]
    async fn a_dictation_that_continues_one_in_the_same_window_starts_with_a_space() {
        use CaptureRoute::{Paste, Submit};
        let recorder = Recorder::disabled();
        let config = DesktopConfig::from_json_str("{}").unwrap();
        let spoken = |steps: &'static [(u64, &'static str, CaptureRoute, &'static str)],
                      host: FakeHost| {
            let (recorder, config) = (&recorder, &config);
            async move {
                let delivery = Delivery::new(host);
                for &(seconds, window, route, text) in steps {
                    tokio::time::advance(Duration::from_secs(seconds)).await;
                    let bound = Bound {
                        result: Ok(FakeWindow(window)),
                        lock: Lock::default(),
                    };
                    delivery
                        .finish(&accepted(route, text), &bound, config, recorder)
                        .await;
                }
                let calls = delivery.host().calls();
                calls
                    .iter()
                    .filter_map(|call| call.strip_prefix("deliver:"))
                    .map(|call| call.split(":enter=").next().unwrap_or(call).to_owned())
                    .collect::<Vec<_>>()
            }
        };
        assert_eq!(
            spoken(
                &[
                    (0, "a", Paste, "One."),
                    (1, "b", Paste, "One."),
                    (1, "a", Paste, "Two."),
                    (1, "a", Paste, ", and three\n"),
                    (1, "a", Paste, "Four."),
                    (296, "b", Paste, "Two."),
                    (300, "b", Paste, "Three."),
                    (1, "b", Submit, "Four."),
                    (1, "b", Paste, "Five."),
                ],
                FakeHost::default(),
            )
            .await,
            [
                r#"a:"One.""#,
                r#"b:"One.""#,
                r#"a:" Two.""#,
                r#"a:", and three\n""#,
                r#"a:"Four.""#,
                r#"b:" Two.""#,
                r#"b:"Three.""#,
                r#"b:" Four.""#,
                r#"b:"Five.""#,
            ]
        );
        let delivery = Delivery::new(FakeHost::default());
        for (window, enter) in [
            ("the editor", false),
            ("the browser", false),
            ("the editor", true),
            ("the browser", false),
            ("the editor", false),
        ] {
            if enter {
                delivery.enter_pressed().await;
            }
            let bound = Bound {
                result: Ok(FakeWindow(window)),
                lock: Lock::default(),
            };
            delivery
                .finish(&accepted(Paste, "One."), &bound, &config, &recorder)
                .await;
        }
        let pasted: Vec<_> = delivery
            .host()
            .calls()
            .into_iter()
            .filter(|call| call.starts_with("deliver:"))
            .map(|call| call.contains("\" One."))
            .collect();
        assert_eq!(
            pasted,
            [false, false, false, true, true],
            "only the window where Enter was pressed starts afresh"
        );
        let twice: &[_] = &[(0, "a", Paste, "One."), (1, "a", Paste, "Two.")];
        for (case, host) in [
            ("nothing was pasted", FakeHost::default().clipboard_only()),
            (
                "the desktop cannot tell windows apart",
                FakeHost::default().portal(),
            ),
        ] {
            assert_eq!(
                spoken(twice, host).await,
                [r#"a:"One.""#, r#"a:"Two.""#],
                "{case}"
            );
        }
    }
}
