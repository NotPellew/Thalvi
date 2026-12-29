//! Owns the Whisper Turbo helper process and the recognizer that transcribes each finished capture through it.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::future::Future;
use std::io::{self, BufRead, BufReader};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Child, ChildStderr, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle as Thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::{Notify, OnceCell, oneshot, watch};
use tokio::task::JoinHandle;

use crate::chosen::{Preload, Unloaded};
use crate::device::{self, Device, Download, Export, Fallback, Gpu, Step};
use crate::frame::Frame;
use crate::host::{memory_held, spawn_helper};
use crate::metrics::{Event, Metrics};
use crate::models::{ModelStore, WHISPER_TURBO, WhisperAssets};
use crate::phrases::WordList;
use crate::recognizer::{
    FINAL_MARGIN, Recognizer, RecognizerError, RecognizerEvent, RecognizerSession,
    TranscriptionFailure,
};
use crate::secondary::Language;
use crate::whole_clip;

/// How long the helper has to load the model and answer its health check.
const READY_TIMEOUT: Duration = Duration::from_secs(60);
const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(25);
/// What a request is given besides one second per second of audio.
const BASE_TIMEOUT: Duration = Duration::from_secs(20);
/// Audio a Vulkan capture must hold before its first preview: a shorter one is a click or a breath.
const PREVIEW_MIN_AUDIO: Duration = Duration::from_secs(1);
/// New audio that must arrive before the next preview starts: each one re-reads the whole capture on the GPU.
const PREVIEW_STEP: Duration = Duration::from_millis(800);
/// What a preview is given: it only shows text, so one that is slow is dropped for the next.
const PREVIEW_TIMEOUT: Duration = Duration::from_secs(5);
const SAMPLE_RATE: u32 = 16_000;
const BOUNDARY: &str = "thalvi-whisper-boundary-4c1e9a7d2b";
/// Lines of the helper's output that are kept: enough for the load's own report, which names the device.
const KEPT_LINES: usize = 200;
/// Lines of it that an error shows.
const SHOWN_LINES: usize = 6;
/// The exit code of a Windows process that could not find a DLL it links.
const STATUS_DLL_NOT_FOUND: u32 = 0xC000_0135;

/// Which build of the helper runs the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhisperBackend {
    Cpu,
    Vulkan,
}

impl WhisperBackend {
    pub const ALL: [Self; 2] = [Self::Cpu, Self::Vulkan];

    /// The name used in config.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Cpu => "whisper_turbo_cpu",
            Self::Vulkan => "whisper_turbo_vulkan",
        }
    }

    /// The backend called `name` in config.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|backend| backend.name() == name)
    }

    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Cpu => "Whisper Turbo \u{b7} CPU (experimental)",
            Self::Vulkan => "Whisper Turbo \u{b7} Vulkan GPU (experimental)",
        }
    }

    #[must_use]
    pub fn description(self) -> &'static str {
        match self {
            Self::Cpu => {
                "Experimental. OpenAI's Whisper Turbo, run by a helper that Thalvi starts. Text appears only after you stop speaking. On the CPU it is slow: the text can take as long as you spoke, or longer. The language is detected automatically; only English and German have been tried. Whisper Turbo can miss words after you switch languages mid-dictation. End the current dictation and start a new one when you switch languages."
            }
            Self::Vulkan => {
                "Experimental. OpenAI's Whisper Turbo, run by a helper that Thalvi starts on your graphics card through Vulkan. Text appears while you speak, because the capture so far is read again on the GPU about every second, which is extra GPU work; the final text replaces it after you stop. Its speed on your GPU is untested. If no GPU is found, it says so; pick the CPU entry then. The language is detected automatically; only English and German have been tried. Whisper Turbo can miss words after you switch languages mid-dictation. End the current dictation and start a new one when you switch languages."
            }
        }
    }

    /// Whether text is shown while the user speaks, which only a GPU keeps up with.
    fn previews(self) -> bool {
        self == Self::Vulkan
    }

    fn folder(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Vulkan => "vulkan",
        }
    }

    fn device_arguments(self) -> &'static [&'static str] {
        match self {
            Self::Cpu => &["-ng"],
            Self::Vulkan => &["-dev", "0"],
        }
    }
}

/// What one helper is started with.
#[derive(Clone, Debug)]
pub struct Launch {
    pub backend: WhisperBackend,
    pub executable: PathBuf,
    pub model: PathBuf,
    pub vad: PathBuf,
    pub port: u16,
    pub threads: usize,
}

