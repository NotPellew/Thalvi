//! Writes samples of every message Settings receives to `ui/src/contract.samples.ts`, where
//! `npm run typecheck` compares them with the handwritten `contract.ts`.

mod optional;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use thalvi_desktop::capture::{CaptureLimits, CaptureRoute, Ending, EndingPauses, Endings};
use thalvi_desktop::config::{
    ColorScheme, DesktopConfig, Look, OverlayConfig, Script, ScriptAction, SttConfig, UpdateChannel,
};
use thalvi_desktop::cues::Cues;
use thalvi_desktop::delivery::AudioConfig;
use thalvi_desktop::device::Fit;
use thalvi_desktop::draft::{DraftOutcome, DraftView};
use thalvi_desktop::entries::LiveKind;
use thalvi_desktop::history::{Entry, HistoryConfig, Outcome};
use thalvi_desktop::hold::{Action, KeyBind, KeyMode, KeyName};
use thalvi_desktop::host::{App, PasteKeys, References, Shortcut, WebUrl};
use thalvi_desktop::learn::{LearningView, Suggestion};
use thalvi_desktop::metrics::RecordKinds;
use thalvi_desktop::models::{SpeechModelInfo, SpeechProgress, WakeModelInfo};
use thalvi_desktop::secondary::LiveRequest;
use thalvi_desktop::style::Style;
use thalvi_desktop::wake::WakeConfig;
use thalvi_desktop::writing::Writing;
use thalvi_desktop::{chat, engine};

use crate::app::Level;
use crate::build::{BuildKind, TestBuild};
use crate::commands::{BuildInfo, CurrentApp, DownloadFailed, KeyDefaults, SpeechModelProgress};
use crate::model_switch::PendingModel;
use crate::runner::AudioStatus;
use crate::settings::settings_json;
use crate::status::{FailureKind, LighterModel, Status};
use crate::switch::{SwitchState, Unavailable};
use crate::update::{Phase, Snapshot};

/// Values that show every form a type can take in a message.
trait Sample: Sized {
    fn samples() -> Vec<Self>;
}

/// One round of [`rows`]: hands each field its next sample.
struct Row {
    at: usize,
    rows: usize,
}

impl Row {
    fn pick<T: Sample>(&mut self) -> T {
        let mut samples = T::samples();
        self.rows = self.rows.max(samples.len());
        samples.swap_remove(self.at % samples.len())
    }
}

/// Builds as many values as it takes to show every sample of every field.
fn rows<T>(build: impl Fn(&mut Row) -> T) -> Vec<T> {
    let mut row = Row { at: 0, rows: 1 };
    let mut values = Vec::new();
    while row.at < row.rows {
        values.push(build(&mut row));
        row.at += 1;
    }
    values
}

/// The sample given for each pattern. The patterns are an exhaustive match, so a new variant does
/// not compile until it has one.
macro_rules! every {
    ($type:ty { $($pattern:pat => $sample:expr),+ $(,)? }) => {{
        let _: fn(&$type) = |value| match value { $($pattern => ()),+ };
        [$($sample),+]
    }};
}

/// Samples a struct or enum from the samples of its fields.
macro_rules! sample {
    ($type:ty { $($($form:ident)::+ $({ $($field:tt),+ })?),+ $(,)? }) => {
        impl Sample for $type {
            fn samples() -> Vec<Self> {
                every!($type {
                    $($($form)::+ { $($($field: _),+)? } => rows(|_row| $($form)::+ { $($($field: _row.pick()),+)? })),+
                })
                .into_iter()
                .flatten()
                .collect()
            }
        }
    };
}

/// Samples a type from fixed values.
macro_rules! values {
    ($($type:ty: [$($value:expr),+]),+ $(,)?) => {
        $(impl Sample for $type {
            fn samples() -> Vec<Self> {
                vec![$($value),+]
            }
        })+
    };
}

