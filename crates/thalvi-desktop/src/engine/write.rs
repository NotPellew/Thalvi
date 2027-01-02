//! Cleaning dictation and writing text through the writing model.

use std::future::Future;
use std::rc::Rc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{Mutex, watch};
use tokio::time::Instant;

use super::live::{cue_metric, newest};
use super::start::play_cue;
use super::{
    CaptureError, CaptureOutcome, Cleanup, CuePlayer, Engine, EngineState, Feedback, WakeDetector,
    millis, publish_state, until,
};
use crate::capture::{CaptureRequest, CaptureRoute, has_words};
use crate::chat::Chat;
use crate::cues::{Cue, Cues, Mic};
use crate::host::WindowApp;
use crate::metrics::{Event, Metrics};
use crate::recognizer::Recognizer;
use crate::writing::{self, Destination, Endpoint, Piece, Writing, WritingError};

/// How a step bounded by cancellation and a deadline ended.
enum Bounded<T> {
    Cancelled,
    TimedOut,
    Done(T),
}

/// When a writing call's first reasoning and first text arrived, counted from its start.
#[derive(Clone, Copy, Default)]
struct FirstPieces {
    reasoning: Option<Duration>,
    text: Option<Duration>,
}

impl FirstPieces {
    /// A timeout while the model had only reasoned is the model still thinking.
    fn explain(self, error: WritingError) -> WritingError {
        match (error, self.reasoning, self.text) {
            (WritingError::Timeout, Some(_), None) => WritingError::StillThinking,
            _ => error,
        }
    }
}

impl<T> Bounded<Result<T, WritingError>> {
    /// The step's value, or why it gave none: its error, a timeout, or `None` for a cancel.
    fn finish(self) -> Result<T, Option<WritingError>> {
        match self {
            Self::Cancelled => Err(None),
            Self::TimedOut => Err(Some(WritingError::Timeout)),
            Self::Done(done) => done.map_err(Some),
        }
    }
}

/// Polls `work` unless the user cancels or `deadline` passes first; cancellation wins a tie.
async fn bounded<T>(
    cancel: &mut watch::Receiver<u64>,
    deadline: Instant,
    work: impl Future<Output = T>,
) -> Bounded<T> {
    tokio::select! {
        biased;
        _ = cancel.changed() => Bounded::Cancelled,
        () = tokio::time::sleep_until(deadline) => Bounded::TimedOut,
        done = work => Bounded::Done(done),
    }
}

/// Puts one capture's words through the writing model, without the engine.
pub(super) struct Writer<C> {
    writing: Option<Writing>,
    chat: Option<Rc<Mutex<Chat>>>,
    http: reqwest::Client,
    /// The window the capture was bound to, for choosing a prompt.
    pub(super) window: Option<WindowApp>,
    cues: Rc<C>,
    cues_on: Cues,
    pub(super) metrics: Metrics,
    notice: Rc<dyn Fn(&str)>,
    status: Rc<dyn Fn(Feedback<'_>)>,
    state: watch::Sender<EngineState>,
    cancel: watch::Receiver<u64>,
    pub(super) cleanup: Cleanup,
}

impl<R, W, C> Engine<R, W, C>
where
    R: Recognizer + 'static,
    R::Session: 'static,
    W: WakeDetector,
    C: CuePlayer + 'static,
{
    /// A writer for the capture in progress that stops on a change of `cancel`. It takes along what
    /// the capture's cleanup came to so far.
    pub(super) fn writer(&mut self, cancel: watch::Receiver<u64>) -> Writer<C> {
        Writer {
            writing: self.writing.clone(),
            chat: self.chat.clone(),
            http: self.http.clone(),
            window: self.writing_window.clone(),
            cues: Rc::clone(&self.cues),
            cues_on: self.cues_on,
            metrics: self.recorder.metrics(),
            notice: Rc::clone(&self.notice),
            status: Rc::clone(&self.status),
            state: self.state.clone(),
            cancel,
            cleanup: std::mem::take(&mut self.cleanup),
        }
    }

    /// Whether there are words to send through the configured cleanup model.
    pub(super) fn cleans_dictation(&self, text: &str) -> bool {
        cleans(self.writing.as_ref(), text)
    }
}

fn cleans(writing: Option<&Writing>, text: &str) -> bool {
    writing.is_some_and(Writing::clean_dictation) && has_words(text)
}

impl<C: CuePlayer + 'static> Writer<C> {
    fn set_state(&self, next: &EngineState) {
        publish_state(&self.state, self.status.as_ref(), next);
    }

