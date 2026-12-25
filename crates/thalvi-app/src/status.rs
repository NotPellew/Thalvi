//! What the UI is told: the engine's state, the pause switch and the delivery outcome as one typed status.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::Serialize;
use thalvi_desktop::capture::{CaptureRoute, EndingPauses};
use thalvi_desktop::device::{Export, Step};
use thalvi_desktop::draft::Recent;
use thalvi_desktop::engine::{EngineState, SubmitPreview};
use thalvi_desktop::report::{UserError, causes};

pub const STARTING_NOTICE: &str = "Starting listening. The microphone is not ready yet.";
pub const WAKE_DOWNLOAD_NOTICE: &str = "Downloading the wake word model.";

/// A lighter on-device model the user can switch to after their model could not keep up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LighterModel {
    /// The catalog name the settings store.
    pub name: &'static str,
    /// What Settings calls it.
    pub title: &'static str,
}

/// The most characters of a dictation the list keeps; the overlay cuts them to its own width.
const PICK_CHARS: usize = 120;

/// One line of the open list of recent dictations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickRow {
    /// The start of the text, on one line.
    pub text: String,
    /// How long ago it was dictated, such as `14m`.
    pub age: String,
}

impl PickRow {
    /// The line for `dictation`, seen at `now_ms`.
    #[must_use]
    pub fn new(dictation: &Recent, now_ms: u64) -> Self {
        let words: Vec<&str> = dictation.text.split_whitespace().take(PICK_CHARS).collect();
        let minutes = now_ms.saturating_sub(dictation.timestamp_ms) / 60_000;
        Self {
            text: words.join(" ").chars().take(PICK_CHARS).collect(),
            age: match minutes {
                0 => "now".to_owned(),
                1..60 => format!("{minutes}m"),
                60..1440 => format!("{}h", minutes / 60),
                _ => format!("{}d", minutes / 1440),
            },
        }
    }
}

/// The status event's payload; its JSON form is the contract with the TypeScript UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(
    tag = "state",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Status {
    Paused,
    Listening,
    /// Listening with the wake word off: only the hold keys start a capture.
    KeyboardOnly,
    /// The wake word was heard and the recognizer is connecting.
    Starting {
        target: Option<String>,
        /// The speech model is being read from disk; what the user says is kept until it is ready.
        #[serde(skip)]
        loading: bool,
    },
    RecordingAudio {
        #[serde(skip)]
        pastes: bool,
        /// Overlay only. Settings and control clients receive no transcript.
        #[serde(skip)]
        preview: Option<String>,
    },
    /// The held paste-last key lists the recent dictations.
    Picking {
        /// Overlay only, newest first. Settings and control clients receive no transcript.
        #[serde(skip)]
        rows: Vec<PickRow>,
        #[serde(skip)]
        selected: usize,
    },
    Capturing {
        target: Option<String>,
        committed: String,
        partial: Option<String>,
        /// What the user should know while the capture goes on; none holds dictated words.
        notice: Option<String>,
    },
    Pending {
        target: Option<String>,
        route: CaptureRoute,
        text: String,
        waiting_for_quiet: bool,
        /// The pause configured for `route`.
        pause_ms: u64,
        /// The action is a copy to the clipboard, whatever the route.
        copies: bool,
        /// The exact text behind a Submit must be visible during review.
        #[serde(skip)]
        final_confirmation: Option<SubmitPreview>,
    },
    /// The writing model is putting the dictation into proper text; `text` is what has come in so far.
    Writing {
        target: Option<String>,
        text: String,
    },
    /// The writing model is reasoning and has written no text yet.
    Thinking {
        target: Option<String>,
    },
    /// The chat model on this computer is starting before it writes; `again` after it stopped.
    StartingChat {
        target: Option<String>,
        again: bool,
    },
    /// The delivery is running, or the user's capture is being finished.
    Working {
        target: Option<String>,
        route: CaptureRoute,
    },
    /// A buffered live recognizer is transcribing a capture after release or a voice pause.
    Transcribing {
        target: Option<String>,
        route: CaptureRoute,
    },
    /// A released hold whose recognizer was still behind is finishing the words said before the
    /// release; it can still be cancelled.
    Finishing {
        target: Option<String>,
        route: CaptureRoute,
    },
    /// A dictation is being cleaned before it is pasted; it can still be cancelled.
    CleaningUp {
        target: Option<String>,
    },
    Done {
        target: Option<String>,
        route: CaptureRoute,
        notice: String,
        /// Whether the wake word starts the next capture, for the resting indicator.
        #[serde(skip)]
        wake_words: bool,
    },
    Failed {
        notice: String,
        /// `notice` as one short line that fits the overlay.
        headline: String,
        /// The technical causes behind `notice`, outermost first, for the error report.
        causes: Vec<String>,
        kind: FailureKind,
        /// A lighter on-device model to offer after this computer could not keep up.
        offer: Option<LighterModel>,
    },
    /// A model is being fetched or loaded. For the speech model the wake word already works.
    Loading {
        notice: String,
        /// Files are being downloaded; only then does the overlay say so.
        #[serde(skip)]
        downloading: bool,
    },
}