impl Launch {
    fn arguments(&self) -> Vec<OsString> {
        let mut arguments: Vec<OsString> = vec!["-m".into(), self.model.clone().into()];
        // A 400 ms pad keeps word onsets the default 30 ms cut; timestamps (no `-nt`) keep the
        // decoder from skipping sentences after the first 30 s window (#481 measurements).
        arguments.extend(["--vad".into(), "-vm".into(), self.vad.clone().into()]);
        arguments.extend(["-vp".into(), "400".into()]);
        arguments.extend(["--host".into(), "127.0.0.1".into()]);
        arguments.extend(["--port".into(), self.port.to_string().into()]);
        arguments.extend(["-t".into(), self.threads.to_string().into()]);
        // Greedy single candidate (`-bo 1`) and `-nlp` keep `verbose_json` language detection free.
        arguments.extend(["-bo".into(), "1".into(), "-nlp".into()]);
        arguments.extend(self.backend.device_arguments().iter().map(OsString::from));
        arguments
    }
}

/// The threads the helper computes with: half the logical ones, between one and eight.
fn helper_threads(logical: usize) -> usize {
    (logical / 2).clamp(1, 8)
}

/// How a helper that ended, ended: the exit code, if it had one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exit(pub Option<i32>);

/// Why a helper could not be provided. Messages are shown to the user as written.
#[derive(Debug, thiserror::Error)]
pub enum HelperError {
    #[error(
        "This Thalvi build has no Whisper helper (expected {}). Pick another model under Settings \u{2192} Speech & spelling.",
        .0.display()
    )]
    Missing(PathBuf),
    #[error("Thalvi could not start the Whisper helper: {0}")]
    Spawn(#[source] io::Error),
    #[error("Thalvi could not find a free port on this computer for the Whisper helper: {0}")]
    Port(#[source] io::Error),
    #[error("{}", exit_message(*.backend, *.exit, .tail))]
    Exited {
        backend: WhisperBackend,
        exit: Exit,
        /// The last lines the helper wrote.
        tail: Vec<String>,
    },
    #[error("The Whisper helper did not become ready in {} seconds.", READY_TIMEOUT.as_secs())]
    NotReady,
    #[error("The Whisper helper started but could not transcribe its first request: {0}")]
    WarmUp(String),
    #[error(
        "The Vulkan helper found no usable GPU, so Whisper would not run on one. Pick Whisper Turbo \u{b7} CPU under Settings \u{2192} Speech & spelling."
    )]
    NoGpu,
}

impl HelperError {
    /// The helper could not take the port it was given, which another program took after it was found free.
    fn port_taken(&self) -> bool {
        matches!(self, Self::Exited { tail, .. } if tail.iter().any(|line| line.contains("couldn't bind")))
    }
}

/// What the user is told when the helper ended before it was ready.
fn exit_message(backend: WhisperBackend, exit: Exit, tail: &[String]) -> String {
    let dll_not_found = exit.0.map(i32::cast_unsigned) == Some(STATUS_DLL_NOT_FOUND);
    if backend == WhisperBackend::Vulkan && dll_not_found {
        return "vulkan-1.dll was not found; it comes with the graphics driver. Pick Whisper Turbo \u{b7} CPU under Settings \u{2192} Speech & spelling."
            .to_owned();
    }
    let how = exit
        .0
        .map_or_else(String::new, |code| format!(" (exit code {code})"));
    let last = if tail.is_empty() {
        "It wrote nothing.".to_owned()
    } else {
        format!("Its last messages: {}", tail.join(" | "))
    };
    format!("The Whisper helper stopped while starting{how}. {last}")
}

/// The device the helper's own report says it uses: the CPU for the CPU helper, and for the Vulkan helper the
/// GPU it names, or an error when it found none, so a GPU is never claimed that does not run the model.
fn device_of(backend: WhisperBackend, output: &[String]) -> Result<Device, HelperError> {
    if backend == WhisperBackend::Cpu {
        return Ok(Device::Cpu(Fallback::CpuChoice));
    }
    let index = output
        .iter()
        .find_map(|line| {
            line.rsplit_once("using Vulkan")?
                .1
                .strip_suffix(" backend")?
                .parse::<usize>()
                .ok()
        })
        .ok_or(HelperError::NoGpu)?;
    let listed = format!("ggml_vulkan: {index} = ");
    let name = output
        .iter()
        .find_map(|line| line.strip_prefix(&listed))
        .and_then(|rest| rest.split(" | ").next())
        .map_or_else(|| format!("Vulkan device {index}"), str::to_owned);
    Ok(Device::Gpu(Gpu {
        name,
        api: "Vulkan",
    }))
}

/// A running helper, as far as the recognizer can see it.
pub trait Process: Send + Sync + 'static {
    /// What the helper has written to its error output so far, oldest first.
    fn output(&self) -> Vec<String>;

    /// How it ended, once it has, with all it wrote readable.
    fn exit(&self) -> Option<Exit>;

    /// The bytes of memory it resides in, when the system tells.
    fn memory_held(&self) -> Option<u64>;

    /// Ends it now and waits until it is gone.
    fn kill(&self);
}