// Each starts with its empty value, which a field's `skip_serializing_if` may leave out.
values! {
    bool: [false, true],
    u8: [0, 1],
    u32: [0, 1],
    u64: [0, 1],
    f32: [0.0, 0.5],
    String: [String::new(), "text".to_owned()],
    &'static str: ["", "text"],
    &'static [&'static str]: [&["en"]],
    KeyName: [KeyName::f11()],
    Shortcut: [Shortcut { modifiers: Vec::new(), key: "k".to_owned() }],
    engine::SubmitPreview: [engine::SubmitPreview::default()],
}

impl<T: Sample> Sample for Option<T> {
    fn samples() -> Vec<Self> {
        std::iter::once(None)
            .chain(T::samples().into_iter().map(Some))
            .collect()
    }
}

impl<T: Sample> Sample for Vec<T> {
    fn samples() -> Vec<Self> {
        vec![Vec::new(), T::samples()]
    }
}

sample!(CaptureRoute { Self::Paste, Self::Write, Self::Submit, Self::Task, Self::Control });
sample!(FailureKind { Self::Delivery, Self::Recognizer, Self::Other });
sample!(LighterModel { Self { name, title } });
sample!(Status {
    Self::Paused,
    Self::Listening,
    Self::KeyboardOnly,
    Self::Starting { target, loading },
    Self::RecordingAudio { pastes, preview },
    Self::Capturing { target, committed, partial, notice },
    Self::Pending { target, route, text, waiting_for_quiet, pause_ms, copies, final_confirmation },
    Self::Writing { target, text },
    Self::Thinking { target },
    Self::StartingChat { target, again },
    Self::Working { target, route },
    Self::Transcribing { target, route },
    Self::Finishing { target, route },
    Self::CleaningUp { target },
    Self::Done { target, route, notice, wake_words },
    Self::Failed { notice, headline, causes, kind, offer },
    Self::Loading { notice, downloading },
});
sample!(Level { Self { level } });
sample!(AudioStatus { Self { selected, active, paused, problem } });
sample!(Outcome { Self::Accepted, Self::Cancelled, Self::Failed });
sample!(Entry { Self { id, timestamp_ms, text, target, route, outcome, cleanup, corrected } });
sample!(DraftOutcome { Self::Delivered, Self::Cancelled, Self::Failed, Self::MaybePartial });
sample!(DraftView { Self { id, original, text, target, outcome, newer_waiting, raw, corrected } });
sample!(Suggestion { Self { word, heard } });
sample!(LearningView { Self { suggestions, limit } });
sample!(CurrentApp { Self { app, title } });
sample!(KeyDefaults { Self { keys } });
sample!(Unavailable { Self { reason, line } });
sample!(SwitchState { Self::Available { on, problem }, Self::Unavailable { 0 } });
sample!(PasteKeys { Self::NotOffered, Self::Offered { problem } });
sample!(WakeModelInfo { Self { name, title, size, cached, threshold } });
sample!(chat::Build { Self::Vulkan, Self::Cpu });
sample!(chat::Info {
    Self { title, size, license, languages, build, build_label, model_installed, runtime_installed },
});
sample!(Fit { Self::KeepsUp, Self::LikelyTooSlow });
sample!(SpeechModelInfo {
    Self { name, title, description, size, source, license, languages, cached, fit, on_gpu },
});
sample!(PendingModel { Self { id, name } });
sample!(DownloadFailed { Self { message, causes } });
sample!(SpeechProgress { Self::Verifying, Self::Downloading { percent }, Self::Done });
sample!(TestBuild { Self { pr, commit } });
sample!(BuildKind { Self::Release, Self::Development, Self::Test { 0 } });
sample!(Phase {
    Self::Idle,
    Self::Checking,
    Self::UpToDate,
    Self::Downloading { version, percent },
    Self::Ready { version },
    Self::Installing { version },
    Self::Failed { message },
    Self::Unsupported { message },
});
sample!(Look { Self::Plain, Self::Neon, Self::Holo, Self::Gunmetal });
sample!(ColorScheme { Self::System, Self::Light, Self::Dark });
sample!(UpdateChannel { Self::Stable, Self::Development });
sample!(OverlayConfig { Self { show, draft } });
sample!(Cues { Self { wake, provisional, cancelled, accepted, error } });
sample!(RecordKinds { Self { metrics, text, audio } });
sample!(Ending { Self::Paste, Self::Write, Self::Submit, Self::Task, Self::Scratch, Self::Cancel });
sample!(References { Self::T3PullRequest });
sample!(App { Self { classes, executables, shortcut, references } });
sample!(Action { Self::Dictate, Self::Write, Self::Audio, Self::PasteLast });
sample!(KeyMode { Self::Hold, Self::Toggle, Self::Start, Self::Stop });
sample!(LiveRequest { Self::Transcriptions, Self::Chat });
sample!(Style { Self::AsSaid, Self::Polished, Self::Casual, Self::Notes });

