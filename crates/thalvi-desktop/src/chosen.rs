//! Owns the choice of recognizer that the active live entry makes.

mod preview;

use std::fmt;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;

use crate::config::DesktopConfig;
use crate::device::{Adapters, Device, Step};
use crate::entries::LiveKind;
use crate::frame::Frame;
use crate::local::{LocalRecognizer, LocalSession, ModelSource};
use crate::metrics::Metrics;
use crate::models::ModelStore;
use crate::openai_live::{OpenAiRecognizer, OpenAiSession};
use crate::realtime::{RealtimeRecognizer, RealtimeSession};
use crate::recognizer::{
    Observation, Recognizer, RecognizerError, RecognizerEvent, RecognizerSession, SpeechSource,
};
use crate::secondary::Language;
use crate::transducer::{SpeechChoice, TransducerSource};
use crate::whisper::{Launcher, ProcessLauncher, WhisperRecognizer, WhisperSession};

/// A model unloaded to free memory, which the next dictation loads again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unloaded {
    /// How long reading it from disk took the last time.
    pub reload: Duration,
}

impl fmt::Display for Unloaded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unloaded to free memory \u{2014} loads on your next dictation (about {:.0} s)",
            self.reload.as_secs_f64().ceil().max(1.0)
        )
    }
}

/// A recognizer whose model loads on this computer, which can be loaded ahead of the first dictation.
pub trait Preload: Send + Sync {
    /// The name that labels the model in metrics.
    fn name(&self) -> &str;

    /// What the load in progress is doing; [`Step::Reading`] while none runs.
    fn steps(&self) -> watch::Receiver<Step>;

    /// Where the model runs now, or `None` when it is not loaded.
    fn device(&self) -> Option<Device>;

    /// Fetches and loads the model now instead of at the first dictation; later calls are free.
    fn load(&self) -> Pin<Box<dyn Future<Output = Result<(), RecognizerError>> + Send + '_>>;

    /// That the model was unloaded to free memory, until it loads again.
    fn unloaded(&self) -> Option<Unloaded>;

    /// Drops a loaded model to free its memory. Says whether there was one.
    fn unload(&self) -> bool;

    /// Whether the model should be loaded and is not: not yet, failed to load, or lost to an error.
    fn missing(&self) -> bool {
        self.device().is_none() && self.unloaded().is_none()
    }
}

impl<P: Preload + ?Sized> Preload for Arc<P> {
    fn name(&self) -> &str {
        (**self).name()
    }

    fn steps(&self) -> watch::Receiver<Step> {
        (**self).steps()
    }

    fn device(&self) -> Option<Device> {
        (**self).device()
    }

    fn load(&self) -> Pin<Box<dyn Future<Output = Result<(), RecognizerError>> + Send + '_>> {
        (**self).load()
    }

    fn unloaded(&self) -> Option<Unloaded> {
        (**self).unloaded()
    }

    fn unload(&self) -> bool {
        (**self).unload()
    }
}

impl<S: ModelSource> Preload for LocalRecognizer<S> {
    fn name(&self) -> &str {
        Self::name(self)
    }

    fn steps(&self) -> watch::Receiver<Step> {
        Self::steps(self)
    }

    fn device(&self) -> Option<Device> {
        Self::device(self)
    }

    fn load(&self) -> Pin<Box<dyn Future<Output = Result<(), RecognizerError>> + Send + '_>> {
        Box::pin(Self::load(self))
    }

    fn unloaded(&self) -> Option<Unloaded> {
        Self::unloaded(self)
    }

    fn unload(&self) -> bool {
        Self::unload(self)
    }
}

/// The recognizer a config asks for.
pub struct Chosen {
    active: Dictation,
    preview: Option<Arc<LocalRecognizer<preview::Installed>>>,
    store: ModelStore,
    metrics: Metrics,
}

enum Dictation {
    Realtime(RealtimeRecognizer),
    OpenAi(OpenAiRecognizer),
    Local {
        recognizer: Arc<LocalRecognizer<TransducerSource>>,
        speech: SpeechSource,
    },
    Whisper {
        recognizer: Arc<WhisperRecognizer>,
        speech: SpeechSource,
    },
}

/// An open recognition of any kind.
pub enum ChosenSession<L: Launcher = ProcessLauncher> {
    Realtime(Box<RealtimeSession>),
    OpenAi(Box<OpenAiSession>),
    Local(LocalSession, SpeechSource),
    Whisper(Box<WhisperSession<L>>, SpeechSource),
}