/// Starts helpers; the real one starts `whisper-server`, and tests script one.
pub trait Launcher: Send + Sync + 'static {
    type Process: Process;

    /// Starts a helper that listens on `launch.port`.
    ///
    /// # Errors
    /// Fails when the executable is missing or cannot start.
    fn launch(&self, launch: &Launch) -> Result<Self::Process, HelperError>;
}

/// Starts the packaged `whisper-server`.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProcessLauncher;

/// A `whisper-server` process that Thalvi owns; it ends with its owner.
pub struct HelperProcess {
    child: Mutex<Child>,
    output: Arc<Mutex<VecDeque<String>>>,
    reader: Mutex<Option<Thread<()>>>,
}

impl Launcher for ProcessLauncher {
    type Process = HelperProcess;

    fn launch(&self, launch: &Launch) -> Result<HelperProcess, HelperError> {
        let mut command = Command::new(&launch.executable);
        command
            .args(launch.arguments())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = spawn_helper(&mut command).map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                HelperError::Missing(launch.executable.clone())
            } else {
                HelperError::Spawn(error)
            }
        })?;
        let output = Arc::new(Mutex::new(VecDeque::new()));
        let reader = child
            .stderr
            .take()
            .map(|stderr| read_lines(stderr, Arc::clone(&output)))
            .transpose();
        match reader {
            Ok(reader) => Ok(HelperProcess {
                child: Mutex::new(child),
                output,
                reader: Mutex::new(reader),
            }),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(HelperError::Spawn(error))
            }
        }
    }
}

/// Keeps the last lines the helper writes, on a thread that ends when the helper does.
fn read_lines(stderr: ChildStderr, kept: Arc<Mutex<VecDeque<String>>>) -> io::Result<Thread<()>> {
    std::thread::Builder::new()
        .name("thalvi-whisper-log".to_owned())
        .spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let mut kept = locked(&kept);
                if kept.len() == KEPT_LINES {
                    kept.pop_front();
                }
                kept.push_back(line);
            }
        })
}

impl HelperProcess {
    /// The operating system's number of the process.
    #[must_use]
    pub fn id(&self) -> u32 {
        locked(&self.child).id()
    }

    fn read_all_output(&self) {
        if let Some(reader) = locked(&self.reader).take() {
            let _ = reader.join();
        }
    }
}

impl Process for HelperProcess {
    fn output(&self) -> Vec<String> {
        locked(&self.output).iter().cloned().collect()
    }

    fn exit(&self) -> Option<Exit> {
        let status = locked(&self.child).try_wait().ok().flatten()?;
        self.read_all_output();
        Some(Exit(status.code()))
    }

    fn memory_held(&self) -> Option<u64> {
        memory_held(self.id())
    }