    /// Whether there are words to send through the configured cleanup model.
    pub(super) fn cleans(&self, text: &str) -> bool {
        cleans(self.writing.as_ref(), text)
    }

    /// Sends the text that would be delivered through the writing endpoint with the built-in
    /// cleanup prompt. The whole wait, including the endpoint becoming ready, is bounded by
    /// [`writing::CLEANUP_LIMIT`] from `decided` (the dictation final). A complete reply inside
    /// that limit is delivered instead; an error or the limit pastes the raw words and says so;
    /// a cancel pastes nothing.
    pub(super) async fn clean(
        &mut self,
        request: CaptureRequest,
        decided: Instant,
    ) -> CaptureOutcome {
        let raw = request.text.clone();
        let deadline = decided + writing::CLEANUP_LIMIT;
        let Some(settings) = self.writing.clone() else {
            return CaptureOutcome::Accepted(request);
        };
        let (endpoint, client) = match self.endpoint_by(&settings, Some(deadline)).await {
            Ok(endpoint) => endpoint,
            Err(None) => return self.cleanup_cancelled(request.route, raw).await,
            Err(Some(error)) => return self.cleanup_fell_back(request, error, decided, None),
        };
        if Instant::now() >= deadline {
            return self.cleanup_fell_back(request, WritingError::Timeout, decided, None);
        }
        self.set_state(&EngineState::CleaningUp);
        let started = Instant::now();
        let mut reply = match bounded(
            &mut self.cancel,
            deadline,
            endpoint.ask(&client, writing::CLEANUP_PROMPT, &raw),
        )
        .await
        {
            Bounded::Done(Ok(reply)) => reply,
            Bounded::Cancelled => return self.cleanup_cancelled(request.route, raw).await,
            Bounded::TimedOut => {
                return self.cleanup_fell_back(
                    request,
                    WritingError::Timeout,
                    decided,
                    Some(started),
                );
            }
            Bounded::Done(Err(error)) => {
                return self.cleanup_fell_back(request, error, decided, Some(started));
            }
        };
        let mut text = String::new();
        loop {
            match bounded(&mut self.cancel, deadline, reply.next()).await {
                Bounded::Done(Ok(Some(Piece::Text(piece)))) => text.push_str(&piece),
                Bounded::Done(Ok(Some(Piece::Thinking))) => {}
                Bounded::Done(Ok(None)) => break,
                Bounded::Cancelled => return self.cleanup_cancelled(request.route, raw).await,
                Bounded::TimedOut => {
                    return self.cleanup_fell_back(
                        request,
                        WritingError::Timeout,
                        decided,
                        Some(started),
                    );
                }
                Bounded::Done(Err(error)) => {
                    return self.cleanup_fell_back(request, error, decided, Some(started));
                }
            }
        }
        let cleaned = text.trim();
        if cleaned.is_empty() {
            return self.cleanup_fell_back(request, WritingError::Empty, decided, Some(started));
        }
        self.record_cleanup("cleaned", decided, Some(started));
        self.cleanup.record = Some(("cleaned".to_owned(), (cleaned != raw).then_some(raw)));
        CaptureOutcome::Accepted(CaptureRequest {
            route: request.route,
            text: cleaned.to_owned(),
        })
    }

    /// A cancel during cleanup pastes nothing. A paste has already played its accepted cue, so
    /// this plays the cancelled one without waiting on the cancel watch: that change was already
    /// consumed. A submit is cleaned before its confirmation, so no accepted cue has played and
    /// none is played here.
    async fn cleanup_cancelled(&mut self, route: CaptureRoute, raw: String) -> CaptureOutcome {
        if route == CaptureRoute::Submit {
            return CaptureOutcome::cancelled_with(raw);
        }
        let end = play_cue(
            &self.cues,
            self.cues_on,
            Cue::Cancelled,
            Mic::Muted,
            Instant::now(),
        )
        .await;
        cue_metric(&self.metrics, Event::EndCue, &end, end.outcome());
        if let Err(error) = &end.result {
            (self.notice)(&format!("{error} Nothing was pasted."));
        }
        CaptureOutcome::cancelled_with(raw)
    }

