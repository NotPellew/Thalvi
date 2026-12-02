//! Stretches of speech end when the speaker is silent, and never before the words already spoken are in.

#![cfg(test)]

use std::sync::Arc;

use thalvi_desktop::frame::{FRAME_SAMPLES, Frame};
use thalvi_desktop::local::SpeechStream;
use thalvi_desktop::recognizer::{Heard, RecognizerError, RecognizerEvent, TokenFrames};
use thalvi_desktop::segments::{FrameDecoder, Segments};

/// Blank encoder frames after speech that end a stretch.
const ENDPOINT: usize = 4;
/// Frames between a word being spoken and the model emitting it.
const LAG: usize = 3;
const GHOST: usize = 99;
/// Silence the look-ahead is asked to find words in.
const LOOKAHEAD: usize = 3_000;

/// Emits each scripted word `LAG` frames after it was spoken; the look-ahead finds the words
/// spoken but not yet emitted, or a word that never comes when `ghost` is set.
struct Fake {
    spoken: Vec<(usize, usize)>,
    ghost: bool,
    frame: usize,
}

impl FrameDecoder for Fake {
    fn push(&mut self, samples: &[f32]) -> Result<Vec<Vec<usize>>, RecognizerError> {
        assert_eq!(
            samples.len(),
            FRAME_SAMPLES,
            "only the live frames are pushed"
        );
        let now = self.frame;
        self.frame += 1;
        Ok(vec![
            self.spoken
                .iter()
                .filter(|(at, _)| at + LAG == now)
                .map(|(_, token)| *token)
                .collect(),
        ])
    }

    fn lookahead(&self, silence: &[f32]) -> Result<Vec<Vec<usize>>, RecognizerError> {
        assert_eq!(
            silence.len(),
            LOOKAHEAD,
            "the look-ahead is as long as the model needs"
        );
        let now = self.frame;
        let mut found: Vec<usize> = self
            .spoken
            .iter()
            .filter(|(at, _)| *at < now && at + LAG >= now)
            .map(|(_, token)| *token)
            .collect();
        if self.ghost {
            found.push(GHOST);
        }
        Ok(vec![found])
    }

    fn next_segment(&mut self) {}
}

/// Runs `frames` live frames of audio and returns the events with the frame each came at.
fn run(spoken: &[(usize, usize)], ghost: bool, frames: usize) -> Vec<(usize, RecognizerEvent)> {
    let pieces: Arc<Vec<String>> = Arc::new(
        ["\u{2581}one", "\u{2581}two", "\u{2581}three"]
            .iter()
            .map(|piece| (*piece).to_owned())
            .chain(std::iter::repeat_n("\u{2581}ghost".to_owned(), 97))
            .collect(),
    );
    let fake = Fake {
        spoken: spoken.to_vec(),
        ghost,
        frame: 0,
    };
    let mut segments = Segments::new(fake, pieces, ENDPOINT, LOOKAHEAD);
    let frame: Frame = [0; FRAME_SAMPLES];
    (0..frames)
        .flat_map(|at| {
            segments
                .accept(&frame)
                .expect("frame is accepted")
                .into_iter()
                .map(move |event| (at, event))
        })
        .collect()
}

fn finals(events: &[(usize, RecognizerEvent)]) -> Vec<(usize, &str, Option<TokenFrames>)> {
    events
        .iter()
        .filter_map(|(at, event)| match event {
            RecognizerEvent::Final(text) => Some((*at, text.text(), text.frames())),
            RecognizerEvent::Partial(_) | RecognizerEvent::Ended => None,
        })
        .collect()
}

#[test]
fn a_stretch_ends_in_a_final_with_the_words_the_look_ahead_still_held() {
    for (case, spoken, ghost, frames, expected) in [
        (
            "silence ends a stretch as soon as the model has nothing more for it: \"one\" is emitted at frame 3, and its own frame and three blanks make four at frame 6",
            &[(0, 0)][..],
            false,
            12,
            &[(6, "one", TokenFrames::new(3, 3))][..],
        ),
        (
            "a word spoken as the endpoint falls is in the final: \"two\" is spoken at frame 6, still in the look-ahead when the endpoint is reached, and arrives at frame 9",
            &[(0, 0), (6, 1)],
            false,
            20,
            &[(12, "one two", TokenFrames::new(3, 9))],
        ),
        (
            "words after a long pause start the next stretch",
            &[(0, 0), (14, 1)],
            false,
            30,
            &[
                (6, "one", TokenFrames::new(3, 3)),
                (20, "two", TokenFrames::new(17, 17)),
            ],
        ),
        (
            "words the look-ahead promised but never came delay the final only briefly",
            &[(0, 0)],
            true,
            20,
            &[(10, "one", TokenFrames::new(3, 3))],
        ),
    ] {
        let events = run(spoken, ghost, frames);
        assert_eq!(finals(&events), expected, "{case}");
    }
}