    fn kill(&self) {
        let mut child = locked(&self.child);
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Drop for HelperProcess {
    fn drop(&mut self) {
        self.kill();
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A helper that has answered, and the device it reported.
struct Running<P: Process> {
    process: P,
    port: u16,
    device: Device,
    client: reqwest::Client,
    /// How long it took to become ready once its files were on disk.
    ready_in: Duration,
}

impl<P: Process> Running<P> {
    fn alive(&self) -> bool {
        self.process.exit().is_none()
    }
}

impl<P: Process> Drop for Running<P> {
    fn drop(&mut self) {
        self.process.kill();
    }
}

/// How a request to the helper failed.
enum Failure {
    Timeout,
    Unreachable,
    Status(u16),
    BadReply,
}

impl Failure {
    fn error(&self) -> RecognizerError {
        let (failure, what) = match self {
            Self::Timeout => (
                TranscriptionFailure::Timeout,
                "took too long to transcribe this capture".to_owned(),
            ),
            Self::Unreachable => (
                TranscriptionFailure::Unreachable,
                "could not be reached".to_owned(),
            ),
            Self::Status(code) => (
                TranscriptionFailure::HttpStatus,
                format!("answered HTTP {code}"),
            ),
            Self::BadReply => (
                TranscriptionFailure::BadReply,
                "returned an unreadable transcription".to_owned(),
            ),
        };
        RecognizerError::Transcription {
            failure,
            message: format!(
                "Thalvi's Whisper helper {what}. Nothing was delivered. It starts again for the next capture."
            ),
        }
    }
}

/// 16 kHz mono 16-bit WAV of `samples`.
fn wav(samples: &[i16]) -> Vec<u8> {
    let length = u32::try_from(samples.len() * 2).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(44 + samples.len() * 2);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&length.saturating_add(36).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&length.to_le_bytes());
    out.extend(samples.iter().copied().flat_map(i16::to_le_bytes));
    out
}

/// The multipart body of an inference request: the form `fields`, then the audio as `file`.
fn multipart(fields: &[(&str, &str)], wav: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(wav.len() + 512);
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"capture.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(wav);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    body
}

/// What a request for a capture of `frames` frames is given: twenty seconds and a second per second of audio.
fn request_timeout(frames: usize) -> Duration {
    BASE_TIMEOUT + Duration::from_secs_f64(audio_seconds(frames))
}

#[expect(
    clippy::cast_precision_loss,
    reason = "a capture has far fewer frames than f64 counts exactly"
)]
fn audio_seconds(frames: usize) -> f64 {
    (frames * crate::frame::FRAME_SAMPLES) as f64 / f64::from(SAMPLE_RATE)
}

/// What one inference answered: normalized text and any detected language name.
struct Transcript {
    text: String,
    language: Option<String>,
}

/// The text of one inference, with its lines run together, plus the detected language if reported.
async fn infer(
    client: &reqwest::Client,
    port: u16,
    fields: &[(&str, &str)],
    wav: &[u8],
    timeout: Duration,
) -> Result<Transcript, Failure> {
    let request = client
        .post(format!("http://127.0.0.1:{port}/inference"))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(multipart(fields, wav));
    let answer = async {
        let response = request.send().await.map_err(|_| Failure::Unreachable)?;
        let status = response.status();
        if !status.is_success() {
            return Err(Failure::Status(status.as_u16()));
        }
        response
            .json::<Value>()
            .await
            .map_err(|_| Failure::BadReply)
    };
    let answer = tokio::time::timeout(timeout, answer)
        .await
        .map_err(|_| Failure::Timeout)??;
    let text = answer
        .get("text")
        .and_then(Value::as_str)
        .ok_or(Failure::BadReply)?;
    let language = answer
        .get("language")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|language| !language.is_empty() && !language.eq_ignore_ascii_case("auto"))
        .map(str::to_owned);
    Ok(Transcript {
        text: text.split_whitespace().collect::<Vec<_>>().join(" "),
        language,
    })
}

async fn healthy(client: &reqwest::Client, port: u16) -> bool {
    client
        .get(format!("http://127.0.0.1:{port}/health"))
        .timeout(HEALTH_TIMEOUT)
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
}

type Outcome<P> = Option<Result<Arc<Running<P>>, RecognizerError>>;

/// Where the recognizer's helper is.
enum Slot<P: Process> {
    Idle,
    /// A start is under way, which every caller that needs the helper waits for.
    Starting(watch::Receiver<Outcome<P>>),
    Ready(Arc<Running<P>>),
    /// The helper was ended to free its memory.
    Unloaded(Unloaded),
}

struct Shared<L: Launcher> {
    launcher: L,
    backend: WhisperBackend,
    /// The folder with a `cpu` and a `vulkan` folder of helpers.
    helpers: PathBuf,
    store: ModelStore,
    metrics: Metrics,
    name: String,
    /// The word list, sent as the helper's `, `-joined prompt when non-empty.
    words: WordList,
    steps: watch::Sender<Step>,
    /// The model and voice detector, once their checksums have been verified, which a restart need not repeat.
    files: OnceCell<(PathBuf, PathBuf)>,
    slot: Mutex<Slot<L::Process>>,
    /// Set when the recognizer is dropped, which stops a start under way.
    closed: watch::Sender<bool>,
    assets: WhisperAssets<'static>,
}

/// Recognizes each finished capture through a Whisper helper that this recognizer starts and owns.
pub struct WhisperRecognizer<L: Launcher = ProcessLauncher> {
    shared: Arc<Shared<L>>,
}

impl WhisperRecognizer {
    /// `helpers` holds the packaged `cpu` and `vulkan` folders; nothing is downloaded or started until
    /// [`Preload::load`] or the first dictation.
    #[must_use]
    pub fn new(
        backend: WhisperBackend,
        helpers: &Path,
        store: ModelStore,
        metrics: Metrics,
        phrases: &WordList,
    ) -> Self {
        Self::with_launcher(
            ProcessLauncher,
            WHISPER_TURBO,
            backend,
            helpers,
            store,
            metrics,
            phrases,
        )
    }
}

impl<L: Launcher> WhisperRecognizer<L> {
    fn with_launcher(
        launcher: L,
        assets: WhisperAssets<'static>,
        backend: WhisperBackend,
        helpers: &Path,
        store: ModelStore,
        metrics: Metrics,
        phrases: &WordList,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                launcher,
                backend,
                helpers: helpers.to_owned(),
                store,
                metrics,
                name: backend.name().to_owned(),
                words: phrases.clone(),
                steps: watch::channel(Step::Reading).0,
                files: OnceCell::new(),
                slot: Mutex::new(Slot::Idle),
                closed: watch::channel(false).0,
                assets,
            }),
        }
    }
}

