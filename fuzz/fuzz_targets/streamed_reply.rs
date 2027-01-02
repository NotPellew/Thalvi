//! A server's streamed reply into the writing and the transcription reader; what they read and how
//! they fail is the same however the network cut the bytes.
#![no_main]

use libfuzzer_sys::fuzz_target;
use thalvi_desktop::secondary::answer::Transcription;
use thalvi_desktop::secondary::{SecondaryError, Transcript};
use thalvi_desktop::writing::{Piece, Pieces, WritingError};

fn written(
    chunks: impl Iterator<Item = impl AsRef<[u8]>>,
) -> (Vec<Piece>, Result<(), WritingError>) {
    let (mut reply, mut read) = (Pieces::default(), Vec::new());
    let mut chunks = chunks.fuse();
    loop {
        match reply.read() {
            Ok(Some(piece)) => read.push(piece),
            Ok(None) if reply.over() => return (read, Ok(())),
            Ok(None) => match chunks.next() {
                Some(chunk) => reply.push(chunk.as_ref()),
                None => reply.finish(),
            },
            Err(error) => return (read, Err(error)),
        }
    }
}

fn transcribed(
    chunks: impl Iterator<Item = impl AsRef<[u8]>>,
) -> (Vec<String>, Result<Transcript, SecondaryError>) {
    let (mut reply, mut read) = (Transcription::default(), Vec::new());
    let mut chunks = chunks.fuse();
    loop {
        match reply.read().map(|piece| piece.map(str::to_owned)) {
            Ok(Some(piece)) => read.push(piece),
            Ok(None) if reply.over() => return (read, Ok(reply.into_transcript())),
            Ok(None) => match chunks.next() {
                Some(chunk) => reply.push(chunk.as_ref()),
                None => reply.finish(),
            },
            Err(error) => return (read, Err(error)),
        }
    }
}

fuzz_target!(|data: &[u8]| {
    let whole = || std::iter::once(data);
    for size in [1, 7, 64] {
        assert_eq!(
            written(data.chunks(size)),
            written(whole()),
            "chunks of {size}"
        );
        assert_eq!(
            transcribed(data.chunks(size)),
            transcribed(whole()),
            "chunks of {size}"
        );
    }
});
