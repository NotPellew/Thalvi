//! Owns buffered capture uploads to an OpenAI-compatible transcription endpoint.

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};
use tokio::sync::{Notify, mpsc, watch};

use crate::{
    frame::Frame,
    metrics::{Event, Metrics},
    phrases::WordList,
    recognizer::{
        FINAL_MARGIN, Recognizer, RecognizerError, RecognizerEvent, RecognizerSession,
        SpeechSource, TranscriptionFailure,
    },
    secondary::{Language, OpenAiLive, SecondaryError, request_audio, request_timeout},
    whole_clip,
};

/// Shows the text so far of an upload while its reply streams in.
pub(crate) struct Previews {
    /// All of it. A capture that reads late finds the newest text, and nothing waits for it.
    text: watch::Sender<String>,
    metrics: Metrics,
    released_at: Instant,
    deltas: u32,
}

impl Previews {
    /// Adds `piece` to the text shown.
    pub(crate) fn add(&mut self, piece: &str) {
        self.metrics
            .metric(Event::LiveSttDelta, "ok", None, serde_json::json!({}));
        if self.deltas == 0 {
            self.first_text();
        }
        self.deltas = self.deltas.saturating_add(1);
        self.text.send_modify(|text| text.push_str(piece));
    }

    fn first_text(&self) {
        self.metrics.metric(
            Event::LiveSttFirstText,
            "ok",
            Some(self.released_at.elapsed()),
            serde_json::json!({}),
        );
    }
}

pub struct OpenAiRecognizer {
    speech: SpeechSource,
    live: OpenAiLive,
    words: WordList,
    client: reqwest::Client,
    metrics: Metrics,
}

impl OpenAiRecognizer {
    #[must_use]
    pub fn new(
        name: &str,
        live: OpenAiLive,
        client: reqwest::Client,
        metrics: Metrics,
        words: &WordList,
    ) -> Self {
        let speech = SpeechSource::direct(name, live.settings.address().to_owned());
        Self {
            speech,
            live,
            words: words.clone(),
            client,
            metrics,
        }
    }
}

fn failure(speech: &SpeechSource, error: &SecondaryError) -> RecognizerError {
    let subject = speech.subject();
    let (failure, message) = match error {
        SecondaryError::Certificate(problem) => {
            return RecognizerError::Certificate {
                speech: speech.clone(),
                problem: *problem,
            };
        }
        SecondaryError::Timeout => (
            TranscriptionFailure::Timeout,
            format!(
                "{subject} took too long to transcribe this capture. Nothing was delivered. Check the address and API key under Settings → Providers."
            ),
        ),
        SecondaryError::Unreachable => (
            TranscriptionFailure::Unreachable,
            format!(
                "{subject} could not be reached. Nothing was delivered. Check the address and API key under Settings → Providers."
            ),
        ),
        SecondaryError::Status(code) => (
            TranscriptionFailure::HttpStatus,
            format!(
                "{subject} returned HTTP {code}. Nothing was delivered. Check the address and API key under Settings → Providers."
            ),
        ),
        SecondaryError::ServerError => (
            TranscriptionFailure::ServerError,
            format!(
                "{subject} reported an error while transcribing. Nothing was delivered. Check the server's log."
            ),
        ),
        SecondaryError::TooLong => (
            TranscriptionFailure::BadReply,
            format!(
                "{subject} sent more text than a dictation can have. Nothing was delivered. Check the server's log."
            ),
        ),
        SecondaryError::BadResponse => (
            TranscriptionFailure::BadReply,
            format!(
                "{subject} returned an unreadable transcription. Nothing was delivered. Check the address and API key under Settings → Providers."
            ),
        ),
    };
    RecognizerError::Transcription { failure, message }
}

type AnswerSender = mpsc::Sender<Result<RecognizerEvent, RecognizerError>>;

pub struct OpenAiSession {
    speech: SpeechSource,
    live: OpenAiLive,
    words: WordList,
    frames: Vec<Frame>,
    finished: bool,
    client: reqwest::Client,
    preview: watch::Receiver<String>,
    /// The final or the failure, once.
    answer: mpsc::Receiver<Result<RecognizerEvent, RecognizerError>>,
    senders: Option<(watch::Sender<String>, AnswerSender)>,
    started: bool,
    released_at: Option<Instant>,
    metrics: Metrics,
    task: Option<tokio::task::JoinHandle<()>>,
    finished_signal: Notify,
    language: Arc<Mutex<Option<Language>>>,
    length_stop: Arc<Mutex<bool>>,
}

impl Recognizer for OpenAiRecognizer {
    type Session = OpenAiSession;