impl<L: Launcher> Drop for WhisperRecognizer<L> {
    fn drop(&mut self) {
        self.shared.closed.send_replace(true);
    }
}

impl<L: Launcher> Shared<L> {
    fn tell(&self, step: Step) {
        self.steps
            .send_if_modified(|current| std::mem::replace(current, step) != step);
    }

    /// The helper, started now unless one is ready or starting.
    fn begin(self: &Arc<Self>) -> watch::Receiver<Outcome<L::Process>> {
        let mut slot = locked(&self.slot);
        match &*slot {
            Slot::Starting(outcome) => return outcome.clone(),
            Slot::Ready(running) if running.alive() => {
                return watch::channel(Some(Ok(Arc::clone(running)))).1;
            }
            Slot::Idle | Slot::Ready(_) | Slot::Unloaded(_) => {}
        }
        let (done, outcome) = watch::channel(None);
        if *self.closed.borrow() {
            done.send_replace(Some(Err(RecognizerError::said(
                "The Whisper helper was stopped with its settings.",
            ))));
            return outcome;
        }
        *slot = Slot::Starting(outcome.clone());
        drop(slot);
        let shared = Arc::clone(self);
        let mut closed = self.closed.subscribe();
        tokio::spawn(async move {
            let started = tokio::select! {
                started = shared.start() => started.map(Arc::new),
                _ = closed.wait_for(|closed| *closed) => {
                    Err(RecognizerError::said("The Whisper helper was stopped with its settings."))
                }
            };
            *locked(&shared.slot) = match &started {
                Ok(running) => Slot::Ready(Arc::clone(running)),
                Err(_) => Slot::Idle,
            };
            done.send_replace(Some(started));
        });
        outcome
    }

    async fn running(self: &Arc<Self>) -> Result<Arc<Running<L::Process>>, RecognizerError> {
        let mut outcome = self.begin();
        let ended = outcome
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|ended| ended.clone());
        ended.unwrap_or_else(|| {
            Err(RecognizerError::said(
                "Starting the Whisper helper stopped unexpectedly.",
            ))
        })
    }

    /// Ends a helper whose request was abandoned or failed, which it may still be working on, and
    /// starts the next one, so a new capture never waits behind the old.
    fn discard(self: &Arc<Self>, running: &Arc<Running<L::Process>>) {
        running.process.kill();
        let mut slot = locked(&self.slot);
        if matches!(&*slot, Slot::Ready(current) if Arc::ptr_eq(current, running)) {
            *slot = Slot::Idle;
        }
        drop(slot);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let _entered = runtime.enter();
            drop(self.begin());
        }
    }

    /// Downloads the model and the voice detector if the store lacks them, and checks them once.
    async fn fetch(&self) -> Result<&(PathBuf, PathBuf), RecognizerError> {
        self.files.get_or_try_init(|| self.download()).await
    }

    async fn download(&self) -> Result<(PathBuf, PathBuf), RecognizerError> {
        let assets = self.assets;
        let download = Download {
            export: Export::Cpu,
            size: assets.size(),
        };
        self.tell(if self.store.is_cached(&assets).await {
            Step::Reading
        } else {
            Step::Fetching(download)
        });
        let step = |step| self.tell(step);
        self.store
            .fetch_speech(&assets, device::downloading(download, &step))
            .await?;
        Ok((self.store.path(&assets.model), self.store.path(&assets.vad)))
    }

    /// Fetches the files and starts a helper, which a taken port gets one more try at.
    async fn start(&self) -> Result<Running<L::Process>, RecognizerError> {
        let started = Instant::now();
        let result = self.bring_up().await;
        self.tell(Step::Reading);
        let fields = json!({"model": self.name, "engine": "whisper_helper"});
        self.metrics.metric(
            Event::SpeechLoad,
            if result.is_ok() { "ok" } else { "error" },
            Some(started.elapsed()),
            match &result {
                Ok(running) => running.device.tag(fields),
                Err(_) => fields,
            },
        );
        result
    }

    async fn bring_up(&self) -> Result<Running<L::Process>, RecognizerError> {
        let (model, vad) = self.fetch().await?;
        let executable = self
            .helpers
            .join(self.backend.folder())
            .join(format!("whisper-server{}", std::env::consts::EXE_SUFFIX));
        let client = reqwest::Client::builder().no_proxy().build().map_err(|_| {
            RecognizerError::said("Thalvi could not prepare to talk to its Whisper helper.")
        })?;
        let threads = helper_threads(std::thread::available_parallelism().map_or(1, usize::from));
        let mut tried = 0;
        loop {
            let launch = Launch {
                backend: self.backend,
                executable: executable.clone(),
                model: model.clone(),
                vad: vad.clone(),
                port: free_port()?,
                threads,
            };
            match self.try_start(&launch, &client).await {
                Err(error) if tried == 0 && error.port_taken() => tried += 1,
                started => {
                    return started.map_err(|error| RecognizerError::said(error.to_string()));
                }
            }
        }
    }

    async fn try_start(
        &self,
        launch: &Launch,
        client: &reqwest::Client,
    ) -> Result<Running<L::Process>, HelperError> {
        let began = tokio::time::Instant::now();
        let process = self.launcher.launch(launch)?;
        loop {
            if let Some(exit) = process.exit() {
                let output = process.output();
                let from = output.len().saturating_sub(SHOWN_LINES);
                return Err(HelperError::Exited {
                    backend: launch.backend,
                    exit,
                    tail: output[from..].to_vec(),
                });
            }
            if healthy(client, launch.port).await {
                break;
            }
            if began.elapsed() > READY_TIMEOUT {
                return Err(HelperError::NotReady);
            }
            tokio::time::sleep(POLL).await;
        }
        // The Vulkan helper compiles its pipelines on its first request, which would otherwise be the
        // user's; on the CPU the same request only costs a 30 s window's encoding.
        if launch.backend == WhisperBackend::Vulkan {
            let silence = wav(&vec![0; SAMPLE_RATE as usize]);
            let fields = [
                ("response_format", "json"),
                ("language", "auto"),
                ("vad", "false"),
            ];
            infer(client, launch.port, &fields, &silence, READY_TIMEOUT)
                .await
                .map_err(|failure| HelperError::WarmUp(describe(&failure)))?;
        }
        Ok(Running {
            device: device_of(launch.backend, &process.output())?,
            process,
            port: launch.port,
            client: client.clone(),
            ready_in: began.elapsed(),
        })
    }
}