impl Chosen {
    /// Prepare dictation and, when needed, warm a separate local model for audio keys.
    pub async fn new(
        config: &DesktopConfig,
        store: ModelStore,
        http: reqwest::Client,
        metrics: Metrics,
        adapters: Adapters,
        helpers: &Path,
    ) -> Self {
        let entry = config.stt.entries.active_live();
        let phrases = &config.stt.phrases;
        let mut preview = None;
        preview::sync(&mut preview, config, &store, &metrics).await;
        let active = match &entry.kind {
            LiveKind::Realtime(realtime) => {
                Dictation::Realtime(RealtimeRecognizer::new(&entry.name, realtime, phrases))
            }
            LiveKind::OpenAi(live) => Dictation::OpenAi(OpenAiRecognizer::new(
                &entry.name,
                live.clone(),
                http,
                metrics.clone(),
                phrases,
            )),
            LiveKind::OnDevice(SpeechChoice::Whisper(backend)) => Dictation::Whisper {
                recognizer: Arc::new(WhisperRecognizer::new(
                    *backend,
                    helpers,
                    store.clone(),
                    metrics.clone(),
                    phrases,
                )),
                speech: entry.source(),
            },
            LiveKind::OnDevice(choice) => Dictation::Local {
                recognizer: Arc::new(LocalRecognizer::new(
                    TransducerSource::new(store.clone(), choice.clone(), phrases, adapters),
                    choice.label(),
                    choice.title(),
                    metrics.clone(),
                )),
                speech: entry.source(),
            },
        };
        Self {
            active,
            preview,
            store,
            metrics,
        }
    }

    /// The recognizer that loads a model on this computer, to load it ahead of the first dictation.
    #[must_use]
    pub fn local(&self) -> Option<Arc<dyn Preload>> {
        match &self.active {
            Dictation::Local { recognizer, .. } => Some(Arc::clone(recognizer) as Arc<dyn Preload>),
            Dictation::Whisper { recognizer, .. } => {
                Some(Arc::clone(recognizer) as Arc<dyn Preload>)
            }
            Dictation::Realtime(_) | Dictation::OpenAi(_) => None,
        }
    }
}

/// The local recognizer words its failures itself; the entry's name goes with them.
fn named(speech: &SpeechSource, error: RecognizerError) -> RecognizerError {
    match error {
        RecognizerError::Said(message) => RecognizerError::Reported {
            speech: speech.clone(),
            message,
        },
        error => error,
    }
}

impl Recognizer for Chosen {
    type Session = ChosenSession;

    fn audio_preview(&self) -> Option<crate::local::AudioPreview> {
        match &self.active {
            Dictation::Local { recognizer, .. } => recognizer.audio_preview(),
            _ => self.preview.as_ref()?.audio_preview(),
        }
    }

    async fn connect(&self) -> Result<ChosenSession, RecognizerError> {
        match &self.active {
            Dictation::Realtime(realtime) => realtime
                .connect()
                .await
                .map(|session| ChosenSession::Realtime(Box::new(session))),
            Dictation::OpenAi(recognizer) => recognizer
                .connect()
                .await
                .map(|session| ChosenSession::OpenAi(Box::new(session))),
            Dictation::Local { recognizer, speech } => recognizer
                .connect()
                .await
                .map(|session| ChosenSession::Local(session, speech.clone()))
                .map_err(|error| named(speech, error)),
            Dictation::Whisper { recognizer, speech } => recognizer
                .connect()
                .await
                .map(|session| ChosenSession::Whisper(Box::new(session), speech.clone()))
                .map_err(|error| named(speech, error)),
        }
    }

    fn loading(&self) -> Option<watch::Receiver<Step>> {
        self.local().map(|local| local.steps())
    }

    fn unload(&self) -> bool {
        let dictation = self.local().is_some_and(|local| local.unload());
        let preview = self.preview.as_ref().is_some_and(Preload::unload);
        dictation || preview
    }

    async fn retune(&mut self, config: &DesktopConfig) {
        preview::sync(&mut self.preview, config, &self.store, &self.metrics).await;
    }
}

impl<L: Launcher> RecognizerSession for ChosenSession<L> {
    fn buffers_audio(&self) -> bool {
        matches!(self, Self::OpenAi(_) | Self::Whisper(..))
    }

    fn final_wait(&self) -> Duration {
        match self {
            Self::Realtime(session) => session.final_wait(),
            Self::OpenAi(session) => session.final_wait(),
            Self::Local(session, _) => session.final_wait(),
            Self::Whisper(session, _) => session.final_wait(),
        }
    }

