//! Desktop configuration, validated once at load.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::value::RawValue;

use crate::capture::{CaptureLimits, EndingPauses, Endings};
use crate::cues::Cues;
use crate::delivery::AudioConfig;
use crate::entries::{Entries, EntryError, RawStt};
use crate::history::HistoryConfig;
use crate::hold::{Action, KeyBind, KeyMode, KeyName, validate_keys};
use crate::host::{App, Desktop, HostError, Modifier, References, Shortcut, WebUrl};
use crate::metrics::RecordKinds;
use crate::phrases::WordList;
use crate::recognizer::SpeechSource;
use crate::replacements::Replacements;
use crate::style::Style;
use crate::wake::WakeConfig;
use crate::writing::Writing;

/// Why the desktop config could not be used. Messages are shown to the user as written.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("The desktop config {path} could not be read: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("The desktop config is not valid: {0}")]
    Invalid(#[from] serde_json::Error),
    #[error(
        "The desktop config at {path} is not valid: {source}. Fix or remove the file, then start Thalvi again."
    )]
    InvalidFile {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("The desktop config at {path} cannot use these keys: {source}")]
    UnbindableKeys {
        path: PathBuf,
        #[source]
        source: HostError,
    },
}

/// A top-level setting the file could not use, with the reason shown to the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IgnoredSetting {
    pub key: String,
    pub reason: String,
}

impl fmt::Display for IgnoredSetting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.key, self.reason)
    }
}

/// What the desktop app is configured to do. Every setting is optional in the file and has
/// the default shown in `Default` of its type; unknown top-level keys are dropped quietly at
/// start and left out by the next save.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(try_from = "RawDesktopConfig")]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent desktop preferences stored as top-level boolean settings"
)]
pub struct DesktopConfig {
    pub wake: WakeConfig,
    pub cues: Cues,
    pub ending_pause: EndingPauses,
    pub capture_limits: CaptureLimits,
    pub endings: Endings,
    pub stt: SttConfig,
    pub apps: BTreeMap<String, App>,
    /// Phrases the task ending runs, in file order.
    pub scripts: Vec<Script>,
    pub overlay: OverlayConfig,
    /// The input device to open; `None` is the system default.
    pub microphone: Option<String>,
    pub look: Look,
    pub color_scheme: ColorScheme,
    /// Which builds the app updates itself to.
    pub update_channel: UpdateChannel,
    /// What is recorded on this computer; nothing unless the user turns it on.
    pub recordings: RecordKinds,
    /// The dictation history kept on this computer; on unless the user turns it off.
    pub history: HistoryConfig,
    /// Whether the user wants Thalvi to start at login. The app restores the OS entry from this
    /// on start, because a Windows upgrade removes it.
    pub start_at_login: bool,
    /// Whether the user wants Thalvi in the app menu. The app rewrites the `AppImage`'s menu
    /// entry from this on start, because the `AppImage` may have moved.
    pub show_in_menu: bool,
    /// The keys Settings → Listening & keys → Keys lists, in order: each an action, how its key works, and the key.
    /// The desktop's default rows unless the config names others.
    pub keys: Vec<KeyBind>,
    /// Whether spoken play requests run through the Control route. Off by default, so the file
    /// keeps the switch only when it is on.
    pub desktop_control: bool,
    /// The key a Control request starts and ends with; the desktop's default unless the config
    /// names another, which the file keeps only when it differs.
    pub control_key: KeyName,
    /// Where the audio key's recording is pasted.
    pub audio: AudioConfig,
    /// The chat endpoint that writes dictation out; without one, asking for it says where to set it up.
    pub writing: Option<Writing>,
    /// Whether a GNOME user lets Thalvi press the paste keys itself through the `RemoteDesktop`
    /// portal. Off by default, so the file keeps the switch only when it is on.
    pub gnome_paste: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent desktop preferences stored as top-level boolean settings"
)]
struct RawDesktopConfig {
    #[serde(default)]
    wake: WakeConfig,
    #[serde(default, deserialize_with = "cues")]
    cues: Cues,
    #[serde(default)]
    ending_pause: EndingPauses,
    #[serde(default)]
    capture_limits: CaptureLimits,
    #[serde(default)]
    endings: Endings,
    /// Read as JSON so the learning switch can be added without changing the speech entries'
    /// reader; the entries and their strictness are validated in `build`.
    #[serde(default)]
    stt: serde_json::Value,
    #[serde(default)]
    apps: BTreeMap<String, RawApp>,
    #[serde(default)]
    scripts: Vec<RawScript>,
    #[serde(default)]
    overlay: OverlayConfig,
    #[serde(default)]
    microphone: Option<String>,
    #[serde(default)]
    look: Look,
    #[serde(default)]
    color_scheme: ColorScheme,
    #[serde(default)]
    update_channel: UpdateChannel,
    #[serde(default)]
    recordings: RecordKinds,
    #[serde(default)]
    history: HistoryConfig,
    #[serde(default)]
    start_at_login: bool,
    #[serde(default)]
    show_in_menu: bool,
    /// Read as written, validated in `build`.
    #[serde(default)]
    keys: Option<Vec<KeyBind>>,
    #[serde(default)]
    desktop_control: bool,
    #[serde(default)]
    control_key: Option<KeyName>,
    #[serde(default)]
    audio: AudioConfig,
    #[serde(default)]
    writing: Option<Writing>,
    #[serde(default)]
    gnome_paste: bool,
}