    /// The raw words, with a notice the caller shows beside the paste.
    fn cleanup_fell_back(
        &mut self,
        request: CaptureRequest,
        error: WritingError,
        decided: Instant,
        asked: Option<Instant>,
    ) -> CaptureOutcome {
        let reason = match error {
            // The shared timeout says 15 seconds, which is the explicit-write limit.
            WritingError::Timeout => {
                format!(
                    "The cleanup took longer than {} seconds.",
                    writing::CLEANUP_LIMIT.as_secs()
                )
            }
            other => other.to_string(),
        };
        let note = format!("Cleanup failed: {reason} — pasted as said");
        (self.notice)(&note);
        self.cleanup.note = Some(note);
        self.record_cleanup(error.kind(), decided, asked);
        self.cleanup.record = Some((format!("raw: {reason}"), None));
        CaptureOutcome::Accepted(request)
    }

    /// `model_ms` is the chat call's own latency, absent when no call was made; `perceived_ms`
    /// is from the dictation final (`decided`) until the text to paste is known.
    fn record_cleanup(&self, outcome: &str, decided: Instant, asked: Option<Instant>) {
        let Some(settings) = &self.writing else {
            return;
        };
        self.metrics.metric(
            Event::Cleanup,
            outcome,
            asked.map(|asked| asked.elapsed()),
            json!({
                "model": settings.model(),
                "model_ms": asked.map(|asked| millis(asked.elapsed())),
                "perceived_ms": millis(decided.elapsed()),
            }),
        );
    }

    /// Has the writing model put `words` into proper text and hands it on as a paste. Nothing is
    /// pasted unless text came back whole within [`writing::LIMIT`]: otherwise the words are kept
    /// for the clipboard with the reason, or, when the user cancels meanwhile, as cancelled.
    pub(super) async fn write(&mut self, words: String) -> CaptureOutcome {
        if !has_words(&words) {
            return CaptureOutcome::Accepted(CaptureRequest {
                route: CaptureRoute::Paste,
                text: words,
            });
        }
        let Some(settings) = self.writing.clone() else {
            return self.not_written(&words, Some(WritingError::NotSetUp), None);
        };
        let (endpoint, client) = match self.endpoint(&settings).await {
            Ok(endpoint) => endpoint,
            Err(stop) => return self.not_written(&words, stop, None),
        };
        self.set_state(&EngineState::Writing {
            text: String::new(),
        });
        let started = Instant::now();
        let deadline = started + writing::LIMIT;
        let mut first = FirstPieces::default();
        let mut text = String::new();
        let prompt = settings.prompt_for(&words, self.window.as_ref());
        let source = settings.prompt_source(&words, self.window.as_ref());
        let mut reply = match bounded(
            &mut self.cancel,
            deadline,
            endpoint.ask(&client, prompt, &words),
        )
        .await
        .finish()
        {
            Ok(reply) => reply,
            Err(stop) => {
                return self.not_written(&words, stop, Some((started, first, Some(source))));
            }
        };
        loop {
            match bounded(&mut self.cancel, deadline, reply.next())
                .await
                .finish()
            {
                Ok(Some(Piece::Thinking)) => {
                    if first.text.is_none() {
                        self.set_state(&EngineState::Thinking);
                    }
                    first.reasoning.get_or_insert_with(|| started.elapsed());
                }
                Ok(Some(Piece::Text(piece))) => {
                    first.text.get_or_insert_with(|| started.elapsed());
                    text.push_str(&piece);
                    self.set_state(&EngineState::Writing {
                        text: newest(&text).to_owned(),
                    });
                }
                Ok(None) => break,
                Err(stop) => {
                    let stop = stop.map(|error| first.explain(error));
                    return self.not_written(&words, stop, Some((started, first, Some(source))));
                }
            }
        }
        let written = text.trim();
        if written.is_empty() {
            return self.not_written(
                &words,
                Some(WritingError::Empty),
                Some((started, first, Some(source))),
            );
        }
        self.writing_metric("ok", started, first, Some(source));
        CaptureOutcome::Accepted(CaptureRequest {
            route: CaptureRoute::Paste,
            text: written.to_owned(),
        })
    }