    #[expect(
        clippy::unused_async_trait_impl,
        reason = "Connecting only creates the in-memory session state."
    )]
    async fn connect(&self) -> Result<Self::Session, RecognizerError> {
        let (preview_sender, preview) = watch::channel(String::new());
        let (answer_sender, answer) = mpsc::channel(1);
        Ok(OpenAiSession {
            speech: self.speech.clone(),
            live: self.live.clone(),
            words: self.words.clone(),
            frames: Vec::new(),
            finished: false,
            client: self.client.clone(),
            preview,
            answer,
            senders: Some((preview_sender, answer_sender)),
            started: false,
            released_at: None,
            metrics: self.metrics.clone(),
            task: None,
            finished_signal: Notify::new(),
            language: Arc::new(Mutex::new(None)),
            length_stop: Arc::new(Mutex::new(false)),
        })
    }
}

impl RecognizerSession for OpenAiSession {
    fn buffers_audio(&self) -> bool {
        true
    }

    fn final_wait(&self) -> Duration {
        request_timeout(self.frames.len()) + FINAL_MARGIN
    }

    #[expect(
        clippy::unused_async_trait_impl,
        reason = "Finishing only updates buffered capture state."
    )]
    async fn finish_audio(&mut self) -> Result<(), RecognizerError> {
        self.finished = true;
        self.released_at = Some(Instant::now());
        self.finished_signal.notify_one();
        Ok(())
    }

    fn language(&self) -> Option<Language> {
        *self.language.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn length_stop(&self) -> bool {
        *self
            .length_stop
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    #[expect(
        clippy::unused_async_trait_impl,
        reason = "Frames are buffered locally without I/O."
    )]
    async fn send_frame(&mut self, frame: &Frame) -> Result<(), RecognizerError> {
        self.frames.push(*frame);
        Ok(())
    }

    async fn next_event(&mut self) -> Result<RecognizerEvent, RecognizerError> {
        if !self.finished {
            self.finished_signal.notified().await;
        }
        if !self.started {
            self.started = true;
            let client = self.client.clone();
            let speech = self.speech.clone();
            let live = self.live.clone();
            let words = self.words.clone();
            let frames = self.frames.clone();
            let metrics = self.metrics.clone();
            let released_at = self.released_at.unwrap_or_else(Instant::now);
            let Some((text, answer)) = self.senders.take() else {
                return Err(RecognizerError::said(
                    "Speech transcription stopped unexpectedly.",
                ));
            };
            let language = Arc::clone(&self.language);
            let length_stop = Arc::clone(&self.length_stop);
            self.task = Some(tokio::spawn(async move {
                let started = Instant::now();
                let mut previews = Previews {
                    text,
                    metrics: metrics.clone(),
                    released_at,
                    deltas: 0,
                };
                let prompt = if words.is_empty() {
                    String::new()
                } else {
                    words.hint()
                };
                let result = request_audio(&client, &live, &frames, &prompt, &mut previews).await;
                let outcome = if result.is_ok() { "ok" } else { "error" };
                metrics.metric(
                    Event::LiveStt,
                    outcome,
                    Some(started.elapsed()),
                    serde_json::json!({
                        "model": live.settings.model(),
                        "request": live.request.name(),
                        "deltas": previews.deltas,
                    }),
                );
                let said = match result {
                    Ok(transcript) => {
                        *language.lock().unwrap_or_else(PoisonError::into_inner) =
                            transcript.language;
                        *length_stop.lock().unwrap_or_else(PoisonError::into_inner) =
                            transcript.length_stop;
                        if previews.deltas == 0 {
                            previews.first_text();
                        }
                        let cleaned = whole_clip::clean(&transcript.text, &words);
                        if let Some(dropped) = cleaned.dropped {
                            whole_clip::record(&metrics, dropped, "openai_upload");
                        }
                        Ok(RecognizerEvent::Final(cleaned.text))
                    }
                    Err(error) => Err(failure(&speech, &error)),
                };
                // There is room: this is the only answer ever sent.
                let _ = answer.try_send(said);
            }));
        }
        tokio::select! {
            biased;
            Ok(()) = self.preview.changed() => {
                Ok(RecognizerEvent::Partial(self.preview.borrow_and_update().clone()))
            }
            answer = self.answer.recv() => {
                // A preview that came between the two polls is older than the answer.
                self.preview.mark_unchanged();
                answer.unwrap_or_else(|| {
                    Err(RecognizerError::said(
                        "Speech transcription stopped unexpectedly. Nothing was delivered.",
                    ))
                })
            }
        }
    }

    #[expect(
        clippy::unused_async_trait_impl,
        reason = "Cancellation only aborts the local upload task."
    )]
    async fn cancel(self) {
        if let Some(task) = self.task {
            task.abort();
        }
    }
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "Closing only aborts the local upload task."
    )]
    async fn close(self) {
        if let Some(task) = self.task {
            task.abort();
        }
    }
}