impl DesktopConfig {
    /// The active live entry, as errors and notices name it.
    #[must_use]
    pub fn speech_source(&self) -> SpeechSource {
        self.stt.entries.active_live().source()
    }
}

/// How the overlay and the settings window look; `Plain` unless the user picks another.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(try_from = "String", rename_all = "lowercase")]
pub enum Look {
    #[default]
    Plain,
    Neon,
    Holo,
    Gunmetal,
}

impl TryFrom<String> for Look {
    type Error = String;

    fn try_from(name: String) -> Result<Self, String> {
        match name.as_str() {
            "plain" => Ok(Self::Plain),
            "neon" => Ok(Self::Neon),
            "holo" => Ok(Self::Holo),
            "gunmetal" => Ok(Self::Gunmetal),
            _ => Err("look must be plain, gunmetal, holo or neon.".to_owned()),
        }
    }
}

/// The colour scheme for the desktop looks that offer both schemes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorScheme {
    #[default]
    System,
    Light,
    Dark,
}

/// Which builds the app keeps itself on: `Stable` unless the user picks the development builds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "String", rename_all = "lowercase")]
pub enum UpdateChannel {
    #[default]
    Stable,
    Development,
}

impl UpdateChannel {
    /// The name the config file and the metrics use.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Development => "development",
        }
    }
}

impl TryFrom<String> for UpdateChannel {
    type Error = String;

    fn try_from(name: String) -> Result<Self, String> {
        match name.as_str() {
            "stable" => Ok(Self::Stable),
            "development" => Ok(Self::Development),
            _ => Err("update_channel must be stable or development.".to_owned()),
        }
    }
}

/// What the status overlay shows; both are on by default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayConfig {
    /// Show the overlay while a capture is under way.
    #[serde(default = "on")]
    pub show: bool,
    /// Show the dictated text in the overlay.
    #[serde(default = "on")]
    pub draft: bool,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            show: true,
            draft: true,
        }
    }
}

/// The dictate key, audio key and Control key the running desktop starts with.
type KeyDefaults = (KeyName, KeyName, KeyName);

/// The key rows a desktop starts with: its dictate key and audio key, both in Hold mode.
fn default_keys((dictate, audio, _): &KeyDefaults) -> Vec<KeyBind> {
    vec![
        KeyBind::new(Action::Dictate, KeyMode::Hold, dictate.clone()),
        KeyBind::new(Action::Audio, KeyMode::Hold, audio.clone()),
    ]
}