    async fn endpoint<'a>(
        &mut self,
        writing: &'a Writing,
    ) -> Result<(std::borrow::Cow<'a, Endpoint>, reqwest::Client), Option<WritingError>> {
        self.endpoint_by(writing, None).await
    }

    /// [`Self::endpoint`], also giving up at `deadline` with [`WritingError::Timeout`]. A cancel
    /// still wins that tie. `None` waits as long as the runtime takes to become ready.
    async fn endpoint_by<'a>(
        &mut self,
        writing: &'a Writing,
        deadline: Option<Instant>,
    ) -> Result<(std::borrow::Cow<'a, Endpoint>, reqwest::Client), Option<WritingError>> {
        if let Destination::Manual(endpoint) = writing.destination() {
            return Ok((std::borrow::Cow::Borrowed(endpoint), self.http.clone()));
        }
        if matches!(writing.destination(), Destination::None) {
            return Err(Some(WritingError::NotSetUp));
        }
        let Some(chat) = self.chat.clone() else {
            return Err(Some(WritingError::NotInstalled));
        };
        // Another capture's words may be waiting for the same child to start.
        let mut chat = tokio::select! {
            biased;
            _ = self.cancel.changed() => return Err(None),
            () = until(deadline) => return Err(Some(WritingError::Timeout)),
            chat = chat.lock() => chat,
        };
        let state = &self.state;
        let status = self.status.as_ref();
        let started = Instant::now();
        let result = tokio::select! {
            biased;
            _ = self.cancel.changed() => {
                self.metrics.metric(Event::ChatLoad, "cancelled", Some(started.elapsed()), json!({"build": chat.build().name()}));
                return Err(None);
            }
            () = until(deadline) => return Err(Some(WritingError::Timeout)),
            result = chat.ready(|again| publish_state(state, status, &EngineState::StartingChat { again })) => result,
        };
        match result {
            Ok(ready) => {
                if let Some(took) = ready.started {
                    self.metrics.metric(
                        Event::ChatLoad,
                        "ok",
                        Some(took),
                        json!({"build": chat.build().name()}),
                    );
                }
                Ok((std::borrow::Cow::Owned(ready.endpoint), ready.client))
            }
            Err(failed) => {
                self.metrics.metric(
                    Event::ChatLoad,
                    failed.error.kind(),
                    failed.after,
                    json!({"build": chat.build().name()}),
                );
                Err(Some(failed.error))
            }
        }
    }

    fn writing_metric(
        &self,
        outcome: &str,
        started: Instant,
        first: FirstPieces,
        source: Option<writing::PromptSource>,
    ) {
        let Some(settings) = &self.writing else {
            return;
        };
        let mut fields = json!({
            "model": settings.model(),
            "first_token_ms": first.text.map(millis),
            "first_reasoning_ms": first.reasoning.map(millis),
        });
        if let Some(source) = source {
            fields["prompt_source"] = json!(source.as_str());
        }
        self.metrics
            .metric(Event::Writing, outcome, Some(started.elapsed()), fields);
    }

    /// The outcome of a writing call that gave no text: `error`, or a cancel when `None`.
    /// `call` is when the call started, what had arrived and which prompt was chosen, `None`
    /// when none was made.
    fn not_written(
        &self,
        words: &str,
        error: Option<WritingError>,
        call: Option<(Instant, FirstPieces, Option<writing::PromptSource>)>,
    ) -> CaptureOutcome {
        let outcome = error.map_or("cancelled", WritingError::kind);
        match call {
            Some((started, first, source)) => self.writing_metric(outcome, started, first, source),
            None => self
                .metrics
                .metric(Event::Writing, outcome, None, Value::Null),
        }
        match error {
            None => CaptureOutcome::cancelled_with(words.to_owned()),
            Some(error) => CaptureOutcome::Failed {
                error: CaptureError::Writing(error),
                recoverable_text: Some(words.to_owned()),
            },
        }
    }
}