impl Status {
    pub(crate) const fn cancellable(&self) -> bool {
        matches!(
            self,
            Self::Starting { .. }
                | Self::Capturing { .. }
                | Self::Working {
                    route: CaptureRoute::Control,
                    ..
                }
                | Self::Finishing {
                    route: CaptureRoute::Control,
                    ..
                }
                | Self::Transcribing {
                    route: CaptureRoute::Control,
                    ..
                }
                | Self::RecordingAudio { .. }
                | Self::Pending { .. }
                | Self::Writing { .. }
                | Self::CleaningUp { .. }
                | Self::Thinking { .. }
                | Self::StartingChat { .. }
        )
    }

    /// Whether the overlay must show these exact words before they are sent.
    pub(crate) const fn requires_final_preview(&self) -> bool {
        self.final_preview().is_some()
    }

    /// Whether the overlay shows this even when it is switched off: the user answers what it shows.
    pub(crate) const fn needs_overlay(&self) -> bool {
        self.requires_final_preview() || matches!(self, Self::Picking { .. })
    }

    /// The lighter model this failure offers, if any.
    #[must_use]
    pub fn offer(&self) -> Option<LighterModel> {
        match self {
            Self::Failed { offer, .. } => *offer,
            _ => None,
        }
    }

    pub(crate) const fn final_preview(&self) -> Option<&SubmitPreview> {
        match self {
            Self::Pending {
                final_confirmation, ..
            } => final_confirmation.as_ref(),
            _ => None,
        }
    }
}

/// What a failure stopped, which decides what the overlay's label may claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FailureKind {
    /// A capture's text or recording was not delivered to its destination.
    Delivery,
    /// The speech recognizer could not be loaded or could not take a capture.
    Recognizer,
    /// Anything else: a model, the microphone, a refused key press.
    Other,
}

/// What went wrong: the notice for the user and the technical causes for the error report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub notice: String,
    pub headline: String,
    pub causes: Vec<String>,
    pub kind: FailureKind,
}

impl Failure {
    /// `error`'s `Display` as the notice, its headline and its source chain as the causes.
    #[must_use]
    pub fn of(error: &(impl UserError + 'static)) -> Self {
        Self {
            notice: error.to_string(),
            headline: error.headline(),
            causes: causes(error),
            kind: FailureKind::Other,
        }
    }
}

/// The latest failure the status showed. Only a newer failure replaces it, so it outlives the
/// overlay hiding it and the status recovering.
#[derive(Clone, Debug, Default)]
pub struct LastError(Arc<Mutex<Option<Failure>>>);

impl LastError {
    /// Keeps `status` if it is a failure.
    pub fn record(&self, status: &Status) {
        if let Status::Failed {
            notice,
            headline,
            causes,
            kind,
            ..
        } = status
        {
            *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(Failure {
                notice: notice.clone(),
                headline: headline.clone(),
                causes: causes.clone(),
                kind: *kind,
            });
        }
    }

    #[must_use]
    pub fn get(&self) -> Option<Failure> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Keeps an overlay failure the status did not already show, so the tray and Settings can.
    /// The same notice again changes nothing.
    pub fn note(&self, failure: Failure) {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if held
            .as_ref()
            .is_some_and(|kept| kept.notice == failure.notice)
        {
            return;
        }
        *held = Some(failure);
    }

    /// Drops the overlay failure once the surface is showing again.
    pub fn clear_overlay(&self) {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if held
            .as_ref()
            .is_some_and(|failure| failure.headline == "Status overlay unavailable")
        {
            *held = None;
        }
    }
}

/// What the notice says while the speech model loads: from disk, or which download it is waiting for and how far it is.
#[must_use]
pub fn load_notice(step: Step) -> String {
    let (download, percent) = match step {
        Step::Reading => return "Loading the speech model.".to_owned(),
        Step::Fetching(download) => (download, None),
        Step::Downloading(download, percent) => (download, Some(percent)),
    };
    let size = format_size(download.size);
    match (download.export, percent) {
        (Export::Cpu, None) => format!("Loading the speech model. Downloading about {size}."),
        (Export::Gpu, None) => {
            format!("Loading the speech model. Downloading the model for the GPU, about {size}.")
        }
        (Export::Cpu, Some(percent)) => {
            format!("Downloading the speech model, about {size} \u{2014} {percent}%")
        }
        (Export::Gpu, Some(percent)) => {
            format!("Downloading the model for the GPU, about {size} \u{2014} {percent}%")
        }
    }
}

/// Settings' size text: one decimal gigabyte from a billion bytes, otherwise whole megabytes.
fn format_size(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        let tenths = (bytes + 50_000_000) / 100_000_000;
        format!("{}.{} GB", tenths / 10, tenths % 10)
    } else {
        format!("{} MB", (bytes + 500_000) / 1_000_000)
    }
}