fn describe(failure: &Failure) -> String {
    match failure {
        Failure::Timeout => "it took too long".to_owned(),
        Failure::Unreachable => "it could not be reached".to_owned(),
        Failure::Status(code) => format!("it answered HTTP {code}"),
        Failure::BadReply => "its answer was unreadable".to_owned(),
    }
}

fn free_port() -> Result<u16, RecognizerError> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|listener| listener.local_addr())
        .map(|address| address.port())
        .map_err(|error| RecognizerError::said(HelperError::Port(error).to_string()))
}

impl<L: Launcher> Preload for WhisperRecognizer<L> {
    fn name(&self) -> &str {
        &self.shared.name
    }

    fn steps(&self) -> watch::Receiver<Step> {
        self.shared.steps.subscribe()
    }

    fn device(&self) -> Option<Device> {
        match &*locked(&self.shared.slot) {
            Slot::Ready(running) if running.alive() => Some(running.device.clone()),
            Slot::Idle | Slot::Starting(_) | Slot::Ready(_) | Slot::Unloaded(_) => None,
        }
    }

    fn load(&self) -> Pin<Box<dyn Future<Output = Result<(), RecognizerError>> + Send + '_>> {
        Box::pin(async { self.shared.running().await.map(|_| ()) })
    }

    fn unloaded(&self) -> Option<Unloaded> {
        match &*locked(&self.shared.slot) {
            Slot::Unloaded(unloaded) => Some(*unloaded),
            Slot::Idle | Slot::Starting(_) | Slot::Ready(_) => None,
        }
    }

    fn unload(&self) -> bool {
        let started = Instant::now();
        let running = {
            let mut slot = locked(&self.shared.slot);
            let running = match &*slot {
                Slot::Ready(running) if running.alive() => Arc::clone(running),
                Slot::Idle | Slot::Starting(_) | Slot::Ready(_) | Slot::Unloaded(_) => {
                    return false;
                }
            };
            *slot = Slot::Unloaded(Unloaded {
                reload: running.ready_in,
            });
            running
        };
        let before = running.process.memory_held();
        running.process.kill();
        self.shared
            .metrics
            .unloaded(&self.shared.name, started.elapsed(), before, Some(0));
        true
    }
}

impl<L: Launcher> Recognizer for WhisperRecognizer<L> {
    type Session = WhisperSession<L>;

    async fn connect(&self) -> Result<WhisperSession<L>, RecognizerError> {
        let reload = self.unloaded().map(|_| Instant::now());
        let running = self.shared.running().await;
        if let Some(asked) = reload {
            self.shared.metrics.metric(
                Event::ReloadWait,
                if running.is_ok() { "ok" } else { "error" },
                Some(asked.elapsed()),
                json!({"model": self.shared.name}),
            );
        }
        let running = running?;
        Ok(WhisperSession {
            shared: Arc::clone(&self.shared),
            running,
            frames: Vec::new(),
            finished_frames: None,
            finished_signal: Notify::new(),
            request: Request::Buffering,
            preview: None,
            previewed_frames: 0,
            shown: String::new(),
            language: None,
        })
    }

