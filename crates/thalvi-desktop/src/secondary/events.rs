//! Reads the events of a streamed reply, however the network cut it, and limits how long one gets.

use std::ops::Range;

/// The longest line, and the longest text in all, in bytes, that is taken from a reply a server
/// streams. Far above any dictation: a server that passes it is broken and would fill the memory.
pub(crate) const MAX_STREAMED: usize = 1024 * 1024;

/// A line passed [`MAX_STREAMED`].
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct LineTooLong;

/// The bytes received whose lines are still to be taken.
#[derive(Default)]
struct Lines {
    bytes: Vec<u8>,
    /// Where the next line starts.
    start: usize,
    /// Up to where `bytes` is known to hold no end of that line.
    searched: usize,
}

impl Lines {
    fn push(&mut self, chunk: &[u8]) {
        self.bytes.drain(..self.start);
        self.searched -= self.start;
        self.start = 0;
        self.bytes.extend_from_slice(chunk);
    }

    /// Where the next whole line is, without its newline, or `None` until more bytes come.
    fn take(&mut self) -> Result<Option<Range<usize>>, LineTooLong> {
        let newline = self.bytes[self.searched..]
            .iter()
            .position(|byte| *byte == b'\n');
        let end = newline.map_or(self.bytes.len(), |at| self.searched + at);
        if end - self.start > MAX_STREAMED {
            return Err(LineTooLong);
        }
        if newline.is_none() {
            self.searched = end;
            return Ok(None);
        }
        let line = self.start..end;
        self.start = end + 1;
        self.searched = self.start;
        Ok(Some(line))
    }
}

/// The server-sent events in the bytes of a streamed reply.
#[derive(Default)]
pub(crate) struct Events {
    lines: Lines,
    /// No more bytes come.
    ended: bool,
    /// What still comes is not read.
    done: bool,
}

impl Events {
    pub(crate) fn push(&mut self, chunk: &[u8]) {
        self.lines.push(chunk);
    }

    /// No more bytes come. A reply that ends without a final newline still ends in a line.
    pub(crate) fn finish(&mut self) {
        self.lines.push(b"\n");
        self.ended = true;
    }

    /// The reply is complete, whatever still comes.
    pub(crate) fn stop(&mut self) {
        self.done = true;
    }

    /// Whether the reply is complete once [`next`](Self::next) has nothing more.
    pub(crate) fn over(&self) -> bool {
        self.ended || self.done
    }

    /// The JSON of the next event, or `None` until more bytes come or the reply is complete, as it
    /// is after `[DONE]`. Blank lines and comments are skipped.
    pub(crate) fn next(&mut self) -> Result<Option<&[u8]>, LineTooLong> {
        while !self.done {
            let Some(line) = self.lines.take()? else {
                break;
            };
            match data(&self.lines.bytes[line.clone()]) {
                None => {}
                Some(b"[DONE]") => self.done = true,
                Some(_) => return Ok(data(&self.lines.bytes[line])),
            }
        }
        Ok(None)
    }
}

/// What follows `data:` in `line`, if anything does.
fn data(line: &[u8]) -> Option<&[u8]> {
    let data = line.trim_ascii().strip_prefix(b"data:")?.trim_ascii_start();
    (!data.is_empty()).then_some(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_and_their_limit_are_the_same_however_the_bytes_are_cut() {
        let full = "x".repeat(MAX_STREAMED);
        // (the bytes, the lengths of the lines taken, whether a line was too long)
        let cases = [
            ("a\n\nbc\r\nrest".to_owned(), vec![1, 0, 3], false),
            (format!("a\n{full}\nb\n"), vec![1, MAX_STREAMED, 1], false),
            (format!("a\n{full}x\nb\n"), vec![1], true),
            (format!("a\n{full}x"), vec![1], true),
        ];
        for (bytes, expected, too_long) in cases {
            for size in [1_000, 65_536, bytes.len()] {
                let mut lines = Lines::default();
                let mut taken = Vec::new();
                let mut failed = false;
                'bytes: for chunk in bytes.as_bytes().chunks(size) {
                    lines.push(chunk);
                    loop {
                        match lines.take() {
                            Ok(Some(line)) => taken.push(line.len()),
                            Ok(None) => break,
                            Err(LineTooLong) => {
                                failed = true;
                                break 'bytes;
                            }
                        }
                    }
                }
                assert_eq!((&taken, failed), (&expected, too_long), "chunks of {size}");
            }
        }
    }
}
