//! What reading a server's reply keeps in memory stays near the size of the reply.

use thalvi_desktop::secondary::answer::{Transcription, transcription};
use thalvi_desktop::writing::Pieces;

const MIB: usize = 1024 * 1024;

/// The most memory this process has held, which another test beside it would change.
fn peak() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find_map(|line| line.strip_prefix("VmHWM:"));
    let kib: usize = line.unwrap().trim_end_matches("kB").trim().parse().unwrap();
    kib * 1024
}

/// `length` bytes of JSON that take about a hundred times their size when they are parsed whole.
fn dense(length: usize) -> String {
    format!(
        "{{\"text\":\"Hi\",\"x\":[{}0]}}",
        "{\"\":0},".repeat(length / 7)
    )
}

/// The replies are read in a second run of this test, whose memory is its own.
#[test]
fn a_reply_at_its_limit_takes_little_more_memory_than_its_size() {
    const TEST: &str = "reply_memory::a_reply_at_its_limit_takes_little_more_memory_than_its_size";
    const CHILD: &str = "THALVI_REPLY_MEMORY_TEST";
    if std::env::var_os(CHILD).is_none() {
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let printed = String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success(), "{printed}");
        return;
    }
    let line = format!("data: {}\n", dense(MIB - 64));
    let answer = dense(4 * MIB - 64);
    let before = peak();

    let mut written = Pieces::default();
    written.push(line.as_bytes());
    assert_eq!(written.read(), Ok(None));
    let writing = peak();
    let mut streamed = Transcription::default();
    streamed.push(line.as_bytes());
    assert_eq!(streamed.read(), Ok(Some("Hi")));
    let stream = peak();
    assert_eq!(transcription(answer.as_bytes()).unwrap().text, "Hi");
    let json = peak();

    for (reply, grown, limit) in [
        ("a written event", writing - before, 8 * MIB),
        ("a transcribed event", stream - writing, 8 * MIB),
        ("a JSON answer", json - stream, 16 * MIB),
    ] {
        assert!(grown < limit, "{reply} took {} KiB", grown / 1024);
    }
}
