//! Provider-independent checks for abandonment, confirmation and target identity.

use super::worker::*;
use super::*;
use std::sync::{Barrier, atomic::AtomicBool};
use std::sync::{atomic::Ordering, mpsc};
use std::time::{Duration, Instant};

#[test]
fn blocked_invoke_cannot_occupy_the_replacement_or_reply_to_it() {
    let mut worker = Worker::new(|| Ok(()));
    let (release, blocked) = mpsc::channel();
    let (entered, invoked) = mpsc::channel();
    let (done, returned) = mpsc::channel();
    assert_eq!(
        worker.act(Duration::from_secs(2), |(), _, _| Err(Error::Provider)),
        Outcome::NotDispatched(Error::Provider)
    );
    let result = worker.act(Duration::from_millis(250), move |(), until, claimed| {
        dispatch(until, claimed, &|| false, || {
            entered.send(()).unwrap();
            blocked.recv().unwrap();
            done.send(()).unwrap();
            Ok(Outcome::Applied(Confirmation::Event))
        })
    });
    assert_eq!(result, Outcome::Unknown);
    invoked.try_recv().unwrap();
    assert_eq!(worker.call(Duration::from_secs(2), |(), _| Ok(2)), Ok(2));
    release.send(()).unwrap();
    returned.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(worker.call(Duration::from_secs(2), |(), _| Ok(3)), Ok(3));
}

#[test]
fn stop_between_primitives_blocks_the_second_effect() {
    let stopped = Arc::new(AtomicBool::new(false));
    let barrier = Arc::new(Barrier::new(2));
    let mut worker = Worker::new(|| Ok(0));
    let run = |worker: &mut Worker<usize>| {
        let stopped = Arc::clone(&stopped);
        worker.act(Duration::from_secs(2), move |count, deadline, claimed| {
            dispatch(
                deadline,
                claimed,
                &|| stopped.load(Ordering::Acquire),
                || {
                    *count += 1;
                    Ok(Outcome::Applied(Confirmation::Event))
                },
            )
        })
    };
    assert_eq!(run(&mut worker), Outcome::Applied(Confirmation::Event));
    std::thread::scope(|scope| {
        scope.spawn(|| {
            stopped.store(true, Ordering::Release);
            barrier.wait();
        });
        barrier.wait();
        assert_eq!(run(&mut worker), Outcome::Cancelled);
    });
    assert_eq!(worker.call(Duration::from_secs(2), |n, _| Ok(*n)), Ok(1));
}

#[test]
fn missing_event_requires_a_fresh_match_before_expiry() {
    let now = Instant::now();
    for (event, live, read, expected, expected_reads) in [
        (
            Some(now),
            true,
            false,
            Outcome::Applied(Confirmation::Event),
            0,
        ),
        (None, true, true, Outcome::Applied(Confirmation::Read), 1),
        (None, true, false, Outcome::Unknown, 1),
        (
            Some(now + Duration::from_secs(1)),
            true,
            false,
            Outcome::Unknown,
            1,
        ),
        (None, false, true, Outcome::Unknown, 0),
    ] {
        let (sender, receiver) = mpsc::channel();
        if let Some(at) = event {
            sender.send(at).unwrap();
        }
        let deadline = if live {
            now + Duration::from_secs(2)
        } else {
            now
        };
        let mut reads = 0;
        let result = confirm(&receiver, now, deadline, || {
            reads += 1;
            read
        });
        assert_eq!(result, expected);
        assert_eq!(reads, expected_reads);
    }
}

#[test]
fn only_a_unique_fingerprint_rebinds() {
    for (matches, expected) in [(vec![1, 2], Some(1)), (vec![1, 1], None), (vec![2], None)] {
        assert_eq!(unique(matches.into_iter().filter(|n| *n == 1)), expected);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn linux_reports_unsupported() {
    assert!(matches!(connect(|_| {}), Err(Error::Unsupported)));
}