/// The rows to store: none when they are the desktop's default, which a config then follows if it
/// changes.
fn stored_keys<'a>(keys: &'a [KeyBind], defaults: &KeyDefaults) -> Option<&'a [KeyBind]> {
    (keys != default_keys(defaults)).then_some(keys)
}

/// The Control key to store: none when it is the desktop's default, which a config then follows
/// if it changes.
fn stored_control_key<'a>(key: &'a KeyName, defaults: &KeyDefaults) -> Option<&'a KeyName> {
    (key != &defaults.2).then_some(key)
}

/// The keys the running desktop starts with: its hold keys and its Control key.
fn desktop_defaults() -> KeyDefaults {
    let (dictate, audio) = Desktop::default_hold_keys();
    (dictate, audio, Desktop::default_control_key())
}

impl TryFrom<RawDesktopConfig> for DesktopConfig {
    type Error = String;

    fn try_from(raw: RawDesktopConfig) -> Result<Self, String> {
        build(raw, &desktop_defaults())
    }
}

fn build(raw: RawDesktopConfig, defaults: &KeyDefaults) -> Result<DesktopConfig, String> {
    let keys = raw.keys.unwrap_or_else(|| default_keys(defaults));
    validate_keys(&keys)?;
    let control_key = raw.control_key.unwrap_or_else(|| defaults.2.clone());
    if raw.desktop_control && keys.iter().any(|bind| bind.key == control_key) {
        return Err(format!(
            "{control_key} is already assigned to another shortcut. Choose another Control key."
        ));
    }
    let apps = raw
        .apps
        .into_iter()
        .map(|(name, app)| app.validate(&name).map(|app| (name, app)))
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let mut scripts: Vec<Script> = Vec::new();
    let mut remaining = raw.scripts.into_iter();
    while let Some(script) = remaining.next() {
        let script = match script.validate(&apps) {
            Ok(script) => script,
            Err(ScriptProblem::Invalid(reason)) => return Err(reason),
            Err(ScriptProblem::UnboundApp { destination, label }) => {
                let other_labels = remaining.filter_map(|script| match script.validate(&apps) {
                    Err(ScriptProblem::UnboundApp {
                        destination: other,
                        label,
                    }) if other == destination => Some(label),
                    _ => None,
                });
                return Err(unbound_app(&destination, &label, other_labels));
            }
        };
        if scripts.iter().any(|known| known.phrase == script.phrase) {
            return Err("Script phrases must be distinct.".to_owned());
        }
        scripts.push(script);
    }
    let microphone = raw
        .microphone
        .map(|name| nonempty(&name, "microphone"))
        .transpose()?;
    let mut stt = match raw.stt {
        serde_json::Value::Null => serde_json::Map::new(),
        serde_json::Value::Object(map) => map,
        other => return Err(format!("stt must be an object, not {other}.")),
    };
    let learn_from_corrections = match stt.remove("learn_from_corrections") {
        None | Some(serde_json::Value::Null) => false,
        Some(serde_json::Value::Bool(on)) => on,
        Some(_) => return Err("stt.learn_from_corrections must be true or false.".to_owned()),
    };
    let raw_stt: RawStt = serde_json::from_value(serde_json::Value::Object(stt))
        .map_err(|error: serde_json::Error| error.to_string())?;
    let stt = raw_stt
        .build(learn_from_corrections)
        .map_err(|error: EntryError| error.to_string())?;
    Ok(DesktopConfig {
        wake: raw.wake,
        cues: raw.cues,
        ending_pause: raw.ending_pause,
        capture_limits: raw.capture_limits,
        endings: raw.endings,
        stt,
        apps,
        scripts,
        overlay: raw.overlay,
        microphone,
        look: raw.look,
        color_scheme: raw.color_scheme,
        update_channel: raw.update_channel,
        recordings: raw.recordings,
        history: raw.history,
        start_at_login: raw.start_at_login,
        show_in_menu: raw.show_in_menu,
        keys,
        desktop_control: raw.desktop_control,
        control_key,
        audio: raw.audio,
        writing: raw.writing.filter(|writing| {
            writing.has_endpoint()
                || writing.style() != Style::AsSaid
                || !writing.numbers_as_digits()
                || writing.spoken_commands().enabled()
        }),
        gnome_paste: raw.gnome_paste,
    })
}

