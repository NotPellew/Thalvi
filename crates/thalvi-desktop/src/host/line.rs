//! The wire form of the request/reply channel: one JSON line each way, read within a size bound.

use std::io::{BufReader, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;

use super::HostError;

/// The longest request the running app reads: room for 1,000 replacements of the greatest length.
pub const MAX_REQUEST: usize = 2 * 1024 * 1024;

/// The longest reply a client reads.
pub const MAX_REPLY: usize = 1024 * 1024;

/// How many requests are answered at once; a client past it is told to try again.
pub(super) const MAX_CONNECTIONS: usize = 8;

/// Why a line could not be read.
#[derive(Debug, PartialEq, Eq)]
pub enum LineError {
    TooLong,
    NotText,
    Io(std::io::ErrorKind),
}

/// Reads up to the first newline, or to the end of the stream; `max` bytes at most.
///
/// `None` is a stream that ended before any byte, which is a connection that was opened and closed
/// rather than a line; an empty line still reads as `Some("")`.
///
/// # Errors
/// [`LineError::TooLong`] when more than `max` bytes come before a newline, [`LineError::NotText`]
/// when they are not UTF-8, and [`LineError::Io`] when reading fails or times out.
pub fn read_line(reader: impl Read, max: usize) -> Result<Option<String>, LineError> {
    let mut line = Vec::new();
    let mut any = false;
    for byte in BufReader::new(reader.take(max as u64 + 2)).bytes() {
        let byte = byte.map_err(|error| LineError::Io(error.kind()))?;
        any = true;
        if byte == b'\n' {
            break;
        }
        line.push(byte);
    }
    if !any {
        return Ok(None);
    }
    if line.len() > max {
        return Err(LineError::TooLong);
    }
    String::from_utf8(line)
        .map(Some)
        .map_err(|_| LineError::NotText)
}

/// Answers what was read of a request; `None` when nothing was sent, or reading failed.
pub(super) fn answer(
    read: &Result<Option<String>, LineError>,
    handler: impl Fn(&str) -> String,
) -> Option<String> {
    match read {
        Ok(Some(request)) => Some(handler(request)),
        Ok(None) | Err(LineError::Io(_)) => None,
        Err(LineError::TooLong) => Some(refusal("That request is too long.")),
        Err(LineError::NotText) => Some(refusal("That request is not text.")),
    }
}

/// The app's reply as a client read it.
pub(super) fn reply(read: Result<Option<String>, LineError>) -> Result<String, HostError> {
    let failed = match read {
        Ok(Some(reply)) if !reply.is_empty() => return Ok(reply),
        // The connection ended without an answer at all.
        Ok(_) => "Thalvi closed the connection without answering.".to_owned(),
        Err(LineError::Io(kind)) => {
            format!("Thalvi did not answer: {}.", std::io::Error::from(kind))
        }
        Err(_) => "Thalvi answered with something that is not a reply.".to_owned(),
    };
    Err(HostError::Unsupported(failed))
}

/// One of the requests answered at once, given back when dropped.
pub(super) struct Slot(Arc<AtomicUsize>);

impl Slot {
    /// `None` when all are taken.
    pub(super) fn take(busy: &Arc<AtomicUsize>) -> Option<Self> {
        if busy.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            busy.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(Self(Arc::clone(busy)))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The reply to a request that never reached a command.
#[must_use]
pub fn refusal(message: &str) -> String {
    json!({"ok": false, "error": message}).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_read_up_to_its_newline_and_a_size_bound() {
        let max = 8;
        let cases: [(&[u8], _); 8] = [
            (b"status\n", Ok(Some("status".to_owned()))),
            (b"status", Ok(Some("status".to_owned()))),
            (b"two\nlines\n", Ok(Some("two".to_owned()))),
            (b"12345678\n", Ok(Some("12345678".to_owned()))),
            (b"123456789\n", Err(LineError::TooLong)),
            (b"\xff\n", Err(LineError::NotText)),
            (b"\n", Ok(Some(String::new()))),
            (b"", Ok(None)),
        ];
        for (input, expected) in cases {
            assert_eq!(read_line(input, max), expected, "{input:?}");
        }
    }
}