    fn loading(&self) -> Option<watch::Receiver<Step>> {
        Some(self.shared.steps.subscribe())
    }

    fn unload(&self) -> bool {
        Preload::unload(self)
    }
}

/// A request to the helper that is under way.
struct Sent {
    reply: oneshot::Receiver<Result<Transcript, RecognizerError>>,
    task: JoinHandle<()>,
    at: Instant,
}

enum Request {
    Buffering,
    Sent(Sent),
    Answered { ok: bool },
}

/// Why audio is sent to the helper.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reading {
    /// Provisional text while the user speaks.
    Preview,
    /// The text of the whole capture, once it has ended.
    Final,
}

impl Reading {
    fn timeout(self, frames: usize) -> Duration {
        match self {
            Self::Preview => PREVIEW_TIMEOUT,
            Self::Final => request_timeout(frames),
        }
    }
}

/// One capture, buffered until it ends and then transcribed in one request; on a GPU it is also read while it
/// lasts, for the provisional text the overlay shows.
pub struct WhisperSession<L: Launcher = ProcessLauncher> {
    shared: Arc<Shared<L>>,
    running: Arc<Running<L::Process>>,
    frames: Vec<Frame>,
    /// The frames buffered when the capture ended, once it has.
    finished_frames: Option<usize>,
    finished_signal: Notify,
    request: Request,
    /// The one preview in flight; none is started once the capture has ended.
    preview: Option<Sent>,
    /// The frames the last preview started with.
    previewed_frames: usize,
    /// The text of the last preview shown.
    shown: String,
    /// The language the latest non-empty preview or the final answer detected, which the final
    /// pass reuses and `language()` reports.
    language: Option<String>,
}

fn stopped() -> RecognizerError {
    RecognizerError::said("Speech transcription stopped unexpectedly. Nothing was delivered.")
}

impl<L: Launcher> Shared<L> {
    fn transcription_metric(
        &self,
        running: &Running<L::Process>,
        outcome: &str,
        at: Instant,
        reading: Reading,
        reused_language: bool,
        seconds: Option<f64>,
    ) {
        let mut fields = json!({"engine": "whisper_helper", "model": self.name});
        if let Some(seconds) = seconds {
            fields["audio_seconds"] = json!(seconds);
        }
        if reading == Reading::Preview {
            fields["preview"] = json!(true);
        }
        if reused_language {
            fields["preview_language"] = json!(true);
        }
        self.metrics.metric(
            Event::LocalStt,
            outcome,
            Some(at.elapsed()),
            running.device.tag(fields),
        );
    }
}

impl<L: Launcher> WhisperSession<L> {
    /// Transcribes `frames` in the background.
    fn send(&self, frames: Vec<Frame>, reading: Reading) -> Sent {
        let (sender, reply) = oneshot::channel();
        let running = Arc::clone(&self.running);
        let shared = Arc::clone(&self.shared);
        let prompt = (!self.shared.words.is_empty()).then(|| self.shared.words.hint());
        let known_language = match reading {
            Reading::Preview => None,
            Reading::Final => self.language.clone(),
        };
        let at = Instant::now();
        let task = tokio::spawn(async move {
            let seconds = audio_seconds(frames.len());
            let result = if frames.is_empty() {
                Ok(Transcript {
                    text: String::new(),
                    language: None,
                })
            } else {
                let audio = wav(frames.as_flattened());
                let mut fields = match &known_language {
                    Some(language) => vec![("response_format", "json"), ("language", language)],
                    // Only `verbose_json` names the detected language. Its token timestamps would
                    // break the text every 60 characters, also inside words.
                    None => vec![
                        ("response_format", "verbose_json"),
                        ("language", "auto"),
                        ("token_timestamps", "false"),
                    ],
                };
                if let Some(prompt) = &prompt {
                    // VAD keeps the prompt out of a capture with no speech, which whisper would echo.
                    fields.push(("vad", "true"));
                    fields.push(("prompt", prompt.as_str()));
                }
                let timeout = reading.timeout(frames.len());
                infer(&running.client, running.port, &fields, &audio, timeout).await
            };
            shared.transcription_metric(
                &running,
                if result.is_ok() { "ok" } else { "error" },
                at,
                reading,
                known_language.is_some(),
                Some(seconds),
            );
            let _ = sender.send(result.map_err(|failure| failure.error()));
        });
        Sent { reply, task, at }
    }

    /// Starts a preview of the whole capture so far when none is running and enough new audio has arrived.
    fn start_preview(&mut self) {
        if !self.shared.backend.previews()
            || self.finished_frames.is_some()
            || self.preview.is_some()
            || crate::frame::audio_time(self.frames.len()) < PREVIEW_MIN_AUDIO
            || crate::frame::audio_time(self.frames.len() - self.previewed_frames) < PREVIEW_STEP
        {
            return;
        }
        self.previewed_frames = self.frames.len();
        self.preview = Some(self.send(self.frames.clone(), Reading::Preview));
    }