#[test]
fn end_input_flushes_words_held_in_the_look_ahead_without_trailing_silence() {
    let pieces: Arc<Vec<String>> = Arc::new(vec!["\u{2581}one".to_owned()]);
    let fake = Fake {
        spoken: vec![(0, 0)],
        ghost: false,
        frame: 0,
    };
    let mut segments = Segments::new(fake, pieces, ENDPOINT, LOOKAHEAD);
    let frame: Frame = [0; FRAME_SAMPLES];
    assert_eq!(segments.accept(&frame).expect("frame is accepted"), []);
    assert_eq!(
        segments.end_input().expect("end flushes look-ahead"),
        [RecognizerEvent::Final(Heard::new(
            "one",
            TokenFrames::new(1, 1)
        ))]
    );
}

struct Fused {
    lookaheads: Arc<std::sync::atomic::AtomicUsize>,
    pending_checks: Arc<std::sync::atomic::AtomicUsize>,
    combined: Arc<std::sync::atomic::AtomicUsize>,
    step: usize,
}

impl FrameDecoder for Fused {
    fn push(&mut self, _samples: &[f32]) -> Result<Vec<Vec<usize>>, RecognizerError> {
        let at = self.step;
        self.step += 1;
        Ok(vec![if at == 0 { vec![0] } else { vec![] }])
    }

    fn lookahead(&self, _silence: &[f32]) -> Result<Vec<Vec<usize>>, RecognizerError> {
        self.lookaheads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(vec![])
    }

    fn has_pending(&self, _silence: &[f32]) -> Result<bool, RecognizerError> {
        self.pending_checks
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(false)
    }

    fn push_and_lookahead(
        &mut self,
        samples: &[f32],
        silence: &[f32],
    ) -> Option<Result<Vec<Vec<usize>>, RecognizerError>> {
        assert_eq!(samples.len(), 2 * FRAME_SAMPLES);
        assert_eq!(silence.len(), LOOKAHEAD);
        self.combined
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Some(Ok(vec![vec![1]]))
    }

    fn next_segment(&mut self) {}
}

#[test]
fn finish_batch_and_endpoint_checks_use_the_decoders_single_pass_hooks() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let lookaheads = Arc::new(AtomicUsize::new(0));
    let pending_checks = Arc::new(AtomicUsize::new(0));
    let combined = Arc::new(AtomicUsize::new(0));
    let pieces = Arc::new(vec!["\u{2581}one".to_owned(), "\u{2581}two".to_owned()]);
    let mut segments = Segments::new(
        Fused {
            lookaheads: Arc::clone(&lookaheads),
            pending_checks: Arc::clone(&pending_checks),
            combined: Arc::clone(&combined),
            step: 0,
        },
        pieces,
        ENDPOINT,
        LOOKAHEAD,
    );
    let frame: Frame = [0; FRAME_SAMPLES];
    let mut saw_final = Vec::new();
    for _ in 0..4 {
        saw_final.extend(segments.accept(&frame).expect("frame"));
    }
    assert!(saw_final.contains(&RecognizerEvent::Final(Heard::new(
        "one",
        TokenFrames::new(0, 0)
    ))));
    assert_eq!(pending_checks.load(Ordering::SeqCst), 1);
    assert_eq!(
        lookaheads.load(Ordering::SeqCst),
        0,
        "endpointing uses has_pending without calling lookahead"
    );

    let finished = segments
        .finish_batch(&[frame, frame])
        .expect("fused supported")
        .expect("fused succeeds");
    assert_eq!(
        finished,
        [RecognizerEvent::Final(Heard::new(
            "two",
            TokenFrames::new(4, 4)
        ))]
    );
    assert_eq!(combined.load(Ordering::SeqCst), 1);
    assert_eq!(lookaheads.load(Ordering::SeqCst), 0);
}
