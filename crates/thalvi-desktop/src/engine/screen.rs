//! Whether the screen is locked, and a source of frames that ends there.

use std::future::pending;

use futures_util::future::FutureExt;
use tokio::sync::watch;

use super::FrameSource;
use crate::audio::AudioError;
use crate::frame::{Order, Queued};

/// When the screen was last locked and unlocked, among the queued frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Screen {
    locked: Option<Order>,
    unlocked: Option<Order>,
}

impl Screen {
    /// Notes that the screen is `locked` from now on.
    pub fn set(&mut self, locked: bool) {
        if locked != self.is_locked() {
            let at = if locked {
                &mut self.locked
            } else {
                &mut self.unlocked
            };
            *at = Some(Order::next());
        }
    }

    #[must_use]
    pub fn is_locked(self) -> bool {
        self.locked > self.unlocked
    }

    /// Whether the screen was locked `earlier` or at any time after, also once it is unlocked.
    #[must_use]
    pub fn locked_since(self, earlier: Self) -> bool {
        self.locked > earlier.unlocked
    }
}

/// `S`'s frames until the screen is locked: then those queued before the lock, and after them
/// [`AudioError::ScreenLocked`] until [`resume`](Self::resume), also once the screen is unlocked.
pub struct UntilLocked<S> {
    source: S,
    screen: watch::Receiver<Screen>,
    /// The unlock that frames are given from; what was heard before it belongs to nobody.
    since: Option<Order>,
}

impl<S: FrameSource> UntilLocked<S> {
    #[must_use]
    pub fn new(source: S, screen: &watch::Receiver<Screen>) -> Self {
        let screen = screen.clone();
        let since = screen.borrow().unlocked;
        Self {
            source,
            screen,
            since,
        }
    }

    /// Gives frames again if the screen is unlocked.
    pub fn resume(&mut self) {
        self.since = self.screen.borrow().unlocked;
    }

    /// Whether the screen was locked since the last [`resume`](Self::resume).
    #[must_use]
    pub fn stopped(&self) -> bool {
        self.lock().is_some()
    }

    /// Drops what the microphone hears until it fails, and says why it did.
    pub async fn discard(&mut self) -> AudioError {
        loop {
            if let Err(error) = self.source.next().await {
                return error;
            }
        }
    }

    fn lock(&self) -> Option<Order> {
        let locked = self.screen.borrow().locked;
        locked.filter(|_| locked > self.since)
    }
}

impl<S: FrameSource> FrameSource for UntilLocked<S> {
    async fn next(&mut self) -> Result<Queued, AudioError> {
        loop {
            let next = if self.stopped() {
                let queued = self.source.next().now_or_never();
                queued.unwrap_or(Err(AudioError::ScreenLocked))
            } else {
                tokio::select! {
                    biased;
                    Ok(()) = self.screen.changed() => continue,
                    next = self.source.next() => next,
                }
            };
            match next {
                Ok(queued) if Some(queued.order) < self.since => {}
                Ok(queued) if self.lock().is_some_and(|lock| lock < queued.order) => {
                    return Err(AudioError::ScreenLocked);
                }
                next => return next,
            }
        }
    }

    fn failure(&mut self) -> Option<AudioError> {
        self.source
            .failure()
            .or_else(|| self.stopped().then_some(AudioError::ScreenLocked))
    }

    async fn locked(&mut self) {
        while !self.stopped() {
            if self.screen.changed().await.is_err() {
                pending::<()>().await;
            }
        }
    }

    fn fed(&self) -> bool {
        self.source.fed()
    }
}
