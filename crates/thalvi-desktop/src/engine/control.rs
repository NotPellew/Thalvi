//! Command-only captures, local action previews and revocation across blocking desktop calls.

use super::{CaptureError, FrameSource};
use crate::audio::AudioError;
use crate::frame::Order;
use crate::frame::Queued;
use crate::hold::{Cutoff, HoldInput, Presses};
use crate::vad::VadDetector;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

mod preview;
pub use preview::{Proposal, Scene};

/// A command cannot be passed to dictation delivery, even on failure or cancellation.
#[derive(Debug, PartialEq, Eq)]
pub enum CommandCapture {
    Settled(String),
    Cancelled(Option<String>),
    Failed(CaptureError, Option<String>),
}

/// Private key stream so a Dictate, Write or Stop row cannot end a command.
pub struct CommandInput {
    pub(crate) keys: Presses,
    pub(crate) end: Cutoff,
    pub(crate) since: Order,
    pub(crate) at: tokio::time::Instant,
}

/// Open a command audio interval. Releasing the private input flushes recognition.
#[must_use]
pub fn command_input() -> (HoldInput, CommandInput) {
    let at = tokio::time::Instant::now();
    let since = Order::next();
    let (input, state) = HoldInput::new();
    input.set(true);
    let end = state.borrow().release.clone();
    let mut keys = Presses::new(state);
    keys.skip();
    (
        input,
        CommandInput {
            keys,
            end,
            since,
            at,
        },
    )
}

/// Release after eight quiet 80 ms frames. Count audio, not time spent loading a model.
pub(super) struct Utterance<'a, F> {
    pub(super) frames: &'a mut F,
    pub(super) vad: VadDetector,
    pub(super) end: HoldInput,
    pub(super) quiet: u8,
}

impl<F: FrameSource> FrameSource for Utterance<'_, F> {
    async fn next(&mut self) -> Result<Queued, AudioError> {
        let queued = self.frames.next().await?;
        if self.vad.speech(&queued.frame, false) {
            self.quiet = 0;
        } else {
            self.quiet = self.quiet.saturating_add(1);
            if self.quiet == 8 {
                self.end.set(false);
            }
        }
        Ok(queued)
    }

    fn failure(&mut self) -> Option<AudioError> {
        self.frames.failure()
    }

    fn fed(&self) -> bool {
        self.frames.fed()
    }
}

#[derive(Clone, Default, Debug)]
pub struct StopEpoch(Arc<AtomicU64>);

impl StopEpoch {
    pub fn stop(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
    #[must_use]
    pub fn request(&self) -> Permit {
        Permit {
            epoch: self.clone(),
            started: self.0.load(Ordering::SeqCst),
        }
    }
}

/// Created once at the first tap, never renewed by queued work.
#[derive(Clone, Debug)]
pub struct Permit {
    epoch: StopEpoch,
    started: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Stopped {
    pub effect: Option<&'static str>,
}

impl Permit {
    #[must_use]
    pub fn stopped(&self) -> bool {
        self.started != self.epoch.0.load(Ordering::SeqCst)
    }

    /// Check immediately before the primitive and name a possible effect if Stop raced it.
    pub fn step<T>(&self, effect: &'static str, call: impl FnOnce() -> T) -> Result<T, Stopped> {
        if self.stopped() {
            return Err(Stopped { effect: None });
        }
        let result = call();
        if self.stopped() {
            return Err(Stopped {
                effect: Some(effect),
            });
        }
        Ok(result)
    }
}

/// The only permitted effect in preview is bringing a named window forward.
#[derive(Debug, PartialEq, Eq)]
pub enum Focus {
    Unsupported,
    Unavailable,
    Unconfirmed,
    Focused(Scene),
    Unreadable,
    Paused,
    Stopped(Stopped),
}

impl Focus {
    #[must_use]
    pub fn outcome(&self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::Unavailable => "unavailable",
            Self::Unconfirmed => "unconfirmed",
            Self::Focused(_) => "focused",
            Self::Unreadable => "unreadable",
            Self::Paused => "paused",
            Self::Stopped(_) => "cancelled",
        }
    }

    #[must_use]
    pub fn notice(&self) -> String {
        match self {
            Self::Unsupported => "Control preview needs Windows.".into(),
            Self::Unavailable => "Name one open app in your request.".into(),
            Self::Unconfirmed => "Could not confirm the switch.".into(),
            Self::Focused(_) => "Window focused.".into(),
            Self::Unreadable => "Window focused. No safe preview available.".into(),
            Self::Paused => "Control paused. Start again when ready.".into(),
            Self::Stopped(Stopped { effect: None }) => "Stopped.".into(),
            Self::Stopped(Stopped {
                effect: Some(effect),
            }) => format!("Stopped. {effect} may have finished."),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery::fakes::FakeHost;
    use crate::host::Host;
    use std::sync::Barrier;

    #[test]
    fn stopped_work_cannot_resume_with_the_next_request() {
        let epoch = StopEpoch::default();
        let old = epoch.request();
        let stale = old.clone();
        let barrier = Arc::new(Barrier::new(2));
        let host = FakeHost::default().pause_restore(Arc::clone(&barrier));
        let worker = host.clone();
        let task = std::thread::spawn(move || {
            worker.preview_window(
                "Example",
                &crate::hold::KeyName::alt_c(),
                &crate::metrics::Recorder::disabled().metrics(),
                &old,
            )
        });
        barrier.wait();
        epoch.stop();
        let fresh = epoch.request();
        barrier.wait();
        assert_eq!(
            task.join().unwrap(),
            Focus::Stopped(Stopped {
                effect: Some("Restore")
            })
        );
        assert_eq!(
            host.preview_window(
                "Example",
                &crate::hold::KeyName::alt_c(),
                &crate::metrics::Recorder::disabled().metrics(),
                &stale
            ),
            Focus::Stopped(Stopped { effect: None })
        );
        assert_eq!(host.calls(), ["restore"]);
        assert_eq!(fresh.step("foreground", || 42), Ok(42));
    }
}
