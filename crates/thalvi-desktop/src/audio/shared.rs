//! What the capture and error callbacks tell the frames' consumer.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use cpal::ErrorKind;
use futures_util::task::AtomicWaker;
use serde_json::Value;
use tokio::time::Instant;

use super::AudioError;
use crate::metrics::{Event, Metrics};

/// State the capture and error callbacks share with the consumer.
pub(super) struct Shared {
    pub(super) waker: AtomicWaker,
    pub(super) overrun: AtomicBool,
    pub(super) failed: AtomicBool,
    pub(super) closed: AtomicBool,
    /// Set once the first frame is queued; until then no audio can have been lost.
    pub(super) delivering: AtomicBool,
    opened: Instant,
    /// When the device last delivered audio, also audio the input gate dropped, in microseconds
    /// after `opened`; 0 until it first does.
    delivered: AtomicU64,
    pub(super) error: Mutex<Option<AudioError>>,
    pub(super) metrics: Metrics,
}

impl Shared {
    pub(super) fn new(metrics: Metrics) -> Self {
        Self {
            waker: AtomicWaker::new(),
            overrun: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            delivering: AtomicBool::new(false),
            opened: Instant::now(),
            delivered: AtomicU64::new(0),
            error: Mutex::new(None),
            metrics,
        }
    }

    /// Marks the stream as gone and wakes a consumer that is waiting for a frame.
    pub(super) fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.waker.wake();
    }

    pub(super) fn note_delivery(&self) {
        let after = u64::try_from(self.opened.elapsed().as_micros()).unwrap_or(u64::MAX);
        self.delivered.store(after.max(1), Ordering::Release);
    }

    pub(super) fn last_delivery(&self) -> Option<Instant> {
        let after = self.delivered.load(Ordering::Acquire);
        (after > 0).then(|| self.opened + Duration::from_micros(after))
    }

    pub(super) fn report(&self, error: cpal::Error) {
        if error.kind() == ErrorKind::Xrun {
            // WASAPI flags discontinuities while a stream starts, before any audio is captured.
            if self.delivering.load(Ordering::Acquire) {
                tracing::warn!("microphone audio gap: the system reported a discontinuity");
                self.metrics
                    .metric(Event::AudioGap, "xrun", None, Value::Null);
            }
            return;
        }
        tracing::warn!(kind = ?error.kind(), "microphone stream error");
        if let Some(error) = AudioError::from_stream(error) {
            self.error
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get_or_insert(error);
            self.failed.store(true, Ordering::Release);
            self.waker.wake();
        }
    }
}
