//! Owns buffered capture uploads to an OpenAI-compatible transcription endpoint.

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};
use tokio::sync::{Notify, mpsc};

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
        SecondaryError::BadResponse => (
            TranscriptionFailure::BadReply,
            format!(
                "{subject} returned an unreadable transcription. Nothing was delivered. Check the address and API key under Settings → Providers."
            ),
        ),
    };
    RecognizerError::Transcription { failure, message }
}

pub struct OpenAiSession {
    speech: SpeechSource,
    live: OpenAiLive,
    words: WordList,
    frames: Vec<Frame>,
    finished: bool,
    client: reqwest::Client,
    events: mpsc::UnboundedReceiver<Result<RecognizerEvent, RecognizerError>>,
    event_sender: Option<mpsc::UnboundedSender<Result<RecognizerEvent, RecognizerError>>>,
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
        let (sender, events) = mpsc::unbounded_channel();
        Ok(OpenAiSession {
            speech: self.speech.clone(),
            live: self.live.clone(),
            words: self.words.clone(),
            frames: Vec::new(),
            finished: false,
            client: self.client.clone(),
            events,
            event_sender: Some(sender),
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
            let Some(sender) = self.event_sender.take() else {
                return Err(RecognizerError::said(
                    "Speech transcription stopped unexpectedly.",
                ));
            };
            let language = Arc::clone(&self.language);
            let length_stop = Arc::clone(&self.length_stop);
            self.task = Some(tokio::spawn(async move {
                let started = Instant::now();
                let mut first_text = true;
                let mut deltas = 0_u32;
                let prompt = if words.is_empty() {
                    String::new()
                } else {
                    words.hint()
                };
                let result = request_audio(&client, &live, &frames, &prompt, |event| {
                    if matches!(event, RecognizerEvent::Partial(_)) {
                        deltas = deltas.saturating_add(1);
                        metrics.metric(Event::LiveSttDelta, "ok", None, serde_json::json!({}));
                    }
                    if first_text
                        && matches!(
                            event,
                            RecognizerEvent::Partial(_) | RecognizerEvent::Final(_)
                        )
                    {
                        first_text = false;
                        metrics.metric(
                            Event::LiveSttFirstText,
                            "ok",
                            Some(released_at.elapsed()),
                            serde_json::json!({}),
                        );
                    }
                    let _ = sender.send(Ok(event));
                })
                .await;
                let outcome = if result.is_ok() { "ok" } else { "error" };
                metrics.metric(
                    Event::LiveStt,
                    outcome,
                    Some(started.elapsed()),
                    serde_json::json!({
                        "model": live.settings.model(),
                        "request": live.request.name(),
                        "deltas": deltas,
                    }),
                );
                match result {
                    Ok(transcript) => {
                        *language.lock().unwrap_or_else(PoisonError::into_inner) =
                            transcript.language;
                        *length_stop.lock().unwrap_or_else(PoisonError::into_inner) =
                            transcript.length_stop;
                        if first_text {
                            metrics.metric(
                                Event::LiveSttFirstText,
                                "ok",
                                Some(released_at.elapsed()),
                                serde_json::json!({}),
                            );
                        }
                        let cleaned = whole_clip::clean(&transcript.text, &words);
                        if let Some(dropped) = cleaned.dropped {
                            whole_clip::record(&metrics, dropped, "openai_upload");
                        }
                        let _ = sender.send(Ok(RecognizerEvent::Final(cleaned.text.into())));
                    }
                    Err(error) => {
                        let _ = sender.send(Err(failure(&speech, &error)));
                    }
                }
            }));
        }
        match self.events.recv().await {
            Some(event) => event,
            None => Err(RecognizerError::said(
                "Speech transcription stopped unexpectedly. Nothing was delivered.",
            )),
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