    /// Drops the preview in flight and tells whether the helper was still working on it.
    fn stop_preview(&mut self) -> bool {
        let Some(preview) = self.preview.take() else {
            return false;
        };
        if preview.task.is_finished() {
            return false;
        }
        preview.task.abort();
        self.shared.transcription_metric(
            &self.running,
            "cancelled",
            preview.at,
            Reading::Preview,
            false,
            Some(audio_seconds(self.previewed_frames)),
        );
        true
    }

    /// The text of the whole capture, requested once it has ended.
    async fn final_event(&mut self) -> Result<RecognizerEvent, RecognizerError> {
        if matches!(self.request, Request::Buffering) {
            let frames = std::mem::take(&mut self.frames);
            self.request = Request::Sent(self.send(frames, Reading::Final));
        }
        let Request::Sent(Sent { reply, .. }) = &mut self.request else {
            return Err(stopped());
        };
        let answer = reply.await;
        let ok = matches!(answer, Ok(Ok(_)));
        self.request = Request::Answered { ok };
        match answer {
            Ok(Ok(transcript)) => {
                if let Some(language) = transcript.language {
                    self.language = Some(language);
                }
                let cleaned = whole_clip::clean(&transcript.text, &self.shared.words);
                if let Some(dropped) = cleaned.dropped {
                    whole_clip::record(&self.shared.metrics, dropped, "whisper_helper");
                }
                Ok(RecognizerEvent::Final(cleaned.text))
            }
            Ok(Err(error)) => Err(error),
            Err(_) => Err(stopped()),
        }
    }
}

impl<L: Launcher> RecognizerSession for WhisperSession<L> {
    fn buffers_audio(&self) -> bool {
        true
    }

    fn final_wait(&self) -> Duration {
        request_timeout(self.finished_frames.unwrap_or(self.frames.len())) + FINAL_MARGIN
    }

    fn language(&self) -> Option<Language> {
        self.language.as_deref().and_then(Language::detected)
    }

    #[expect(
        clippy::unused_async_trait_impl,
        reason = "Marks the final frame count, aborts any preview and wakes next_event without awaiting."
    )]
    async fn finish_audio(&mut self) -> Result<(), RecognizerError> {
        self.finished_frames = Some(self.frames.len());
        self.stop_preview();
        self.finished_signal.notify_one();
        Ok(())
    }

    #[expect(
        clippy::unused_async_trait_impl,
        reason = "Buffers one frame and can spawn a preview; next_event awaits the reply."
    )]
    async fn send_frame(&mut self, frame: &Frame) -> Result<(), RecognizerError> {
        self.frames.push(*frame);
        self.start_preview();
        Ok(())
    }

    async fn next_event(&mut self) -> Result<RecognizerEvent, RecognizerError> {
        loop {
            if self.finished_frames.is_some() {
                return self.final_event().await;
            }
            let Some(preview) = &mut self.preview else {
                self.finished_signal.notified().await;
                continue;
            };
            tokio::select! {
                () = self.finished_signal.notified() => {}
                answer = &mut preview.reply => {
                    self.preview = None;
                    let text = if let Ok(Ok(transcript)) = answer {
                        if !transcript.text.is_empty()
                            && let Some(language) = transcript.language
                        {
                            self.language = Some(language);
                        }
                        let cleaned = whole_clip::clean(&transcript.text, &self.shared.words);
                        if let Some(dropped) = cleaned.dropped {
                            whole_clip::record(&self.shared.metrics, dropped, "whisper_helper");
                        }
                        Some(cleaned.text)
                    } else {
                        None
                    };
                    self.start_preview();
                    if let Some(text) = text
                        && !text.is_empty()
                        && text != self.shown
                    {
                        self.shown.clone_from(&text);
                        return Ok(RecognizerEvent::Partial(text));
                    }
                }
            }
        }
    }

    async fn cancel(self) {}

    async fn close(self) {}
}

impl<L: Launcher> Drop for WhisperSession<L> {
    fn drop(&mut self) {
        let mut busy = self.stop_preview();
        match &self.request {
            Request::Buffering | Request::Answered { ok: true } => {}
            Request::Answered { ok: false } => busy = true,
            Request::Sent(Sent { task, at, .. }) => {
                task.abort();
                self.shared.transcription_metric(
                    &self.running,
                    "cancelled",
                    *at,
                    Reading::Final,
                    self.language.is_some(),
                    None,
                );
                busy = true;
            }
        }
        if busy {
            self.shared.discard(&self.running);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
