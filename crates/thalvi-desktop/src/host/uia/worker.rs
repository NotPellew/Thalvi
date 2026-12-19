//! A serial provider apartment with bounded replacement and one reply channel per call.

use super::{Confirmation, Error, Outcome};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

type Work<S> = Box<dyn FnOnce(&mut S) + Send>;

pub(crate) struct Worker<S> {
    open: fn() -> Result<S, Error>,
    sender: Option<mpsc::Sender<Work<S>>>,
    active: Arc<AtomicUsize>,
}

struct Slot(Arc<AtomicUsize>);
impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

impl<S: 'static> Worker<S> {
    pub(crate) fn new(open: fn() -> Result<S, Error>) -> Self {
        Self {
            open,
            sender: None,
            active: Arc::default(),
        }
    }

    fn start(&self) -> Result<mpsc::Sender<Work<S>>, Error> {
        self.active
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < 2).then_some(n + 1)
            })
            .map_err(|_| Error::Busy)?;
        let slot = Slot(Arc::clone(&self.active));
        let open = self.open;
        let (send, recv) = mpsc::channel::<Work<S>>();
        std::thread::Builder::new()
            .name("uia".into())
            .spawn(move || {
                let _slot = slot;
                if let Ok(mut session) = open() {
                    for work in recv {
                        work(&mut session);
                    }
                }
            })
            .map_err(|_| Error::Provider)?;
        Ok(send)
    }

    pub(crate) fn act(
        &mut self,
        timeout: Duration,
        work: impl FnOnce(&mut S, Instant, &AtomicBool) -> Result<Outcome, Error> + Send + 'static,
    ) -> Outcome {
        // The worker and timeout compete for one dispatch. A late worker cannot start an action.
        let claimed = Arc::new(AtomicBool::new(false));
        let ticket = Arc::clone(&claimed);
        match self.call(timeout, move |session, until| work(session, until, &ticket)) {
            Ok(outcome) => outcome,
            Err(_) if claimed.swap(true, Ordering::AcqRel) => Outcome::Unknown,
            Err(error) => Outcome::NotDispatched(error),
        }
    }

    pub(crate) fn call<T: Send + 'static>(
        &mut self,
        timeout: Duration,
        work: impl FnOnce(&mut S, Instant) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let until = Instant::now() + timeout;
        let sender = match self.sender.take() {
            Some(sender) => sender,
            None => self.start()?,
        };
        let (reply, receive) = mpsc::channel();
        sender
            .send(Box::new(move |session| {
                if Instant::now() < until {
                    let _ = reply.send(work(session, until));
                }
            }))
            .map_err(|_| Error::Provider)?;
        let result = receive
            .recv_timeout(until.saturating_duration_since(Instant::now()))
            .map_err(|e| match e {
                mpsc::RecvTimeoutError::Timeout => Error::Timeout,
                mpsc::RecvTimeoutError::Disconnected => Error::Provider,
            })?;
        if Instant::now() >= until {
            return Err(Error::Timeout);
        }
        self.sender = Some(sender);
        result
    }
}

pub(crate) fn dispatch(
    until: Instant,
    claimed: &AtomicBool,
    stopped: &dyn Fn() -> bool,
    primitive: impl FnOnce() -> Result<Outcome, Error>,
) -> Result<Outcome, Error> {
    if stopped() {
        return Ok(Outcome::Cancelled);
    }
    if Instant::now() >= until || claimed.swap(true, Ordering::AcqRel) {
        return Err(Error::Timeout);
    }
    primitive()
}

pub(crate) fn confirm(
    event: &mpsc::Receiver<Instant>,
    event_until: Instant,
    until: Instant,
    read: impl FnOnce() -> bool,
) -> Outcome {
    let matched = event
        .recv_timeout(
            event_until
                .min(until)
                .saturating_duration_since(Instant::now()),
        )
        .is_ok_and(|at| at <= event_until);
    if matched && Instant::now() < until {
        Outcome::Applied(Confirmation::Event)
    } else if Instant::now() < until && read() && Instant::now() < until {
        Outcome::Applied(Confirmation::Read)
    } else {
        Outcome::Unknown
    }
}

pub(crate) fn unique<T>(mut matches: impl Iterator<Item = T>) -> Option<T> {
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}
