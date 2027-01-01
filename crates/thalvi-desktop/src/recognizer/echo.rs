//! A recognizer for tests that answers from the audio it is sent: each stretch of voiced frames becomes one word that names the stretch.
//!
//! A frame is voiced when any sample after the first is not zero, and its first sample names the
//! stretch (see [`marked`]); a frame of zeros is silence.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;

use super::{Recognizer, RecognizerError, RecognizerEvent, RecognizerSession};
use crate::frame::Frame;

/// The word the echo answers for the stretch named `stretch`.
#[must_use]
pub fn word(stretch: i16) -> String {
    format!("w{stretch}")
}

/// `frame` as one frame of the stretch named `stretch`; `frame` must hold some sound after its first sample.
#[must_use]
pub fn marked(mut frame: Frame, stretch: i16) -> Frame {
    frame[0] = stretch;
    frame
}

fn stretch_of(frame: &Frame) -> Option<i16> {
    frame[1..]
        .iter()
        .any(|sample| *sample != 0)
        .then_some(frame[0])
}

/// How the echo takes audio.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// Words come back while the audio goes in, and the end of the input is answered with [`RecognizerEvent::Ended`].
    Streaming,
    /// The words come back as one final after the audio has ended.
    Buffered,
    /// A streaming server: words come back while the audio goes in, the release needs silence to
    /// flush the last stretch, and the session never says it is behind or answers [`RecognizerEvent::Ended`].
    Server,
}

/// What the engine asked of a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EchoCall {
    /// A frame, with the stretch it carries, if voiced.
    Frame(Option<i16>),
    HoldReleased,
    InputEnded,
    FinishAudio,
    Cancel,
    Close,
}

/// One call on one session, when it came.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Logged {
    /// Which of the recognizer's sessions, from 0.
    pub session: usize,
    pub at: Instant,
    pub call: EchoCall,
}

struct Shared {
    calls: Mutex<Vec<Logged>>,
    sessions: AtomicUsize,
    /// Answers wait while this is true.
    held: watch::Sender<bool>,
    fails: AtomicBool,
}

/// Test-side handle of an [`EchoRecognizer`].
#[derive(Clone)]
pub struct EchoControl(Arc<Shared>);

impl EchoControl {
    /// Every call on every session so far, in order.
    pub fn calls(&self) -> Vec<Logged> {
        self.0
            .calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Keeps every answer back until [`release_answers`](Self::release_answers).
    pub fn hold_answers(&self) {
        self.0.held.send_replace(true);
    }

    pub fn release_answers(&self) {
        self.0.held.send_replace(false);
    }

    /// Whether answers are being kept back.
    pub fn holding_answers(&self) -> bool {
        *self.0.held.borrow()
    }

    /// From now on a session that has taken audio answers with an error instead of words.
    pub fn fail(&self) {
        self.0.fails.store(true, Ordering::Relaxed);
    }
}

/// A recognizer that connects after a delay and answers each frame a while after it is sent.
pub struct EchoRecognizer {
    shape: Shape,
    connect: Duration,
    lag: Duration,
    shared: Arc<Shared>,
}

impl EchoRecognizer {
    /// Connects after `connect`; what it hears is answered `lag` later.
    #[must_use]
    pub fn new(shape: Shape, connect: Duration, lag: Duration) -> (Self, EchoControl) {
        let shared = Arc::new(Shared {
            calls: Mutex::new(Vec::new()),
            sessions: AtomicUsize::new(0),
            held: watch::channel(false).0,
            fails: AtomicBool::new(false),
        });
        (
            Self {
                shape,
                connect,
                lag,
                shared: Arc::clone(&shared),
            },
            EchoControl(shared),
        )
    }
}

impl Recognizer for EchoRecognizer {
    type Session = EchoSession;

    async fn connect(&self) -> Result<EchoSession, RecognizerError> {
        tokio::time::sleep(self.connect).await;
        Ok(EchoSession {
            shared: Arc::clone(&self.shared),
            id: self.shared.sessions.fetch_add(1, Ordering::Relaxed),
            shape: self.shape,
            lag: self.lag,
            voice: Voice::default(),
            finals: Vec::new(),
            queue: VecDeque::new(),
            released: false,
            touched: false,
            failed: false,
        })
    }
}

/// The stretch being heard, and the events its frames make.
#[derive(Default)]
struct Voice {
    open: Option<i16>,
}

impl Voice {
    /// A stretch's first frame is a partial; the first frame that is not its own is its final.
    fn hear(&mut self, frame: Option<i16>) -> Vec<RecognizerEvent> {
        let mut events = Vec::new();
        if self.open == frame {
            return events;
        }
        events.extend(self.end());
        if let Some(stretch) = frame {
            self.open = Some(stretch);
            events.push(RecognizerEvent::Partial(word(stretch)));
        }
        events
    }