/// A spoken phrase and the action it runs, as configured under `scripts`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Script {
    /// Lowercase with single spaces; a spoken task matches it after the same normalizing.
    pub phrase: String,
    pub action: ScriptAction,
    /// What notices call the action.
    pub label: String,
}

/// What a script does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptAction {
    OpenUrl(WebUrl),
    FocusApp { name: String, app: App },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawApp {
    #[serde(default)]
    classes: Vec<String>,
    #[serde(default)]
    executables: Vec<String>,
    #[serde(default)]
    input_keys: Vec<String>,
    #[serde(default)]
    references: Option<References>,
}

impl RawApp {
    fn validate(self, name: &str) -> Result<App, String> {
        if self.classes.is_empty() && self.executables.is_empty() {
            return Err(format!("apps.{name} needs window classes or executables."));
        }
        let names = |values: Vec<String>, what: &str| {
            values
                .iter()
                .map(|value| nonempty(value, &format!("apps.{name} {what}")))
                .collect::<Result<Vec<_>, _>>()
        };
        Ok(App {
            classes: names(self.classes, "window class")?,
            executables: names(self.executables, "executable")?,
            shortcut: shortcut(&self.input_keys, name)?,
            references: self.references,
        })
    }
}

fn shortcut(keys: &[String], app: &str) -> Result<Option<Shortcut>, String> {
    let keys = keys
        .iter()
        .map(|key| nonempty(key, &format!("apps.{app} key")))
        .collect::<Result<Vec<_>, _>>()?;
    let Some((key, modifiers)) = keys.split_last() else {
        return Ok(None);
    };
    let modifiers = modifiers
        .iter()
        .map(|modifier| match modifier.to_lowercase().as_str() {
            "ctrl" => Some(Modifier::Ctrl),
            "shift" => Some(Modifier::Shift),
            "alt" => Some(Modifier::Alt),
            "logo" => Some(Modifier::Logo),
            _ => None,
        })
        .collect::<Option<Vec<_>>>();
    match modifiers {
        Some(modifiers) if key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') => {
            Ok(Some(Shortcut {
                modifiers,
                key: key.clone(),
            }))
        }
        _ => Err("Input keys must be modifiers followed by one named key.".to_owned()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScript {
    phrase: String,
    action: RawAction,
    destination: String,
    label: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum RawAction {
    OpenUrl,
    FocusApp,
}

enum ScriptProblem {
    Invalid(String),
    UnboundApp { destination: String, label: String },
}

impl RawScript {
    fn validate(self, apps: &BTreeMap<String, App>) -> Result<Script, ScriptProblem> {
        let phrase = nonempty(&self.phrase, "script phrase")
            .map_err(ScriptProblem::Invalid)?
            .to_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let destination =
            nonempty(&self.destination, "script destination").map_err(ScriptProblem::Invalid)?;
        let label = self
            .label
            .as_deref()
            .map(|label| nonempty(label, "script label"))
            .transpose();
        let action = match self.action {
            RawAction::OpenUrl => {
                let invalid_url = || {
                    ScriptProblem::Invalid(
                        "A script URL must be an http or https address with a host and no credentials."
                            .to_owned(),
                    )
                };
                let parsed = reqwest::Url::parse(&destination).map_err(|_| invalid_url())?;
                if !parsed.username().is_empty() || parsed.password().is_some() {
                    return Err(invalid_url());
                }
                ScriptAction::OpenUrl(WebUrl::parse(&destination).map_err(|_| invalid_url())?)
            }
            RawAction::FocusApp => {
                let Some(app) = apps.get(&destination) else {
                    let label = label.ok().flatten().unwrap_or(phrase);
                    return Err(ScriptProblem::UnboundApp { destination, label });
                };
                ScriptAction::FocusApp {
                    name: destination,
                    app: app.clone(),
                }
            }
        };
        let label = label
            .map_err(ScriptProblem::Invalid)?
            .unwrap_or_else(|| phrase.clone());
        Ok(Script {
            phrase,
            action,
            label,
        })
    }
}

fn unbound_app(
    destination: &str,
    label: &str,
    other_labels: impl Iterator<Item = String>,
) -> String {
    let destination = destination.escape_debug();
    let mut other_names = other_labels
        .map(|label| format!("{label:?}"))
        .collect::<Vec<_>>();
    let Some(last) = other_names.pop() else {
        return format!(
            "The script {label:?} still uses {destination}. Remove that script or point it at another app first."
        );
    };
    other_names.insert(0, format!("{label:?}"));
    let names = other_names.join(", ");
    format!(
        "The scripts {names} and {last} still use {destination}. Remove those scripts or point them at another app first."
    )
}

fn nonempty(value: &str, label: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err(format!("{label} must be nonempty text."));
    }
    Ok(value.to_owned())
}

/// Speech-to-text settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SttConfig {
    /// The speech servers: the live one dictation uses.
    pub entries: Entries,
    /// Spellings recognition favours, on this computer and on a recognizer that boosts phrases.
    pub phrases: WordList,
    /// Corrections to the final dictation text.
    pub replacements: Replacements,
    /// Whether Thalvi learns from a cleanup of the text it pasted. Off by default, so the file
    /// keeps the switch only when it is on.
    pub learn_from_corrections: bool,
}

impl Serialize for SttConfig {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct FileStt<'a> {
            entries: &'a Entries,
            #[serde(skip_serializing_if = "WordList::is_empty")]
            phrases: &'a WordList,
            #[serde(skip_serializing_if = "Replacements::is_empty")]
            replacements: &'a Replacements,
            #[serde(skip_serializing_if = "Option::is_none")]
            learn_from_corrections: Option<bool>,
        }
        FileStt {
            entries: &self.entries,
            phrases: &self.phrases,
            replacements: &self.replacements,
            learn_from_corrections: self.learn_from_corrections.then_some(true),
        }
        .serialize(serializer)
    }
}

