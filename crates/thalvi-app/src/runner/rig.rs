//! What a runner is built from: the seams its engine and microphone come through, and one built engine.

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use serde_json::Value;
use thalvi_desktop::audio::{Frames, InputGate, Microphone};
use thalvi_desktop::chosen::{Chosen, Preload};
use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::engine::{
    CpalCuePlayer, CuePlayer, Engine, EngineHandle, EngineState, FrameSource, Parts, WakeDetector,
};
use thalvi_desktop::feed::{Fed, Feeder};
use thalvi_desktop::hold::KeyState;
use thalvi_desktop::host::{Desktop, Host};
use thalvi_desktop::metrics::{Event, Metrics, Recorder};
use thalvi_desktop::models::ModelStore;
use thalvi_desktop::recognizer::Recognizer;
use thalvi_desktop::speech_device::SpeechDevices;
use thalvi_desktop::wake::{WakeConfig, WakeEngine};
use tokio::sync::watch;

use crate::status::{Failure, FailureKind, Mode, WAKE_DOWNLOAD_NOTICE};

use super::AudioStatus;
use super::publisher::Publisher;

/// Loads the wake models, with the status saying so while a file downloads.
pub(super) async fn load_wake<T>(
    publisher: &Publisher,
    config: &WakeConfig,
    store: &ModelStore,
    load: impl Future<Output = T>,
) -> T {
    let downloads = WakeEngine::needs_download(config, store).await;
    if !downloads {
        println!("Loading the wake word models.");
        return load.await;
    }
    println!("{WAKE_DOWNLOAD_NOTICE}");
    publisher.mode(Mode::WakeDownload);
    let loaded = load.await;
    publisher.mode(Mode::Starting);
    loaded
}

pub(crate) trait Rig: Sized {
    type Recognizer: Recognizer + 'static;
    type Wake: WakeDetector;
    type Cues: CuePlayer + 'static;
    type Input: Input;
    type Host: Host + 'static;

    async fn load(
        &self,
        config: &DesktopConfig,
        gate: &InputGate,
        publisher: &Arc<Publisher>,
    ) -> Result<Loaded<Self>, Failure>;
    fn input(&self, gate: InputGate, device: Option<String>, metrics: Metrics) -> Self::Input;
}

pub(crate) trait Input: Sized {
    type Frames: FrameSource;

    fn active_name(&self) -> Option<&str>;
    fn select(&mut self, device: Option<String>);
    fn pause(&mut self);
    async fn open(self) -> Result<(Self, Result<Self::Frames, Failure>), Failure>;
    async fn replace(self) -> Result<(Self, Result<Self::Frames, Failure>), Failure>;
}

impl Input for Microphone {
    type Frames = Frames;

    fn active_name(&self) -> Option<&str> {
        self.active_name()
    }

    fn select(&mut self, device: Option<String>) {
        self.select(device);
    }

    fn pause(&mut self) {
        self.pause();
    }

    async fn open(mut self) -> Result<(Self, Result<Frames, Failure>), Failure> {
        let (microphone, frames) = tokio::task::spawn_blocking(move || {
            let frames = Microphone::open(&mut self);
            (self, frames)
        })
        .await
        .map_err(|error| audio_thread_crashed(&error))?;
        Ok((microphone, frames.map_err(|error| Failure::of(&error))))
    }

    async fn replace(mut self) -> Result<(Self, Result<Frames, Failure>), Failure> {
        let (microphone, frames) = tokio::task::spawn_blocking(move || {
            let frames = Microphone::replace(&mut self);
            (self, frames)
        })
        .await
        .map_err(|error| audio_thread_crashed(&error))?;
        Ok((microphone, frames.map_err(|error| Failure::of(&error))))
    }
}

pub(crate) struct Loaded<S: Rig> {
    pub(super) recognizer: S::Recognizer,
    pub(super) wake: S::Wake,
    pub(super) cues: S::Cues,
    pub(super) recorder: Recorder,
    pub(super) http: reqwest::Client,
    pub(super) chat: Option<thalvi_desktop::chat::Chat>,
    pub(super) local: Option<Arc<dyn Preload>>,
}

pub(super) struct DesktopRig {
    pub(super) http: reqwest::Client,
    pub(super) devices: Arc<SpeechDevices>,
    pub(super) whisper_helpers: PathBuf,
}

impl Rig for DesktopRig {
    type Recognizer = Chosen;
    type Wake = WakeEngine;
    type Cues = CpalCuePlayer;
    type Input = Microphone;
    type Host = Desktop;