impl Sample for BuildInfo {
    fn samples() -> Vec<Self> {
        BuildKind::samples().into_iter().map(Self::from).collect()
    }
}

impl Sample for SpeechModelProgress<'_> {
    fn samples() -> Vec<Self> {
        let running = SpeechProgress::samples().into_iter();
        let failed = DownloadFailed::samples().into_iter();
        running
            .map(|progress| Self::of("text", progress))
            .chain(failed.map(|failure| Self::failed("text", failure)))
            .collect()
    }
}

impl Sample for Snapshot {
    fn samples() -> Vec<Self> {
        rows(|row| {
            let mut snapshot = Self::start(None);
            snapshot.phase = row.pick();
            snapshot.notes = row.pick();
            snapshot.notice = row.pick();
            snapshot
        })
    }
}

impl Sample for KeyBind {
    fn samples() -> Vec<Self> {
        let modes = |action| match action {
            Action::Dictate | Action::Write => KeyMode::samples(),
            Action::Audio => vec![KeyMode::Hold],
            Action::PasteLast => vec![KeyMode::Start],
        };
        Action::samples()
            .into_iter()
            .flat_map(|action| modes(action).into_iter().map(move |mode| (action, mode)))
            .map(|(action, mode)| Self::new(action, mode, KeyName::f11()))
            .collect()
    }
}

/// A setting that only its file form can build.
fn read<T: DeserializeOwned>(file: Value) -> T {
    serde_json::from_value(file).unwrap()
}

values! {
    WakeConfig: [read(json!({})), read(json!({"enabled": false}))],
    EndingPauses: [read(json!({})), read(json!({"paste": 0, "submit": 0, "task": 0}))],
    CaptureLimits: [read(json!({}))],
    Endings: [read(Ending::samples().into_iter().map(|ending| (format!("{ending:?}"), json!(ending))).collect())],
    HistoryConfig: [read(json!({})), read(json!({"enabled": false, "limit": 1}))],
    AudioConfig: [read(json!({})), read(json!({"paste": false, "skip": ["text"]}))],
}

impl Sample for SttConfig {
    fn samples() -> Vec<Self> {
        let open_ai = LiveRequest::samples().into_iter().map(|request| {
            json!({"kind": "open_ai", "address": "http://localhost", "model": "text", "request": request})
        });
        let mut entries = every!(LiveKind {
            LiveKind::OnDevice(_) => vec![json!({"kind": "on_device"})],
            LiveKind::Realtime(_) => vec![json!({"kind": "realtime", "address": "ws://localhost", "model": "text"})],
            LiveKind::OpenAi(_) => open_ai.collect(),
        })
        .concat();
        for (at, entry) in entries.iter_mut().enumerate() {
            entry["id"] = json!(at.to_string());
            entry["name"] = json!(at.to_string());
            entry["active"] = json!(at == 0);
        }
        let full = json!({
            "entries": entries,
            "phrases": ["text"],
            "replacements": [{"heard": "text", "written": "text"}],
            "learn_from_corrections": true,
        });
        [json!({}), full]
            .map(|stt| read::<DesktopConfig>(json!({"stt": stt})).stt)
            .into()
    }
}