/// What the runner reports besides the engine's own state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Follow the engine.
    Idle,
    /// Models or the microphone are starting.
    Starting,
    /// A wake word model is downloading.
    WakeDownload,
    /// The microphone is closed.
    Paused,
    /// The held paste-last key lists the recent dictations, newest first.
    Picking { rows: Vec<PickRow>, selected: usize },
    /// An accepted capture is being delivered.
    Delivering(CaptureRoute),
    /// The last capture was delivered, until the next one starts.
    Done { route: CaptureRoute, notice: String },
    /// The last capture or the microphone failed, until the next one starts or listening resumes.
    Failed(Failure),
}

/// Everything the status is derived from.
#[derive(Clone, Debug)]
pub struct View {
    pub mode: Mode,
    pub engine: EngineState,
    /// The window bound at the latest wake.
    pub target: Option<String>,
    /// This capture only copies to the clipboard, without trying to paste.
    pub copies: bool,
    pub pauses: EndingPauses,
    /// What the speech model needs, while it loads.
    pub loading: Option<Step>,
    /// The wake word starts captures; off, listening is for the hold keys alone.
    pub wake_words: bool,
    /// A settings change that rebuilds the engine is queued or running; holds status at Loading until listening resumes.
    pub rebuilding: bool,
    /// A lighter model offered after the failure in `mode`.
    pub offer: Option<LighterModel>,
}

impl View {
    fn loading_status(&self) -> Option<Status> {
        if self.rebuilding
            && matches!(self.engine, EngineState::Listening)
            && !matches!(
                self.mode,
                Mode::Paused | Mode::WakeDownload | Mode::Picking { .. } | Mode::Delivering(_)
            )
        {
            return Some(Status::Loading {
                notice: STARTING_NOTICE.to_owned(),
                downloading: false,
            });
        }
        if let (Some(step), EngineState::Listening, Mode::Idle | Mode::Done { .. }) =
            (self.loading, &self.engine, &self.mode)
        {
            return Some(Status::Loading {
                notice: load_notice(step),
                downloading: matches!(step, Step::Fetching(_) | Step::Downloading(..)),
            });
        }
        None
    }

    #[must_use]
    pub fn status(&self) -> Status {
        if let Some(status) = self.loading_status() {
            return status;
        }
        let target = self.target.clone();
        match (&self.mode, &self.engine) {
            (Mode::Starting, _) => Status::Loading {
                notice: STARTING_NOTICE.to_owned(),
                downloading: false,
            },
            (Mode::WakeDownload, _) => Status::Loading {
                notice: WAKE_DOWNLOAD_NOTICE.to_owned(),
                downloading: true,
            },
            (Mode::Paused, _) => Status::Paused,
            (Mode::Picking { rows, selected }, _) => Status::Picking {
                rows: rows.clone(),
                selected: *selected,
            },
            (Mode::Delivering(route), _) => Status::Working {
                target,
                route: *route,
            },
            (Mode::Done { route, notice }, EngineState::Listening) => Status::Done {
                target,
                route: *route,
                notice: notice.clone(),
                wake_words: self.wake_words,
            },
            (Mode::Failed(failure), EngineState::Listening) => Status::Failed {
                notice: failure.notice.clone(),
                headline: failure.headline.clone(),
                causes: failure.causes.clone(),
                kind: failure.kind,
                offer: self.offer,
            },
            (Mode::Idle | Mode::Done { .. } | Mode::Failed(_), engine) => {
                self.engine_status(target, engine)
            }
        }
    }

