//! Plays a fixture into a recognizer session in real time, as the microphone and the engine would, and records
//! every transcript change with its time.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thalvi_desktop::engine::FINISH_LIMIT;
use thalvi_desktop::frame::{FRAME_SAMPLES, Frame, SAMPLE_RATE};
use thalvi_desktop::recognizer::{RecognizerEvent, RecognizerSession};
use thalvi_desktop::vad::VadDetector;
use tokio::time::{Instant, sleep_until, timeout};

const FRAME: Duration = Duration::from_millis(80);
/// Silence after the last voiced frame before the scheduled endpoint: the 0.65 s endpointer pause, in frames.
const ENDPOINT_PAUSE_FRAMES: usize = 8;
/// The engine's release silence (`RELEASE_SILENCE_FRAMES` in the engine), 800 ms.
static RELEASE_SILENCE: [Frame; 10] = [[0; FRAME_SAMPLES]; 10];

/// One fixture WAV, named `<phrase>@<voice>.wav`, cut into microphone frames.
pub struct Fixture {
    pub name: String,
    pub phrase: String,
    frames: Vec<Frame>,
    /// Frames sent before the scheduled endpoint.
    stop: usize,
}

impl Fixture {
    /// Reads a 16 kHz mono 16-bit PCM WAV.
    ///
    /// # Errors
    /// The file is unreadable, misnamed, not that format, or has no voiced frame.
    pub fn read(path: &Path) -> Result<Self, String> {
        let fail = |what: &str| format!("{}: {what}", path.display());
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| fail("no name"))?
            .to_owned();
        let phrase = name
            .split_once('@')
            .ok_or_else(|| fail("not named <phrase>@<voice>"))?
            .0
            .to_owned();
        let wav = std::fs::read(path).map_err(|error| fail(&error.to_string()))?;
        let chunk = |id: &[u8]| {
            let mut at = 12;
            while let Some(header) = wav.get(at..at + 8) {
                let size = usize::try_from(u32::from_le_bytes([
                    header[4], header[5], header[6], header[7],
                ]))
                .ok()?;
                if &header[..4] == id {
                    return wav.get(at + 8..at + 8 + size);
                }
                at += 8 + size + size % 2;
            }
            None
        };
        let format = chunk(b"fmt ").ok_or_else(|| fail("no fmt chunk"))?;
        let pcm = (format.get(..4), format.get(4..8), format.get(14..16));
        if pcm
            != (
                Some(&[1, 0, 1, 0][..]),
                Some(&SAMPLE_RATE.to_le_bytes()[..]),
                Some(&[16, 0][..]),
            )
        {
            return Err(fail("not 16 kHz mono 16-bit PCM"));
        }
        let mut samples: Vec<i16> = chunk(b"data")
            .ok_or_else(|| fail("no data chunk"))?
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| i16::from_le_bytes(*pair))
            .collect();
        samples.resize(samples.len().div_ceil(FRAME_SAMPLES) * FRAME_SAMPLES, 0);
        let frames = samples.as_chunks::<FRAME_SAMPLES>().0.to_vec();
        let mut vad = VadDetector::new();
        let last = (0..frames.len())
            .rfind(|&i| vad.speech(&frames[i], false))
            .ok_or_else(|| fail("no speech"))?;
        let stop = (last + 1 + ENDPOINT_PAUSE_FRAMES).min(frames.len());
        Ok(Self {
            name,
            phrase,
            frames,
            stop,
        })
    }
}

/// One fixture played once. Times are seconds from the first frame.
#[derive(Debug, Serialize, Deserialize)]
pub struct Run {
    pub recognizer: String,
    pub fixture: String,
    pub phrase: String,
    pub repeat: usize,
    /// The scheduled endpoint: when the last frame before it was sent and the release began.
    pub endpoint: f64,
    /// When the recognizer delivered the final, after decoding everything it was sent.
    pub final_at: f64,
    /// The whole transcript so far, every time it changed before the final.
    pub partials: Vec<(f64, String)>,
    pub final_text: String,
}

/// The transcript so far: finished segments, the current partial, and every change with its time.
struct Transcript {
    start: Instant,
    finals: Vec<String>,
    partial: String,
    changes: Vec<(f64, String)>,
}

impl Transcript {
    fn text(&self) -> String {
        let parts = self
            .finals
            .iter()
            .chain([&self.partial])
            .map(|part| part.trim());
        parts
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn take(&mut self, event: RecognizerEvent) {
        match event {
            RecognizerEvent::Partial(text) => self.partial = text,
            RecognizerEvent::Final(text) => {
                self.finals.push(text);
                self.partial.clear();
            }
            RecognizerEvent::Ended => return,
        }
        let text = self.text();
        if !text.is_empty() && self.changes.last().is_none_or(|(_, last)| *last != text) {
            self.changes
                .push((self.start.elapsed().as_secs_f64(), text));
        }
    }
}

fn failed(error: impl std::fmt::Display) -> String {
    error.to_string()
}

/// Plays `fixture` up to its scheduled endpoint at the microphone's pace, then releases the way the engine does
/// and waits for the final: `Ended` from a session that answers it, otherwise the first final after the release.
///
/// # Errors
/// The recognizer failed or gave no final within the engine's finish limit.
pub async fn play<S: RecognizerSession>(
    mut session: S,
    fixture: &Fixture,
    recognizer: &str,
    repeat: usize,
) -> Result<Run, String> {
    let start = Instant::now();
    let mut transcript = Transcript {
        start,
        finals: Vec::new(),
        partial: String::new(),
        changes: Vec::new(),
    };
    let mut due = start;
    for frame in &fixture.frames[..fixture.stop] {
        due += FRAME;
        loop {
            tokio::select! {
                () = sleep_until(due) => break,
                event = session.next_event() => transcript.take(event.map_err(failed)?),
            }
        }
        session.send_frame(frame).await.map_err(failed)?;
    }
    let endpoint = (due - start).as_secs_f64();
    session.hold_released();
    let silence = session.needs_release_silence();
    if silence {
        for frame in &RELEASE_SILENCE {
            session.send_frame(frame).await.map_err(failed)?;
        }
    }
    session.input_ended();
    let finished = timeout(FINISH_LIMIT, async {
        loop {
            match session.next_event().await.map_err(failed)? {
                RecognizerEvent::Ended => return Ok::<_, String>(()),
                RecognizerEvent::Final(text) if silence => {
                    transcript.finals.push(text);
                    transcript.partial.clear();
                    return Ok(());
                }
                event => transcript.take(event),
            }
        }
    })
    .await;
    let final_at = start.elapsed().as_secs_f64();
    session.close().await;
    finished.map_err(|_| "no final within the finish limit".to_owned())??;
    Ok(Run {
        recognizer: recognizer.to_owned(),
        fixture: fixture.name.clone(),
        phrase: fixture.phrase.clone(),
        repeat,
        endpoint,
        final_at,
        final_text: transcript.text(),
        partials: transcript.changes,
    })
}