/// A config in the form of its file; `record` is never part of it.
#[derive(Serialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent desktop preferences stored as top-level boolean settings"
)]
struct FileForm<'a> {
    wake: &'a WakeConfig,
    cues: &'a Cues,
    ending_pause: &'a EndingPauses,
    capture_limits: &'a CaptureLimits,
    endings: &'a Endings,
    stt: &'a SttConfig,
    apps: BTreeMap<&'a str, FileApp<'a>>,
    scripts: Vec<FileScript<'a>>,
    overlay: &'a OverlayConfig,
    microphone: Option<&'a str>,
    look: Look,
    color_scheme: ColorScheme,
    update_channel: UpdateChannel,
    recordings: RecordKinds,
    history: HistoryConfig,
    start_at_login: bool,
    show_in_menu: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    keys: Option<&'a [KeyBind]>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    desktop_control: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    control_key: Option<&'a KeyName>,
    audio: &'a AudioConfig,
    writing: &'a Option<Writing>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    gnome_paste: bool,
}

#[derive(Serialize)]
struct FileApp<'a> {
    classes: &'a [String],
    executables: &'a [String],
    input_keys: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    references: Option<References>,
}

impl<'a> From<&'a App> for FileApp<'a> {
    fn from(app: &'a App) -> Self {
        let keys = app.shortcut.iter().flat_map(|shortcut| {
            shortcut
                .modifiers
                .iter()
                .map(|modifier| {
                    match modifier {
                        Modifier::Ctrl => "ctrl",
                        Modifier::Shift => "shift",
                        Modifier::Alt => "alt",
                        Modifier::Logo => "logo",
                    }
                    .to_owned()
                })
                .chain(std::iter::once(shortcut.key.clone()))
        });
        Self {
            classes: &app.classes,
            executables: &app.executables,
            input_keys: keys.collect(),
            references: app.references,
        }
    }
}

#[derive(Serialize)]
struct FileScript<'a> {
    phrase: &'a str,
    action: &'static str,
    destination: &'a str,
    label: &'a str,
}