    fn engine_status(&self, target: Option<String>, engine: &EngineState) -> Status {
        match engine {
            EngineState::Listening if self.wake_words => Status::Listening,
            EngineState::Listening => Status::KeyboardOnly,
            EngineState::StartingCapture | EngineState::LoadingModel => Status::Starting {
                target,
                loading: matches!(engine, EngineState::LoadingModel),
            },
            EngineState::Capturing {
                committed,
                partial,
                notice,
            } => Status::Capturing {
                target,
                committed: committed.clone(),
                partial: partial.clone(),
                notice: notice.clone(),
            },
            EngineState::RecordingAudio { preview } => Status::RecordingAudio {
                pastes: !self.copies,
                preview: preview.clone(),
            },
            EngineState::PendingEnding {
                route,
                text,
                waiting_for_quiet,
                preview,
            } => self.pending_status(
                target,
                *route,
                text,
                *waiting_for_quiet,
                None,
                preview.as_ref(),
            ),
            EngineState::TranscribingLive { route } => Status::Transcribing {
                target,
                route: *route,
            },
            EngineState::Finishing { route } => Status::Finishing {
                target,
                route: *route,
            },
            EngineState::CleaningUp => Status::CleaningUp { target },
            EngineState::Writing { text } => Status::Writing {
                target,
                text: text.clone(),
            },
            EngineState::Thinking => Status::Thinking { target },
            EngineState::StartingChat { again } => Status::StartingChat {
                target,
                again: *again,
            },
        }
    }

