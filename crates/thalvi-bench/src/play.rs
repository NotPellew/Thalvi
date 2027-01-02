//! Plays a fixture into a recognizer session in real time, as the microphone and the engine would, and records
//! every transcript change with its time.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thalvi_desktop::engine::FINISH_LIMIT;
use thalvi_desktop::feed::Clip;
use thalvi_desktop::frame::{FRAME_SAMPLES, Frame};
use thalvi_desktop::recognizer::{Observation, RecognizerEvent, RecognizerSession};
use thalvi_desktop::vad::VadDetector;
use tokio::time::{Instant, sleep_until, timeout};

const FRAME: Duration = Duration::from_millis(80);
const MAX_FIXTURE: Duration = Duration::from_secs(60);
/// Silence after the last voiced frame before the scheduled endpoint: 0.64 s, the endpointer pause in whole frames.
const ENDPOINT_PAUSE_FRAMES: usize = 8;
/// The engine's release silence (`RELEASE_SILENCE_FRAMES` in the engine), 800 ms.
static RELEASE_SILENCE: [Frame; 10] = [[0; FRAME_SAMPLES]; 10];

/// One fixture WAV, named `<phrase>@<voice>.wav`, as microphone frames.
pub struct Fixture {
    pub name: String,
    pub phrase: String,
    frames: Vec<Frame>,
    /// Frames sent before the scheduled endpoint.
    stop: usize,
}

impl Fixture {
    /// Reads a PCM WAV the way Thalvi reads a file fed in place of the microphone.
    ///
    /// # Errors
    /// The file is misnamed, cannot be fed, or has no voiced frame.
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
        let frames = Clip::from_wav(path, MAX_FIXTURE)
            .map_err(|error| fail(&error.to_string()))?
            .into_frames();
        let mut vad = VadDetector::new();
        // The VAD adapts as it goes, so it hears the frames in order.
        let last = frames
            .iter()
            .enumerate()
            .filter_map(|(i, frame)| vad.speech(frame, false).then_some(i))
            .last()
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

/// One observation of the recognizer.
#[derive(Debug, Serialize, Deserialize)]
pub struct Record {
    /// Seconds from the first frame.
    pub at: f64,
    /// How much audio the recognizer had decoded; a server does not say.
    pub decoded: Option<Duration>,
    pub event: TranscriptEvent,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum TranscriptEvent {
    Partial(String),
    Final(String),
    Progress,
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
    /// Full hypotheses and the clock observations that drove them.
    pub partials: Vec<Record>,
    pub final_text: String,
}

/// The transcript so far: finished segments, the current partial, and every change with its time.
struct Transcript {
    start: Instant,
    finals: Vec<String>,
    partial: String,
    changes: Vec<Record>,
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

    fn take(&mut self, observation: Observation, silence: bool) -> bool {
        let at = self.start.elapsed().as_secs_f64();
        let (decoded, event) = match observation {
            Observation::Arrival(event) => (None, Some(event)),
            Observation::Decoded { position, event } => (Some(position), event),
        };
        let mut finished = false;
        let event = match event {
            Some(RecognizerEvent::Partial(text)) => {
                self.partial = text;
                TranscriptEvent::Partial(self.text())
            }
            Some(RecognizerEvent::Final(text)) => {
                self.finals.push(text.text().to_owned());
                self.partial.clear();
                finished = silence;
                TranscriptEvent::Final(self.text())
            }
            Some(RecognizerEvent::Ended) => {
                finished = true;
                TranscriptEvent::Progress
            }
            None => TranscriptEvent::Progress,
        };
        self.changes.push(Record { at, decoded, event });
        finished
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
            // A partial already waiting is timed before the next frame goes out.
            tokio::select! {
                biased;
                event = session.next_observation() => { transcript.take(event.map_err(failed)?, false); },
                () = sleep_until(due) => break,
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
            if transcript.take(session.next_observation().await.map_err(failed)?, silence) {
                return Ok::<_, String>(());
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