    fn release_limit(&self) -> Duration {
        match self {
            Self::Realtime(session) => session.release_limit(),
            Self::OpenAi(session) => session.release_limit(),
            Self::Local(session, _) => session.release_limit(),
            Self::Whisper(session, _) => session.release_limit(),
        }
    }

    fn behind(&self) -> bool {
        match self {
            Self::Realtime(session) => session.behind(),
            Self::OpenAi(session) => session.behind(),
            Self::Local(session, _) => session.behind(),
            Self::Whisper(session, _) => session.behind(),
        }
    }

    fn final_completes_input(&self) -> bool {
        match self {
            Self::Realtime(session) => session.final_completes_input(),
            Self::OpenAi(session) => session.final_completes_input(),
            Self::Local(session, _) => session.final_completes_input(),
            Self::Whisper(session, _) => session.final_completes_input(),
        }
    }

    fn needs_release_silence(&self) -> bool {
        match self {
            Self::Realtime(session) => session.needs_release_silence(),
            Self::OpenAi(session) => session.needs_release_silence(),
            Self::Local(session, _) => session.needs_release_silence(),
            Self::Whisper(session, _) => session.needs_release_silence(),
        }
    }

    fn hold_released(&mut self) {
        match self {
            Self::Realtime(session) => session.hold_released(),
            Self::OpenAi(session) => session.hold_released(),
            Self::Local(session, _) => session.hold_released(),
            Self::Whisper(session, _) => session.hold_released(),
        }
    }

    fn input_ended(&mut self) {
        match self {
            Self::Realtime(session) => session.input_ended(),
            Self::OpenAi(session) => session.input_ended(),
            Self::Local(session, _) => session.input_ended(),
            Self::Whisper(session, _) => session.input_ended(),
        }
    }

    async fn finish_audio(&mut self) -> Result<(), RecognizerError> {
        match self {
            Self::OpenAi(session) => session.finish_audio().await,
            Self::Whisper(session, speech) => session
                .finish_audio()
                .await
                .map_err(|error| named(speech, error)),
            Self::Realtime(_) | Self::Local(..) => Ok(()),
        }
    }

    fn language(&self) -> Option<Language> {
        match self {
            Self::Realtime(session) => session.language(),
            Self::OpenAi(session) => session.language(),
            Self::Local(session, _) => session.language(),
            Self::Whisper(session, _) => session.language(),
        }
    }

    fn length_stop(&self) -> bool {
        match self {
            Self::Realtime(session) => session.length_stop(),
            Self::OpenAi(session) => session.length_stop(),
            Self::Local(session, _) => session.length_stop(),
            Self::Whisper(session, _) => session.length_stop(),
        }
    }

    async fn send_frame(&mut self, frame: &Frame) -> Result<(), RecognizerError> {
        match self {
            Self::Realtime(session) => session.send_frame(frame).await,
            Self::OpenAi(session) => session.send_frame(frame).await,
            Self::Local(session, speech) => session
                .send_frame(frame)
                .await
                .map_err(|error| named(speech, error)),
            Self::Whisper(session, speech) => session
                .send_frame(frame)
                .await
                .map_err(|error| named(speech, error)),
        }
    }

    async fn next_event(&mut self) -> Result<RecognizerEvent, RecognizerError> {
        match self {
            Self::Realtime(session) => session.next_event().await,
            Self::OpenAi(session) => session.next_event().await,
            Self::Local(session, speech) => session
                .next_event()
                .await
                .map_err(|error| named(speech, error)),
            Self::Whisper(session, speech) => session
                .next_event()
                .await
                .map_err(|error| named(speech, error)),
        }
    }

    async fn next_observation(&mut self) -> Result<Observation, RecognizerError> {
        match self {
            Self::Local(session, speech) => session
                .next_observation()
                .await
                .map_err(|error| named(speech, error)),
            _ => self.next_event().await.map(Observation::Arrival),
        }
    }

    async fn cancel(self) {
        match self {
            Self::Realtime(session) => session.cancel().await,
            Self::OpenAi(session) => session.cancel().await,
            Self::Local(session, _) => session.cancel().await,
            Self::Whisper(session, _) => session.cancel().await,
        }
    }

    async fn close(self) {
        match self {
            Self::Realtime(session) => session.close().await,
            Self::OpenAi(session) => session.close().await,
            Self::Local(session, _) => session.close().await,
            Self::Whisper(session, _) => session.close().await,
        }
    }
}