impl Serialize for DesktopConfig {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.serialize_for(serializer, &desktop_defaults())
    }
}

impl DesktopConfig {
    /// The file form for a desktop whose default keys are `defaults`: the key rows are in it only
    /// when they differ.
    fn serialize_for<S: Serializer>(
        &self,
        serializer: S,
        defaults: &KeyDefaults,
    ) -> Result<S::Ok, S::Error> {
        let scripts = self
            .scripts
            .iter()
            .map(|script| {
                let (action, destination) = match &script.action {
                    ScriptAction::OpenUrl(url) => ("open_url", url.as_str()),
                    ScriptAction::FocusApp { name, app } => {
                        if self.apps.get(name) != Some(app) {
                            return Err(serde::ser::Error::custom("script app is not configured"));
                        }
                        ("focus_app", name.as_str())
                    }
                };
                Ok(FileScript {
                    phrase: &script.phrase,
                    action,
                    destination,
                    label: &script.label,
                })
            })
            .collect::<Result<Vec<_>, S::Error>>()?;
        FileForm {
            wake: &self.wake,
            cues: &self.cues,
            ending_pause: &self.ending_pause,
            capture_limits: &self.capture_limits,
            endings: &self.endings,
            stt: &self.stt,
            apps: self
                .apps
                .iter()
                .map(|(name, app)| (name.as_str(), FileApp::from(app)))
                .collect(),
            scripts,
            overlay: &self.overlay,
            microphone: self.microphone.as_deref(),
            look: self.look,
            color_scheme: self.color_scheme,
            update_channel: self.update_channel,
            recordings: self.recordings,
            history: self.history,
            start_at_login: self.start_at_login,
            show_in_menu: self.show_in_menu,
            keys: stored_keys(&self.keys, defaults),
            desktop_control: self.desktop_control,
            control_key: stored_control_key(&self.control_key, defaults),
            audio: &self.audio,
            writing: &self.writing,
            gnome_paste: self.gnome_paste,
        }
        .serialize(serializer)
    }
}

/// The settings in effect and the top-level keys skipped at startup.
#[derive(Debug)]
pub struct LoadedConfig {
    pub config: DesktopConfig,
    pub unreadable: Vec<IgnoredSetting>,
    pub unknown: Vec<String>,
}

impl DesktopConfig {
    /// Reads the config at `path`, reporting unreadable settings and unknown top-level keys.
    ///
    /// # Errors
    /// Fails when the file cannot be read, is not a JSON object, or the desktop's default keys
    /// cannot be bound.
    pub fn load(path: &Path) -> Result<LoadedConfig, ConfigError> {
        let json = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_owned(),
            source,
        })?;
        load_with(path, &json, &desktop_defaults(), Desktop::check_hold_keys)
    }

    /// Validates config `json`.
    ///
    /// # Errors
    /// Fails when a setting is unknown or out of range.
    pub fn from_json_str(json: &str) -> Result<Self, ConfigError> {
        Ok(serde_json::from_str(json)?)
    }
}

/// The top-level keys in dependency order: a later key is checked with the earlier ones in force.
const TOP_LEVEL_KEYS: &[&str] = &[
    "wake",
    "cues",
    "ending_pause",
    "capture_limits",
    "endings",
    "stt",
    "apps",
    "scripts",
    "overlay",
    "microphone",
    "look",
    "color_scheme",
    "update_channel",
    "recordings",
    "history",
    "start_at_login",
    "show_in_menu",
    "keys",
    "control_key",
    "desktop_control",
    "audio",
    "writing",
    "gnome_paste",
];

/// The top level as written, so a repeated key can be named instead of taking its last value.
struct TopEntries {
    entries: Vec<(String, Box<RawValue>)>,
    repeated: Vec<String>,
}