    fn end(&mut self) -> Option<RecognizerEvent> {
        self.open
            .take()
            .map(|stretch| RecognizerEvent::Final(word(stretch).into()))
    }
}

/// What a frame, or the end of the input, will make the session say, and when.
struct Answer {
    due: Instant,
    event: Option<RecognizerEvent>,
    /// Whether it answers audio from before the release, or the end of it.
    owed: bool,
}

/// The stream an [`EchoRecognizer`] hands out.
pub struct EchoSession {
    shared: Arc<Shared>,
    id: usize,
    shape: Shape,
    lag: Duration,
    voice: Voice,
    /// What a buffered session will answer: the finals its stretches made.
    finals: Vec<String>,
    queue: VecDeque<Answer>,
    released: bool,
    touched: bool,
    failed: bool,
}

impl EchoSession {
    fn log(&self, call: EchoCall) {
        self.shared
            .calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Logged {
                session: self.id,
                at: Instant::now(),
                call,
            });
    }

    fn answer(&mut self, event: Option<RecognizerEvent>, owed: bool) {
        self.queue.push_back(Answer {
            due: Instant::now() + self.lag,
            event,
            owed,
        });
    }
}

impl RecognizerSession for EchoSession {
    fn buffers_audio(&self) -> bool {
        self.shape == Shape::Buffered
    }

    fn needs_release_silence(&self) -> bool {
        self.shape == Shape::Server
    }

    fn final_completes_input(&self) -> bool {
        self.shape != Shape::Server && !self.behind()
    }

    /// Whether audio from before the release, or the end of it, has not been answered.
    fn behind(&self) -> bool {
        if self.shape == Shape::Server {
            return false;
        }
        let now = Instant::now();
        self.released
            && self
                .queue
                .iter()
                .any(|answer| answer.owed && (answer.event.is_some() || answer.due > now))
    }

    fn hold_released(&mut self) {
        self.log(EchoCall::HoldReleased);
        self.released = true;
    }

    fn input_ended(&mut self) {
        self.log(EchoCall::InputEnded);
        self.touched = true;
        if self.shape == Shape::Server {
            return;
        }
        if let Some(last) = self.voice.end() {
            self.answer(Some(last), true);
        }
        self.answer(Some(RecognizerEvent::Ended), true);
    }

    fn finish_audio(&mut self) -> impl Future<Output = Result<(), RecognizerError>> + Send {
        self.log(EchoCall::FinishAudio);
        self.touched = true;
        self.finals.extend(self.voice.end().map(text_of));
        let text = self.finals.join(" ");
        self.answer(Some(RecognizerEvent::Final(text.into())), false);
        std::future::ready(Ok(()))
    }

    fn send_frame(
        &mut self,
        frame: &Frame,
    ) -> impl Future<Output = Result<(), RecognizerError>> + Send {
        let stretch = stretch_of(frame);
        self.log(EchoCall::Frame(stretch));
        self.touched = true;
        let events = self.voice.hear(stretch);
        if self.shape == Shape::Buffered {
            self.finals.extend(
                events
                    .into_iter()
                    .filter(|event| matches!(event, RecognizerEvent::Final(_)))
                    .map(text_of),
            );
        } else if events.is_empty() {
            self.answer(None, !self.released);
        } else {
            for event in events {
                self.answer(Some(event), !self.released);
            }
        }
        std::future::ready(Ok(()))
    }

    async fn next_event(&mut self) -> Result<RecognizerEvent, RecognizerError> {
        loop {
            if self.shared.fails.load(Ordering::Relaxed) && self.touched {
                if !self.failed {
                    self.failed = true;
                    return Err(RecognizerError::said(
                        "The echo recognizer was made to fail.",
                    ));
                }
                return std::future::pending().await;
            }
            let Some(due) = self.queue.front().map(|answer| answer.due) else {
                return std::future::pending().await;
            };
            tokio::time::sleep_until(due).await;
            let _ = self.shared.held.subscribe().wait_for(|held| !*held).await;
            if let Some(Answer {
                event: Some(event), ..
            }) = self.queue.pop_front()
            {
                return Ok(event);
            }
        }
    }

    fn cancel(self) -> impl Future<Output = ()> + Send {
        self.log(EchoCall::Cancel);
        std::future::ready(())
    }

    fn close(self) -> impl Future<Output = ()> + Send {
        self.log(EchoCall::Close);
        std::future::ready(())
    }
}

fn text_of(event: RecognizerEvent) -> String {
    match event {
        RecognizerEvent::Partial(text) => text,
        RecognizerEvent::Final(text) => text.text().to_owned(),
        RecognizerEvent::Ended => String::new(),
    }
}
