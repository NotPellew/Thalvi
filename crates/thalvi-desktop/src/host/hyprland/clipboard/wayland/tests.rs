//! Serving the selection to programs that read it slowly, late or never.

use std::fs::File;
use std::io::Read;

use super::*;

const MIME: &str = "image/png";

/// The end a program pasting `bytes` reads from.
fn paste(bytes: &[u8]) -> File {
    let (read_end, write_end) = pipe().unwrap();
    let served = Served {
        formats: vec![Format::new(MIME, bytes.to_vec())],
        offer: Offer::new(),
    };
    serve(&served, MIME, write_end);
    File::from(read_end)
}

#[test]
fn a_slow_or_late_reader_gets_every_byte() {
    let read = |case: &str, size: usize, start: Duration, pause: Duration| {
        let bytes: Vec<u8> = (0..=u8::MAX).cycle().take(size).collect();
        let mut reader = paste(&bytes);
        let mut pasted = Vec::new();
        let mut wait = start;
        loop {
            std::thread::sleep(wait);
            let chunk = (&mut reader).take(64 << 10).read_to_end(&mut pasted);
            if chunk.unwrap() == 0 {
                break;
            }
            wait = pause;
        }
        assert!(pasted == bytes, "{case}: pasted {} of {size}", pasted.len());
    };
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let start = Duration::from_millis(1500);
            read("starts late", 1 << 20, start, Duration::ZERO);
        });
        scope.spawn(|| {
            let pause = Duration::from_millis(100);
            // Longer in all than a reader taking nothing is waited for.
            read("reads slowly", 7 << 20, pause, pause);
        });
    });
}

#[test]
fn a_reader_that_never_reads_is_given_up_on_and_does_not_hold_up_the_next_paste() {
    let bytes = vec![7; 1 << 20];
    let started = Instant::now();
    let stalled = paste(&bytes);
    let mut pasted = Vec::new();
    paste(&bytes).read_to_end(&mut pasted).unwrap();
    assert!(pasted == bytes, "pasted {}", pasted.len());

    // The writer closing its end is all a program that never reads can see.
    let mut fds = [PollFd::new(&stalled, PollFlags::empty())];
    let closed = poll(&mut fds, Some(&timeout(Duration::from_secs(30)))).unwrap();
    assert_eq!(closed, 1, "the transfer is still open");
    assert!(started.elapsed() >= Duration::from_secs(5));
}