impl<'de> Deserialize<'de> for TopEntries {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Entries;
        impl<'de> Visitor<'de> for Entries {
            type Value = TopEntries;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut entries: Vec<(String, Box<RawValue>)> = Vec::new();
                let mut repeated = Vec::new();
                while let Some((key, value)) = map.next_entry()? {
                    if entries.iter().any(|(name, _)| name == &key) {
                        if !repeated.contains(&key) {
                            repeated.push(key);
                        }
                    } else {
                        entries.push((key, value));
                    }
                }
                Ok(TopEntries { entries, repeated })
            }
        }
        deserializer.deserialize_map(Entries)
    }
}

/// The known top-level settings whose value repeats a key, with the reason to show. A key the
/// config does not define is dropped quietly instead, even when repeated.
fn repeated_settings(raw: &TopEntries) -> Vec<(String, String)> {
    let mut tainted: Vec<(String, String)> = raw
        .repeated
        .iter()
        .filter(|key| TOP_LEVEL_KEYS.contains(&key.as_str()))
        .map(|key| (key.clone(), format!("duplicate field `{key}`")))
        .collect();
    for (key, value) in &raw.entries {
        if !TOP_LEVEL_KEYS.contains(&key.as_str()) {
            continue;
        }
        if let Some(field) = duplicate_field(value.get())
            && !tainted.iter().any(|(name, _)| name == key)
        {
            tainted.push((key.clone(), format!("duplicate field `{field}`")));
        }
    }
    tainted
}

/// Where and why a repeated top-level setting was ignored.
fn repeated_ignored(
    raw: &TopEntries,
    tainted: &[(String, String)],
) -> Vec<(usize, IgnoredSetting)> {
    tainted
        .iter()
        .map(|(key, reason)| {
            (
                raw.entries
                    .iter()
                    .position(|(name, _)| name == key)
                    .unwrap_or_default(),
                IgnoredSetting {
                    key: key.clone(),
                    reason: reason.clone(),
                },
            )
        })
        .collect()
}

/// The first repeated field found in a value, at any depth.
fn duplicate_field(raw: &str) -> Option<String> {
    let trimmed = raw.trim_start();
    if !trimmed.starts_with('{') && !trimmed.starts_with('[') {
        return None;
    }
    serde_json::from_str::<Duplicates>(trimmed)
        .ok()
        .and_then(|found| found.0)
}

struct Duplicates(Option<String>);

impl<'de> Deserialize<'de> for Duplicates {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Nested;

        impl<'de> Visitor<'de> for Nested {
            type Value = Duplicates;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON value")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut found = None;
                let mut seen: Vec<String> = Vec::new();
                while let Some((key, value)) = map.next_entry::<String, Box<RawValue>>()? {
                    if seen.contains(&key) {
                        found = found.or_else(|| Some(key.clone()));
                    } else {
                        seen.push(key);
                    }
                    found = found.or_else(|| duplicate_field(value.get()));
                }
                Ok(Duplicates(found))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut found = None;
                while let Some(value) = seq.next_element::<Box<RawValue>>()? {
                    found = found.or_else(|| duplicate_field(value.get()));
                }
                Ok(Duplicates(found))
            }

            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(Duplicates(None))
            }

            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(Duplicates(None))
            }

            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(Duplicates(None))
            }

            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(Duplicates(None))
            }

            fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(Duplicates(None))
            }

            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(Duplicates(None))
            }
        }
        deserializer.deserialize_any(Nested)
    }
}