impl Sample for Writing {
    fn samples() -> Vec<Self> {
        let builds = chat::Build::samples().into_iter().cycle();
        let full = Style::samples()
            .into_iter()
            .zip(builds)
            .map(|(style, build)| {
                json!({
                    "url": "http://localhost",
                    "model": "text",
                    "api_key": "text",
                    "local": true,
                    "chat_build": build,
                    "prompt": "text",
                    "openings": [{"phrase": "text", "prompt": "text"}],
                    "apps": [
                        {"app": "text", "prompt": "text"},
                        {"app": "text", "title": "text", "prompt": "text"},
                    ],
                    "clean_dictation": true,
                    "style": style,
                    "numbers_as_digits": false,
                    "spoken_formatting": true,
                    "spoken_symbols": true,
                })
            });
        std::iter::once(json!({"local": true}))
            .chain(full)
            .map(read)
            .collect()
    }
}

fn scripts(app: &App) -> Vec<Script> {
    every!(ScriptAction {
        ScriptAction::OpenUrl(_) => ScriptAction::OpenUrl(WebUrl::parse("https://example.com/").unwrap()),
        ScriptAction::FocusApp { .. } => ScriptAction::FocusApp { name: "app".to_owned(), app: app.clone() },
    })
    .map(|action| Script {
        phrase: "text".to_owned(),
        action,
        label: "text".to_owned(),
    })
    .into()
}

impl Sample for DesktopConfig {
    fn samples() -> Vec<Self> {
        rows(|row| {
            let app: App = row.pick();
            Self {
                wake: row.pick(),
                cues: row.pick(),
                ending_pause: row.pick(),
                capture_limits: row.pick(),
                endings: row.pick(),
                stt: row.pick(),
                scripts: scripts(&app),
                apps: BTreeMap::from([("app".to_owned(), app)]),
                overlay: row.pick(),
                microphone: row.pick(),
                look: row.pick(),
                color_scheme: row.pick(),
                update_channel: row.pick(),
                recordings: row.pick(),
                history: row.pick(),
                start_at_login: row.pick(),
                show_in_menu: row.pick(),
                keys: row.pick(),
                desktop_control: row.pick(),
                control_key: row.pick(),
                audio: row.pick(),
                writing: row.pick(),
                gnome_paste: row.pick(),
            }
        })
    }
}

/// The samples of one message as it is sent, and its optional fields they do not show both ways.
struct Message {
    samples: Vec<Value>,
    one_sided: Vec<String>,
}

impl Message {
    fn new<T: Sample + Serialize>(sent: impl Fn(&T) -> Value) -> Self {
        let samples = T::samples();
        Self {
            one_sided: optional::one_sided(&samples),
            samples: samples.iter().map(sent).collect(),
        }
    }

    fn of<T: Sample + Serialize>() -> Self {
        Self::new(|sample: &T| json!(sample))
    }
}

/// The samples of each message, under its name in `contract.ts`.
fn messages() -> BTreeMap<&'static str, Message> {
    BTreeMap::from([
        ("AudioStatus", Message::of::<AudioStatus>()),
        ("BuildInfo", Message::of::<BuildInfo>()),
        ("ChatModelInfo", Message::of::<chat::Info>()),
        ("CurrentApp", Message::of::<CurrentApp>()),
        ("DownloadRejection", Message::of::<DownloadFailed>()),
        ("Draft", Message::of::<DraftView>()),
        ("HistoryEntry", Message::of::<Entry>()),
        ("KeyDefaults", Message::of::<KeyDefaults>()),
        ("Learning", Message::of::<LearningView>()),
        ("Level", Message::of::<Level>()),
        ("PasteKeysState", Message::of::<PasteKeys>()),
        ("PendingModel", Message::of::<PendingModel>()),
        (
            "Settings",
            Message::new(|config| settings_json(config).unwrap()),
        ),
        ("SpeechModelInfo", Message::of::<SpeechModelInfo>()),
        (
            "SpeechModelProgress",
            Message::of::<SpeechModelProgress<'_>>(),
        ),
        ("Status", Message::of::<Status>()),
        ("SwitchState", Message::of::<SwitchState>()),
        ("UpdateState", Message::of::<Snapshot>()),
        ("WakeModelInfo", Message::of::<WakeModelInfo>()),
    ])
}