    fn pending_status(
        &self,
        target: Option<String>,
        route: CaptureRoute,
        text: &str,
        waiting_for_quiet: bool,
        pause_override: Option<Duration>,
        preview: Option<&SubmitPreview>,
    ) -> Status {
        let pause = pause_override.unwrap_or_else(|| self.pauses.get(route));
        Status::Pending {
            target,
            route,
            text: text.to_owned(),
            waiting_for_quiet,
            pause_ms: u64::try_from(pause.as_millis()).unwrap_or(u64::MAX),
            copies: self.copies,
            final_confirmation: preview.cloned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use thalvi_desktop::device::Download;
    use thalvi_desktop::recognizer::{ConnectFailure, Detail, RecognizerError, SpeechSource};

    use super::*;

    fn view(mode: Mode, engine: EngineState) -> View {
        View {
            mode,
            engine,
            target: Some("kitty".to_owned()),
            copies: false,
            pauses: EndingPauses::default(),
            loading: None,
            wake_words: true,
            rebuilding: false,
            offer: None,
        }
    }

    fn kitty() -> String {
        "kitty".to_owned()
    }

    fn pending(route: CaptureRoute, waiting_for_quiet: bool) -> EngineState {
        EngineState::PendingEnding {
            route,
            text: "hello".to_owned(),
            waiting_for_quiet,
            preview: None,
        }
    }

    #[test]
    fn listening_is_with_wake_words_keyboard_only_or_paused_and_nothing_else_changes() {
        // (mode, engine, wake words on, status)
        let cases = [
            (Mode::Idle, EngineState::Listening, true, Status::Listening),
            (
                Mode::Idle,
                EngineState::Listening,
                false,
                Status::KeyboardOnly,
            ),
            (Mode::Paused, EngineState::Listening, true, Status::Paused),
            (Mode::Paused, EngineState::Listening, false, Status::Paused),
            (
                Mode::Idle,
                EngineState::StartingCapture,
                false,
                Status::Starting {
                    target: Some(kitty()),
                    loading: false,
                },
            ),
            (
                Mode::Done {
                    route: CaptureRoute::Paste,
                    notice: "Pasted.".to_owned(),
                },
                EngineState::Listening,
                false,
                Status::Done {
                    target: Some(kitty()),
                    route: CaptureRoute::Paste,
                    notice: "Pasted.".to_owned(),
                    wake_words: false,
                },
            ),
        ];
        for (mode, engine, wake_words, expected) in cases {
            let status = View {
                wake_words,
                ..view(mode, engine)
            }
            .status();
            assert_eq!(status, expected, "wake words {wake_words}");
        }
    }

    #[test]
    fn the_status_follows_the_engine() {
        let cases = [
            (EngineState::Listening, Status::Listening),
            (
                EngineState::StartingCapture,
                Status::Starting {
                    target: Some(kitty()),
                    loading: false,
                },
            ),
            (
                capturing(),
                Status::Capturing {
                    target: Some(kitty()),
                    committed: "hello".to_owned(),
                    partial: Some("wor".to_owned()),
                    notice: None,
                },
            ),
            (
                EngineState::Capturing {
                    committed: "hello".to_owned(),
                    partial: None,
                    notice: Some("Heard \u{201c}paste that\u{201d}.".to_owned()),
                },
                Status::Capturing {
                    target: Some(kitty()),
                    committed: "hello".to_owned(),
                    partial: None,
                    notice: Some("Heard \u{201c}paste that\u{201d}.".to_owned()),
                },
            ),
            (
                EngineState::Writing {
                    text: "Hello, ".to_owned(),
                },
                Status::Writing {
                    target: Some(kitty()),
                    text: "Hello, ".to_owned(),
                },
            ),
            (
                EngineState::Thinking,
                Status::Thinking {
                    target: Some(kitty()),
                },
            ),
            (
                EngineState::StartingChat { again: true },
                Status::StartingChat {
                    target: Some(kitty()),
                    again: true,
                },
            ),
            (
                EngineState::Finishing {
                    route: CaptureRoute::Write,
                },
                Status::Finishing {
                    target: Some(kitty()),
                    route: CaptureRoute::Write,
                },
            ),
            (
                EngineState::TranscribingLive {
                    route: CaptureRoute::Paste,
                },
                Status::Transcribing {
                    target: Some(kitty()),
                    route: CaptureRoute::Paste,
                },
            ),
        ];
        for (engine, expected) in cases {
            let label = format!("{engine:?}");
            assert_eq!(view(Mode::Idle, engine).status(), expected, "{label}");
        }
    }

    #[test]
    fn pending_status_keeps_the_route_text_and_timing_of_the_ending() {
        for (route, waiting_for_quiet, pause_ms) in [
            (CaptureRoute::Submit, true, 2500),
            (CaptureRoute::Paste, false, 700),
            (CaptureRoute::Write, false, 700),
        ] {
            assert_eq!(
                view(Mode::Idle, pending(route, waiting_for_quiet)).status(),
                Status::Pending {
                    target: Some(kitty()),
                    route,
                    text: "hello".to_owned(),
                    waiting_for_quiet,
                    pause_ms,
                    copies: false,
                    final_confirmation: None,
                },
                "{route:?}",
            );
        }
    }

    #[test]
    fn the_runner_overrides_the_engine_until_the_next_capture_starts() {
        let done = Mode::Done {
            route: CaptureRoute::Paste,
            notice: "Delivered.".to_owned(),
        };
        let failed = Mode::Failed(Failure {
            kind: FailureKind::Other,
            notice: "The microphone is off.".to_owned(),
            headline: "Failed".to_owned(),
            causes: Vec::new(),
        });
        let cases = [
            (
                Mode::Starting,
                EngineState::Listening,
                Status::Loading {
                    notice: STARTING_NOTICE.to_owned(),
                    downloading: false,
                },
            ),
            (
                Mode::WakeDownload,
                EngineState::Listening,
                Status::Loading {
                    notice: WAKE_DOWNLOAD_NOTICE.to_owned(),
                    downloading: true,
                },
            ),
            (Mode::Paused, capturing(), Status::Paused),
            (
                Mode::Delivering(CaptureRoute::Submit),
                EngineState::Listening,
                Status::Working {
                    target: Some(kitty()),
                    route: CaptureRoute::Submit,
                },
            ),
            (
                done.clone(),
                EngineState::Listening,
                Status::Done {
                    target: Some(kitty()),
                    route: CaptureRoute::Paste,
                    notice: "Delivered.".to_owned(),
                    wake_words: true,
                },
            ),
            (
                done.clone(),
                EngineState::StartingCapture,
                Status::Starting {
                    target: Some(kitty()),
                    loading: false,
                },
            ),
            (
                done,
                EngineState::LoadingModel,
                Status::Starting {
                    target: Some(kitty()),
                    loading: true,
                },
            ),
            (
                failed.clone(),
                EngineState::Listening,
                Status::Failed {
                    kind: FailureKind::Other,
                    offer: None,
                    notice: "The microphone is off.".to_owned(),
                    headline: "Failed".to_owned(),
                    causes: Vec::new(),
                },
            ),
            (
                failed,
                capturing(),
                Status::Capturing {
                    target: Some(kitty()),
                    committed: "hello".to_owned(),
                    partial: Some("wor".to_owned()),
                    notice: None,
                },
            ),
        ];
        for (mode, engine, expected) in cases {
            let label = format!("{mode:?} {engine:?}");
            assert_eq!(view(mode, engine).status(), expected, "{label}");
        }
    }

    #[test]
    fn the_loading_notice_names_the_download_and_its_percent_and_the_overlay_shows_only_downloads()
    {
        use Export::{Cpu, Gpu};
        use thalvi_desktop::models::{CatalogSpeech, WHISPER_TURBO};
        let cpu = |model: CatalogSpeech| Download {
            export: Cpu,
            size: model.assets().size(),
        };
        let Some(unified_gpu) = CatalogSpeech::Unified160ms.gpu_assets() else {
            panic!("Nemotron Unified has GPU files");
        };
        let gpu = Download {
            export: Gpu,
            size: unified_gpu.size(),
        };
        let whisper = Download {
            export: Cpu,
            size: WHISPER_TURBO.size(),
        };
        for (step, notice, downloading) in [
            (Step::Reading, "Loading the speech model.", false),
            (
                Step::Fetching(whisper),
                "Loading the speech model. Downloading about 575 MB.",
                true,
            ),
            (
                Step::Fetching(cpu(CatalogSpeech::Nemotron160ms)),
                "Loading the speech model. Downloading about 662 MB.",
                true,
            ),
            (
                Step::Downloading(cpu(CatalogSpeech::Unified160ms), 7),
                "Downloading the speech model, about 647 MB \u{2014} 7%",
                true,
            ),
            (
                Step::Downloading(cpu(CatalogSpeech::ParakeetTdtV3), 40),
                "Downloading the speech model, about 671 MB \u{2014} 40%",
                true,
            ),
            (
                Step::Fetching(gpu),
                "Loading the speech model. Downloading the model for the GPU, about 1.3 GB.",
                true,
            ),
            (
                Step::Downloading(gpu, 100),
                "Downloading the model for the GPU, about 1.3 GB \u{2014} 100%",
                true,
            ),
        ] {
            let mut view = view(Mode::Idle, EngineState::Listening);
            view.loading = Some(step);
            assert_eq!(
                view.status(),
                Status::Loading {
                    notice: notice.to_owned(),
                    downloading
                },
                "{step:?}"
            );
        }
    }

    #[test]
    fn loading_the_speech_model_shows_until_a_capture_starts_a_failure_or_a_pause() {
        let loading = |mode, engine| {
            let mut view = view(mode, engine);
            view.loading = Some(Step::Reading);
            view.status()
        };
        let notice = || "Loading the speech model.".to_owned();
        for mode in [
            Mode::Idle,
            Mode::Done {
                route: CaptureRoute::Paste,
                notice: String::new(),
            },
        ] {
            assert_eq!(
                loading(mode, EngineState::Listening),
                Status::Loading {
                    notice: notice(),
                    downloading: false
                }
            );
        }
        assert_eq!(
            loading(
                Mode::Failed(Failure {
                    kind: FailureKind::Other,
                    notice: "The microphone is off.".to_owned(),
                    headline: "Failed".to_owned(),
                    causes: vec!["open failed".to_owned()],
                }),
                EngineState::Listening
            ),
            Status::Failed {
                kind: FailureKind::Other,
                offer: None,
                notice: "The microphone is off.".to_owned(),
                headline: "Failed".to_owned(),
                causes: vec!["open failed".to_owned()],
            }
        );
        assert_eq!(
            loading(Mode::Paused, EngineState::Listening),
            Status::Paused
        );
        assert_eq!(
            loading(Mode::Idle, EngineState::StartingCapture),
            Status::Starting {
                target: Some(kitty()),
                loading: false
            }
        );
    }

    #[test]
    fn rebuilding_shows_loading_until_done_without_hiding_pause_downloads_or_captures() {
        let starting = Status::Loading {
            notice: STARTING_NOTICE.to_owned(),
            downloading: false,
        };
        let cases = [
            (Mode::Idle, EngineState::Listening, starting.clone()),
            (
                Mode::Done {
                    route: CaptureRoute::Paste,
                    notice: "Pasted.".to_owned(),
                },
                EngineState::Listening,
                starting.clone(),
            ),
            (
                Mode::Failed(Failure {
                    kind: FailureKind::Other,
                    notice: "Old failure.".to_owned(),
                    headline: "Failed".to_owned(),
                    causes: Vec::new(),
                }),
                EngineState::Listening,
                starting,
            ),
            (Mode::Paused, EngineState::Listening, Status::Paused),
            (
                Mode::WakeDownload,
                EngineState::Listening,
                Status::Loading {
                    notice: WAKE_DOWNLOAD_NOTICE.to_owned(),
                    downloading: true,
                },
            ),
            (
                Mode::Delivering(CaptureRoute::Paste),
                EngineState::Listening,
                Status::Working {
                    target: Some(kitty()),
                    route: CaptureRoute::Paste,
                },
            ),
            (
                Mode::Idle,
                capturing(),
                Status::Capturing {
                    target: Some(kitty()),
                    committed: "hello".to_owned(),
                    partial: Some("wor".to_owned()),
                    notice: None,
                },
            ),
        ];
        for (mode, engine, expected) in cases {
            let mut v = view(mode.clone(), engine.clone());
            v.rebuilding = true;
            assert_eq!(v.status(), expected, "{mode:?} {engine:?}");
        }
    }

    fn capturing() -> EngineState {
        EngineState::Capturing {
            committed: "hello".to_owned(),
            partial: Some("wor".to_owned()),
            notice: None,
        }
    }

    /// The statuses up to the end of a capture and the JSON the UI reads for each.
    fn capture_statuses() -> Vec<(Status, serde_json::Value)> {
        vec![
            (
                Status::RecordingAudio {
                    pastes: true,
                    preview: Some("private words".to_owned()),
                },
                json!({"state": "recordingAudio"}),
            ),
            (
                Status::Picking {
                    rows: vec![PickRow {
                        text: "secret words".to_owned(),
                        age: "2m".to_owned(),
                    }],
                    selected: 0,
                },
                json!({"state": "picking"}),
            ),
            (Status::Paused, json!({"state": "paused"})),
            (Status::Listening, json!({"state": "listening"})),
            (Status::KeyboardOnly, json!({"state": "keyboardOnly"})),
            (
                Status::Starting {
                    target: None,
                    loading: false,
                },
                json!({"state": "starting", "target": null}),
            ),
            (
                Status::Capturing {
                    target: Some(kitty()),
                    committed: "a".to_owned(),
                    partial: None,
                    notice: None,
                },
                json!({"state": "capturing", "target": "kitty", "committed": "a", "partial": null, "notice": null}),
            ),
            (
                Status::Capturing {
                    target: None,
                    committed: "a".to_owned(),
                    partial: None,
                    notice: Some("Say it again.".to_owned()),
                },
                json!({"state": "capturing", "target": null, "committed": "a", "partial": null, "notice": "Say it again."}),
            ),
            (
                Status::Pending {
                    target: Some(kitty()),
                    route: CaptureRoute::Submit,
                    text: "hi".to_owned(),
                    waiting_for_quiet: false,
                    pause_ms: 2500,
                    copies: true,
                    final_confirmation: None,
                },
                json!({"state": "pending", "target": "kitty", "route": "submit", "text": "hi",
                       "waitingForQuiet": false, "pauseMs": 2500, "copies": true}),
            ),
        ]
    }

    /// The statuses after a capture ends and the JSON the UI reads for each.
    fn after_capture_statuses() -> Vec<(Status, serde_json::Value)> {
        vec![
            (
                Status::Writing {
                    target: None,
                    text: "Dear".to_owned(),
                },
                json!({"state": "writing", "target": null, "text": "Dear"}),
            ),
            (
                Status::Thinking { target: None },
                json!({"state": "thinking", "target": null}),
            ),
            (
                Status::StartingChat {
                    target: Some(kitty()),
                    again: true,
                },
                json!({"state": "startingChat", "target": "kitty", "again": true}),
            ),
            (
                Status::Working {
                    target: Some(kitty()),
                    route: CaptureRoute::Task,
                },
                json!({"state": "working", "target": "kitty", "route": "task"}),
            ),
            (
                Status::Transcribing {
                    target: None,
                    route: CaptureRoute::Paste,
                },
                json!({"state": "transcribing", "target": null, "route": "paste"}),
            ),
            (
                Status::Finishing {
                    target: None,
                    route: CaptureRoute::Write,
                },
                json!({"state": "finishing", "target": null, "route": "write"}),
            ),
            (
                Status::CleaningUp { target: None },
                json!({"state": "cleaningUp", "target": null}),
            ),
            (
                Status::Done {
                    target: Some(kitty()),
                    route: CaptureRoute::Paste,
                    notice: "Delivered.".to_owned(),
                    wake_words: true,
                },
                json!({"state": "done", "target": "kitty", "route": "paste", "notice": "Delivered."}),
            ),
            (
                Status::Failed {
                    kind: FailureKind::Other,
                    offer: None,
                    notice: "No.".to_owned(),
                    headline: "No".to_owned(),
                    causes: vec!["connection refused (os error 111)".to_owned()],
                },
                json!({"state": "failed", "notice": "No.", "headline": "No", "causes": ["connection refused (os error 111)"], "kind": "other", "offer": null}),
            ),
            (
                Status::Loading {
                    notice: "Wait.".to_owned(),
                    downloading: true,
                },
                json!({"state": "loading", "notice": "Wait."}),
            ),
        ]
    }

    #[test]
    fn the_status_is_the_json_the_ui_reads() {
        let cases = [capture_statuses(), after_capture_statuses()].concat();
        let contract = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui/src/contract.ts"),
        )
        .unwrap();
        let union = contract
            .split("export type Status =")
            .nth(1)
            .and_then(|rest| rest.split("\n\n").next())
            .unwrap();
        // Each variant's state and the fields it declares, comments left out.
        let declared: std::collections::BTreeMap<&str, std::collections::BTreeSet<&str>> = union
            .split("\n  | {")
            .filter_map(|variant| {
                let fields: std::collections::BTreeSet<&str> = variant
                    .split("/**")
                    .enumerate()
                    .map(|(at, part)| {
                        if at == 0 {
                            part
                        } else {
                            part.split_once("*/").map_or("", |(_, code)| code)
                        }
                    })
                    .flat_map(|code| {
                        code.lines()
                            .map(|line| line.split("//").next().unwrap_or(line))
                    })
                    .flat_map(|code| code.split(['{', ';', '}']))
                    .filter_map(|field| field.split_once(':'))
                    .map(|(name, _)| name.trim().trim_end_matches('?'))
                    .filter(|name| !name.is_empty() && name.chars().all(char::is_alphanumeric))
                    .collect();
                let state = variant.split("state: \"").nth(1)?.split('"').next()?;
                Some((state, fields))
            })
            .collect();
        let mut sent = std::collections::BTreeMap::new();
        for (status, expected) in &cases {
            // Naming every variant makes a new one fail to compile here, where it needs a row.
            match status {
                Status::Paused
                | Status::Listening
                | Status::KeyboardOnly
                | Status::Starting { .. }
                | Status::Capturing { .. }
                | Status::RecordingAudio { .. }
                | Status::Picking { .. }
                | Status::Pending { .. }
                | Status::Writing { .. }
                | Status::Thinking { .. }
                | Status::StartingChat { .. }
                | Status::Working { .. }
                | Status::Transcribing { .. }
                | Status::Finishing { .. }
                | Status::CleaningUp { .. }
                | Status::Done { .. }
                | Status::Failed { .. }
                | Status::Loading { .. } => {}
            }
            assert_eq!(&serde_json::to_value(status).unwrap(), expected);
            sent.insert(
                expected["state"].as_str().unwrap(),
                expected
                    .as_object()
                    .unwrap()
                    .keys()
                    .map(String::as_str)
                    .collect(),
            );
        }
        assert_eq!(
            sent, declared,
            "every status the app sends is a state of contract.ts's Status with the same fields, and only those"
        );
    }

    #[test]
    fn a_line_of_the_list_is_the_start_of_the_text_and_its_age() {
        for (text, minutes, line, age) in [
            ("two\n\n lines\there ", 0, "two lines here", "now"),
            ("a", 1, "a", "1m"),
            ("a", 59, "a", "59m"),
            ("a", 60, "a", "1h"),
            ("a", 1_439, "a", "23h"),
            ("a", 1_440, "a", "1d"),
        ] {
            let dictated = Recent {
                text: text.to_owned(),
                timestamp_ms: 5_000,
            };
            let row = PickRow::new(&dictated, 5_000 + minutes * 60_000 + 59_999);
            assert_eq!((row.text.as_str(), row.age.as_str()), (line, age));
        }
        let long = Recent {
            text: "ä".repeat(500),
            timestamp_ms: 5_000,
        };
        assert_eq!(PickRow::new(&long, 0).text, "ä".repeat(PICK_CHARS));
    }

    #[test]
    fn the_last_error_outlives_the_failure_until_a_newer_one_replaces_it() {
        let failed = |notice: &str| Status::Failed {
            kind: FailureKind::Other,
            offer: None,
            notice: notice.to_owned(),
            headline: "Failed".to_owned(),
            causes: vec![format!("cause of {notice}")],
        };
        let last = LastError::default();
        assert_eq!(last.get(), None);
        for (status, expected) in [
            (Status::Listening, None),
            (failed("First."), Some("First.")),
            (Status::Listening, Some("First.")),
            (Status::Paused, Some("First.")),
            (failed("Second."), Some("Second.")),
        ] {
            last.record(&status);
            assert_eq!(
                last.get().map(|failure| failure.notice),
                expected.map(str::to_owned),
                "{status:?}"
            );
        }
        assert_eq!(
            last.get().map(|failure| failure.causes),
            Some(vec!["cause of Second.".to_owned()])
        );
    }

    #[test]
    fn a_failure_carries_the_errors_text_headline_and_causes() {
        let error = RecognizerError::Unreachable {
            speech: SpeechSource::direct("Realtime", "ws://127.0.0.1:9".to_owned()),
            reason: ConnectFailure::Refused,
            detail: Detail("connection refused (os error 111)".to_owned()),
        };
        assert_eq!(
            Failure::of(&error),
            Failure {
                kind: FailureKind::Other,
                notice: error.to_string(),
                headline: "Can't reach speech server — Settings".to_owned(),
                causes: vec!["connection refused (os error 111)".to_owned()],
            }
        );
    }

    #[test]
    fn live_pending_submit_with_preview_requires_final_preview() {
        let preview = SubmitPreview::default();
        let status = view(
            Mode::Idle,
            EngineState::PendingEnding {
                route: CaptureRoute::Submit,
                text: "Run tests".to_owned(),
                waiting_for_quiet: false,
                preview: Some(preview.clone()),
            },
        )
        .status();
        assert!(status.requires_final_preview());
        assert_eq!(status.final_preview(), Some(&preview));

        let paste = view(Mode::Idle, pending(CaptureRoute::Paste, false)).status();
        assert!(!paste.requires_final_preview());
        assert_eq!(paste.final_preview(), None);
    }
}