/// Reads `json` as the config at `path`, with the desktop's `defaults` and key `check`.
fn load_with(
    path: &Path,
    json: &str,
    defaults: &KeyDefaults,
    check: impl Fn(&[KeyBind]) -> Result<(), HostError>,
) -> Result<LoadedConfig, ConfigError> {
    let invalid = |source| ConfigError::InvalidFile {
        path: path.to_owned(),
        source,
    };
    let value: serde_json::Value = serde_json::from_str(json).map_err(invalid)?;
    let Some(top) = value.as_object() else {
        return Err(invalid(serde::de::Error::custom(
            "The desktop config must be a JSON object.",
        )));
    };
    let raw = serde_json::from_str::<TopEntries>(json).map_err(invalid)?;
    let tainted = repeated_settings(&raw);
    let mut kept = serde_json::Map::new();
    let mut ignored = repeated_ignored(&raw, &tainted);
    for key in TOP_LEVEL_KEYS {
        if tainted.iter().any(|(name, _)| name == key) {
            continue;
        }
        let Some(position) = top.keys().position(|name| name == key) else {
            continue;
        };
        let mut candidate = kept.clone();
        candidate.insert((*key).to_owned(), top[*key].clone());
        let validated = serde_json::from_value::<RawDesktopConfig>(serde_json::Value::Object(
            candidate.clone(),
        ))
        .map_err(|error| error.to_string())
        .and_then(|raw| build(raw, defaults).map(drop));
        match validated {
            Ok(()) => kept = candidate,
            Err(reason) => ignored.push((
                position,
                IgnoredSetting {
                    key: (*key).to_owned(),
                    reason,
                },
            )),
        }
    }
    ignored.sort_by_key(|(position, _)| *position);

    let built = |kept: &serde_json::Map<String, serde_json::Value>| {
        serde_json::from_value::<RawDesktopConfig>(serde_json::Value::Object(kept.clone()))
            .map_err(invalid)
            .and_then(|raw| {
                build(raw, defaults).map_err(|message| invalid(serde::de::Error::custom(message)))
            })
    };
    let mut config = built(&kept)?;
    if let Err(source) = check(&config.keys) {
        if kept.contains_key("keys") && config.keys != default_keys(defaults) {
            let position = top
                .keys()
                .position(|name| name == "keys")
                .unwrap_or_default();
            ignored.push((
                position,
                IgnoredSetting {
                    key: "keys".to_owned(),
                    reason: source.to_string(),
                },
            ));
            ignored.sort_by_key(|(position, _)| *position);
            kept.remove("keys");
            // The default rows can conflict with the Control key; the dictation keys win, so
            // the Control key setting is set aside with the usual notice.
            loop {
                match built(&kept) {
                    Ok(built_config) => {
                        config = built_config;
                        break;
                    }
                    Err(error) => {
                        let key = ["control_key", "desktop_control"]
                            .into_iter()
                            .find(|key| kept.contains_key(*key));
                        let Some(key) = key else {
                            return Err(error);
                        };
                        let reason = match &error {
                            ConfigError::InvalidFile { source, .. } => source.to_string(),
                            _ => error.to_string(),
                        };
                        let position = top.keys().position(|name| name == key).unwrap_or_default();
                        ignored.push((
                            position,
                            IgnoredSetting {
                                key: key.to_owned(),
                                reason,
                            },
                        ));
                        ignored.sort_by_key(|(position, _)| *position);
                        kept.remove(key);
                    }
                }
            }
            check(&config.keys).map_err(|source| ConfigError::UnbindableKeys {
                path: path.to_owned(),
                source,
            })?;
        } else {
            return Err(ConfigError::UnbindableKeys {
                path: path.to_owned(),
                source,
            });
        }
    }
    let unknown = raw
        .entries
        .into_iter()
        .filter_map(|(key, _)| (!TOP_LEVEL_KEYS.contains(&key.as_str())).then_some(key))
        .collect();
    Ok(LoadedConfig {
        config,
        unreadable: ignored.into_iter().map(|(_, setting)| setting).collect(),
        unknown,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one switch per cue, named as in the config"
)]
struct RawCues {
    #[serde(default = "on")]
    wake: bool,
    #[serde(default = "on")]
    provisional: bool,
    #[serde(default = "on")]
    cancelled: bool,
    #[serde(default = "on")]
    accepted: bool,
    #[serde(default = "on")]
    error: bool,
}

fn on() -> bool {
    true
}

fn cues<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Cues, D::Error> {
    let raw = RawCues::deserialize(deserializer)?;
    Ok(Cues {
        wake: raw.wake,
        provisional: raw.provisional,
        cancelled: raw.cancelled,
        accepted: raw.accepted,
        error: raw.error,
    })
}

#[cfg(test)]
mod tests;