/// The TypeScript that checks `samples` against `name` in `contract.ts`.
fn typescript(name: &str, mut samples: Vec<Value>) -> String {
    // Samples that differ only in what serde skips look the same.
    let mut seen = Vec::new();
    samples.retain(|sample| {
        let new = !seen.contains(sample);
        seen.push(sample.clone());
        new
    });
    let samples = serde_json::to_string_pretty(&samples).unwrap();
    format!(
        "
export const {name} = {samples} satisfies Contract.{name}[];
export type {name}Matches = Matches<Mismatch<\"{name}\", Contract.{name}, (typeof {name})[number]>>;
"
    )
}

const HEADER: &str = "// Written by crates/thalvi-app/src/samples.rs: UPDATE_SAMPLES=1 cargo test -p thalvi-app samples

import type { Matches, Mismatch } from \"./contract.check.ts\";
import type * as Contract from \"./contract.ts\";
";

fn ui(file: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("ui/src")
        .join(file)
}

#[test]
fn the_samples_settings_is_checked_against_are_what_the_app_sends() {
    let path = ui("contract.samples.ts");
    let sections: Vec<(&str, String)> = messages()
        .into_iter()
        .map(|(name, message)| (name, typescript(name, message.samples)))
        .collect();
    let current = sections
        .iter()
        .fold(HEADER.to_owned(), |file, (_, section)| file + section);
    if std::env::var_os("UPDATE_SAMPLES").is_some() {
        std::fs::write(&path, &current).unwrap();
    }
    let committed = std::fs::read_to_string(&path).unwrap_or_default();
    let changed: Vec<&str> = sections
        .iter()
        .filter(|(_, section)| !committed.contains(section))
        .map(|(name, _)| *name)
        .collect();
    assert!(
        committed == current,
        "the app sends {changed:?} differently than contract.samples.ts shows. Run \
         `UPDATE_SAMPLES=1 cargo test -p thalvi-app samples`, then `npm run typecheck` in \
         crates/thalvi-app/ui, and change contract.ts to match"
    );
}

#[test]
fn every_message_type_the_settings_window_reads_has_samples() {
    let backend = std::fs::read_to_string(ui("tauri.ts")).unwrap();
    let read: BTreeSet<&str> = ["invoke<", "listen<"]
        .iter()
        .flat_map(|call| backend.split(call).skip(1))
        .filter_map(|rest| rest.split_once(">(").map(|(message, _)| message))
        .flat_map(|message| message.split(|c: char| !c.is_alphanumeric()))
        // `ArrayBuffer` is raw bytes; the lowercase names are TypeScript's own types.
        .filter(|name| name.starts_with(char::is_uppercase) && *name != "ArrayBuffer")
        .collect();
    assert!(!read.is_empty());
    let sampled = messages().into_keys().collect();
    let missing: Vec<_> = read.difference(&sampled).collect();
    assert!(missing.is_empty(), "{missing:?} need samples in messages()");
}

#[test]
fn every_optional_field_is_sampled_left_out_and_filled_in() {
    // Settings always shows the keys; only the file leaves out the desktop's defaults.
    let shown = ["FileForm.keys", "FileForm.control_key"];
    let one_sided: Vec<String> = messages()
        .into_iter()
        .flat_map(|(name, message)| {
            message
                .one_sided
                .into_iter()
                .map(move |field| (name, field))
        })
        .filter(|(_, field)| !shown.iter().any(|shown| field.starts_with(shown)))
        .map(|(name, field)| format!("{name}: {field}"))
        .collect();
    assert!(one_sided.is_empty(), "add samples: {one_sided:#?}");
}