    async fn load(
        &self,
        config: &DesktopConfig,
        gate: &InputGate,
        publisher: &Arc<Publisher>,
    ) -> Result<Loaded<Self>, Failure> {
        let recorder =
            Recorder::per_user(config.recordings).map_err(|error| Failure::of(&error))?;
        let store = ModelStore::per_user().map_err(|error| Failure::of(&error))?;
        let started = Instant::now();
        let wake = load_wake(
            publisher,
            &config.wake,
            &store,
            WakeEngine::load(&config.wake, &store),
        )
        .await;
        recorder.metric(
            Event::WakeLoad,
            if wake.is_ok() { "ok" } else { "error" },
            Some(started.elapsed()),
            Value::Null,
        );
        let wake = wake.map_err(|error| Failure::of(&error))?;
        let metrics = recorder.metrics();
        let chosen = |entry, store| {
            Chosen::new(
                entry,
                store,
                self.http.clone(),
                metrics.clone(),
                &config.stt.phrases,
                self.devices.adapters(),
                &self.whisper_helpers,
            )
        };
        let chat = (config.writing.as_ref())
            .and_then(thalvi_desktop::writing::Writing::on_computer)
            .map(|requested| thalvi_desktop::chat::Chat::on_computer(store.clone(), requested));
        let recognizer = chosen(config.stt.entries.active_live(), store);
        let local = recognizer.local();
        self.devices.use_recognizer(local.clone());
        Ok(Loaded {
            recognizer,
            wake,
            cues: CpalCuePlayer::new(config.cues, gate.clone()),
            recorder,
            http: self.http.clone(),
            chat,
            local,
        })
    }

    fn input(&self, gate: InputGate, device: Option<String>, metrics: Metrics) -> Microphone {
        Microphone::new(gate, device, metrics)
    }
}

/// Everything one engine needs; replaced when settings change.
pub(super) struct Session<S: Rig> {
    pub(super) engine: Engine<S::Recognizer, S::Wake, S::Cues>,
    /// The local recognizer, whose model loads ahead of the first dictation.
    pub(super) local: Option<Arc<dyn Preload>>,
    pub(super) handle: EngineHandle,
    pub(super) gate: InputGate,
    pub(super) device: Option<String>,
    pub(super) metrics: Metrics,
    pub(super) microphone: Option<S::Input>,
    pub(super) frames: Option<Fed<<S::Input as Input>::Frames>>,
    pub(super) feeder: Feeder,
}

impl<S: Rig> Session<S> {
    /// Flushes the recordings and closes the microphone.
    pub(super) async fn close(mut self) {
        self.close_microphone();
        self.engine.finish().await;
    }
}

fn audio_thread_crashed(error: &tokio::task::JoinError) -> Failure {
    Failure {
        kind: FailureKind::Other,
        notice: "The microphone's audio thread crashed. Restart Thalvi.".to_owned(),
        headline: "Microphone crashed — restart Thalvi".to_owned(),
        causes: vec![error.to_string()],
    }
}

pub(super) async fn build_session<S: Rig>(
    rig: &S,
    publisher: &Arc<Publisher>,
    level: &Arc<watch::Sender<f32>>,
    audio: &watch::Sender<AudioStatus>,
    feeding: &Arc<watch::Sender<bool>>,
    key_state: &watch::Receiver<KeyState>,
    config: &DesktopConfig,
) -> Result<Session<S>, Failure> {
    let gate = InputGate::default();
    let Loaded {
        recognizer,
        wake,
        cues,
        recorder,
        http,
        chat,
        local,
    } = rig.load(config, &gate, publisher).await?;
    let metrics = recorder.metrics();
    let (engine, handle) = Engine::new(
        Parts {
            recognizer,
            chat,
            wake,
            cues,
            gate: gate.clone(),
            http,
            hold: key_state.clone(),
            notice: publisher.notice_sink(),
            status: publisher.status_sink(),
        },
        config,
        recorder,
    );
    tokio::task::spawn_local(follow(
        handle.state(),
        handle.level(),
        Arc::clone(publisher),
        Arc::clone(level),
        audio.subscribe(),
    ));
    println!("Transcribing through {}.", config.speech_source());
    let feeder = Feeder::new(&gate, Arc::clone(feeding));
    Ok(Session {
        engine,
        local,
        handle,
        gate,
        device: config.microphone.clone(),
        metrics,
        microphone: None,
        frames: None,
        feeder,
    })
}

/// Carries one engine's state and level changes to the publisher until the engine is dropped.
pub(super) async fn follow(
    mut state: watch::Receiver<EngineState>,
    mut level: watch::Receiver<f32>,
    publisher: Arc<Publisher>,
    level_out: Arc<watch::Sender<f32>>,
    audio: watch::Receiver<AudioStatus>,
) {
    // A new engine starts listening; the engine's own callback publishes every later state in order.
    publisher.update(|view| view.engine = state.borrow_and_update().clone());
    loop {
        tokio::select! {
            changed = state.changed() => {
                if changed.is_err() {
                    break;
                }
                if let EngineState::Capturing { notice: Some(notice), .. } = &*state.borrow_and_update() {
                    println!("{notice}");
                }
            }
            changed = level.changed() => {
                if changed.is_err() {
                    break;
                }
                let next = *level.borrow_and_update();
                let current = audio.borrow();
                level_out.send_replace(if current.paused || current.active.is_none() { 0.0 } else { next });
            }
        }
    }
}
