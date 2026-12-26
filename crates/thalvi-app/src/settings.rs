//! Reads, validates and writes the desktop config file for the settings window.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use thalvi_desktop::config::{
    ConfigError, DesktopConfig, IgnoredSetting, LoadedConfig, duplicate_field,
};
use thalvi_desktop::entries::{self, LiveKind};
use thalvi_desktop::hold::KeyBind;
use thalvi_desktop::host::{Desktop, HostError};
use thalvi_desktop::keyring::{ApiKey, Changed, Keyring, KeyringError, WRITING, same_account};
use thalvi_desktop::models::CatalogSpeech;
use thalvi_desktop::transducer::{SpeechChoice, check_folder};
use thalvi_desktop::wake::validate_wake_model;
use thalvi_desktop::writing::{DEFAULT_PROMPT, Writing};

#[cfg(test)]
pub(crate) mod fakes;

/// Where the config lives.
#[derive(Clone, Debug)]
pub struct Store {
    path: PathBuf,
    /// Whether the file must exist: a path given on the command line does.
    required: bool,
    keyring: Keyring,
}

/// The effective configuration and diagnostics from starting with a saved file.
#[derive(Debug)]
pub struct StartedSettings {
    pub config: DesktopConfig,
    pub first_start: bool,
    pub ignored: Option<Ignored>,
    pub unknown: Vec<String>,
    /// What the user is told about their API keys.
    pub keys: Vec<KeyNotice>,
}

/// A dialog about the API keys at start.
#[derive(Debug, PartialEq, Eq)]
pub struct KeyNotice {
    pub title: &'static str,
    pub notice: String,
    /// Whether it tells of a failure, which the tray then offers to copy.
    pub failed: bool,
}

impl KeyNotice {
    fn moved(copies: &[PathBuf]) -> Self {
        let mut notice = format!(
            "Your API keys moved from desktop.json to the {}.",
            Desktop::KEYRING
        );
        if !copies.is_empty() {
            notice.push_str(
                "\nOlder copies of your settings still hold them in plain text. Delete the copies you no longer need:",
            );
            for copy in copies {
                notice.push('\n');
                notice.push_str(&copy.display().to_string());
            }
        }
        Self {
            title: "API keys moved",
            notice,
            failed: false,
        }
    }

    fn refused(reason: &str) -> Self {
        Self {
            title: "API keys not moved",
            notice: format!(
                "Your API keys stay in plain text in desktop.json, because they could not be moved to the {}: {reason}. Thalvi tries again at its next start.",
                Desktop::KEYRING
            ),
            failed: true,
        }
    }

    fn unread(error: &KeyringError) -> Self {
        Self {
            title: "An API key couldn't be read",
            notice: format!(
                "Thalvi could not read an API key from the {}: {error}. Its server may refuse requests until Thalvi is restarted or the key is entered again.",
                Desktop::KEYRING
            ),
            failed: true,
        }
    }
}

impl Store {
    /// The config at `path`, or at the per-user default when `None`, with its API keys in `keyring`.
    ///
    /// # Errors
    /// Fails when the platform has no per-user config directory.
    pub fn new(path: Option<PathBuf>, keyring: Keyring) -> Result<Self, String> {
        let required = path.is_some();
        let path = match path {
            Some(path) => path,
            None => dirs::config_dir()
                .ok_or("This system has no per-user config directory.")?
                .join("thalvi")
                .join("desktop.json"),
        };
        Ok(Self {
            path,
            required,
            keyring,
        })
    }

    /// A file named `name` beside the config.
    #[must_use]
    pub fn sibling(&self, name: &str) -> PathBuf {
        self.path.with_file_name(name)
    }

    /// Keeps `original` under `name` beside the config, or under a name derived from its contents
    /// when that name is taken by another copy. A name that is the config, or whose temporary file
    /// is, is never used, nor is a name already holding different content.
    fn backup(&self, name: &str, original: &str) -> Result<PathBuf, String> {
        let mut contents = DefaultHasher::new();
        original.hash(&mut contents);
        let derived = format!("{name}-{:016x}", contents.finish());
        let candidates = std::iter::once(name.to_owned())
            .chain(std::iter::once(derived.clone()))
            .chain((1..=64).map(|number| format!("{derived}-{number}")));
        for candidate in candidates {
            let backup = self.sibling(&candidate);
            let mut temporary = backup.as_os_str().to_owned();
            temporary.push(".tmp");
            if backup == self.path || temporary.as_os_str() == self.path.as_os_str() {
                continue;
            }
            match std::fs::read(&backup) {
                Ok(bytes) if bytes == original.as_bytes() => return Ok(backup),
                Ok(_) => continue,
                Err(_) => {}
            }
            write_atomically(&backup, original).map_err(|error| {
                format!(
                    "The settings could not be saved to {}: {error}",
                    backup.display()
                )
            })?;
            return Ok(backup);
        }
        Err(format!(
            "No free name to keep the original settings beside {}.",
            self.path.display()
        ))
    }

    /// The config to start with, whether this is the first start, and what the file could not use.
    /// A first start writes the defaults as a save with nothing changed would. A path given on the
    /// command line must exist, so a missing one is an error before it can be a first start.
    ///
    /// # Errors
    /// Why the file cannot be read or is invalid, or why the defaults or a backup cannot be written.
    pub fn start(&self) -> Result<StartedSettings, String> {
        let first_start = !self.path.exists();
        let mut original = if first_start {
            None
        } else {
            std::fs::read_to_string(&self.path).ok()
        };
        // Before the backup below, so that it holds no key that moved.
        let mut keys: Vec<KeyNotice> = original
            .as_mut()
            .and_then(|text| self.move_keys(text))
            .into_iter()
            .collect();
        let (loaded, read) = self.load_lenient()?;
        let LoadedConfig {
            mut config,
            unreadable: reasons,
            unknown,
        } = loaded;
        if keys.iter().any(|notice| notice.failed) {
            for (_, key) in config.api_keys_mut() {
                if let ApiKey::Plain { refused, .. } = key {
                    *refused = true;
                }
            }
        }
        keys.extend(read.err().as_ref().map(KeyNotice::unread));
        let ignored = if reasons.is_empty() {
            None
        } else {
            let original = original.ok_or_else(|| {
                format!("The settings at {} could not be read.", self.path.display())
            })?;
            Some(Ignored {
                backup: self.backup(BACKUP_IGNORED, &original)?,
                reasons,
            })
        };
        if first_start {
            self.write(&config)?;
        }
        Ok(StartedSettings {
            config,
            first_start,
            ignored,
            unknown,
            keys,
        })
    }

    /// Moves every plaintext key in `text`, the file's contents, to the keyring, then replaces the
    /// file and `text` with one that says so; works on the JSON, so a setting that cannot be read
    /// stays as written. Without a keyring nothing changes, and Settings says so beside each key.
    fn move_keys(&self, text: &mut String) -> Option<KeyNotice> {
        // The loader reports a file that is no JSON.
        let mut settings: Value = serde_json::from_str(text).ok()?;
        let mut plain = Vec::new();
        let mut accounts = Vec::new();
        for (account, fields) in key_holders(&mut settings) {
            if let Some(key) = plain_key(fields) {
                plain.push((account.clone(), key.to_owned()));
            } else if !fields.contains_key("key") {
                continue;
            }
            accounts.push(account);
        }
        if plain.is_empty() {
            return None;
        }
        let mut moved = || {
            if let Some(field) = duplicate_field(text) {
                // Writing the JSON back would drop one of the two values, which may be a key.
                return Err(KeyringError::Refused(format!(
                    "desktop.json has the field “{field}” twice"
                )));
            }
            distinct(accounts.iter().map(String::as_str))?;
            let changed = self.keyring.put(&plain)?;
            for (_, fields) in key_holders(&mut settings) {
                if plain_key(fields).is_some() {
                    fields.remove("api_key");
                    fields.insert("key".to_owned(), "keyring".into());
                }
            }
            let json = format!("{settings:#}");
            if let Err(error) = write_atomically(&self.path, &json) {
                changed.undo();
                return Err(KeyringError::Refused(format!(
                    "desktop.json could not be written: {error}"
                )));
            }
            Ok(json)
        };
        match moved() {
            Ok(json) => {
                *text = json;
                Some(KeyNotice::moved(&self.copies_with_keys()))
            }
            Err(KeyringError::Unavailable) => None,
            Err(KeyringError::Refused(reason)) => Some(KeyNotice::refused(&reason)),
        }
    }

    /// The backups beside the config that hold an API key in plain text.
    fn copies_with_keys(&self) -> Vec<PathBuf> {
        let holds_key = |path: &PathBuf| {
            std::fs::read_to_string(path)
                .ok()
                .and_then(|text| serde_json::from_str(&text).ok())
                .is_some_and(|mut copy: Value| {
                    key_holders(&mut copy)
                        .iter()
                        .any(|(_, fields)| plain_key(fields).is_some())
                })
        };
        let folder = self.path.parent().map(std::fs::read_dir);
        let mut copies: Vec<PathBuf> = folder
            .into_iter()
            .flatten()
            .flatten()
            .flatten()
            .filter(|file| {
                file.file_name()
                    .to_string_lossy()
                    .starts_with(BACKUP_IGNORED)
            })
            .map(|file| file.path())
            .filter(holds_key)
            .collect();
        copies.sort();
        copies
    }

    /// The config in effect, as tests read it back from the file.
    ///
    /// # Errors
    /// Fails when the file cannot be read or is not valid.
    #[cfg(test)]
    pub(crate) fn load(&self) -> Result<DesktopConfig, String> {
        self.load_lenient().map(|(loaded, _)| loaded.config)
    }

    /// The file's config with its keys from the keyring, and why one of them could not be read.
    fn load_lenient(&self) -> Result<(LoadedConfig, Result<(), KeyringError>), String> {
        let mut loaded = if self.required || self.path.exists() {
            DesktopConfig::load(&self.path)
        } else {
            DesktopConfig::from_json_str("{}").map(|config| LoadedConfig {
                config,
                unreadable: Vec::new(),
                unknown: Vec::new(),
            })
        }
        .map_err(|error| error.to_string())?;
        let read = self.keyring.fill(&mut loaded.config);
        Ok((loaded, read))
    }

    /// Validates `settings` as the loader does at startup, then replaces the file in one step.
    /// The OS switches' preferences are `current`'s: the form never carries them, because a switch
    /// acts at once and a form opened earlier would otherwise write a stale value back.
    ///
    /// # Errors
    /// The loader's message when the settings are invalid, in which case nothing is written; or
    /// why the file could not be written.
    pub fn save(&self, settings: Value, current: &DesktopConfig) -> Result<DesktopConfig, String> {
        let config = Self::check(settings, current)?;
        self.replace(config, current, |_, write| write())
    }

    /// Replaces the saved `current` with `config`: new API keys go to the keyring first, then
    /// `take_effect` gets the config as saved and `write`, which replaces the file and deletes the
    /// items of keys that are gone. An error leaves the file and the keyring as they were.
    ///
    /// # Errors
    /// Why a key could not be stored or deleted, or the error of `take_effect`.
    pub fn replace(
        &self,
        mut config: DesktopConfig,
        current: &DesktopConfig,
        take_effect: impl FnOnce(&DesktopConfig, &dyn Fn() -> Result<(), String>) -> Result<(), String>,
    ) -> Result<DesktopConfig, String> {
        let stored = self.store_keys(&mut config, current)?;
        let gone: Vec<String> = current
            .api_keys()
            .filter(|(account, key)| {
                key.in_keyring()
                    && !config
                        .api_keys()
                        .any(|(kept, key)| *key != ApiKey::None && same_account(kept, account))
            })
            .map(|(account, _)| account.to_owned())
            .collect();
        let write = || {
            self.write(&config)?;
            if gone.is_empty() {
                return Ok(());
            }
            self.keyring.remove(&gone).map(drop).map_err(|error| {
                let reason = format!(
                    "The API key could not be deleted from the {}: {error}.",
                    Desktop::KEYRING
                );
                match self.write(current) {
                    Ok(()) => reason,
                    Err(restoring) => format!("{reason} {restoring}"),
                }
            })
        };
        if let Err(reason) = take_effect(&config, &write) {
            if let Some(stored) = stored {
                stored.undo();
            }
            return Err(reason);
        }
        Ok(config)
    }

    /// Puts the keys `config` brings into the keyring. A key the file already holds waits for the
    /// next start, and without a keyring a new one goes to the file too.
    fn store_keys(
        &self,
        config: &mut DesktopConfig,
        current: &DesktopConfig,
    ) -> Result<Option<Changed>, String> {
        let new: Vec<(String, String)> = config
            .api_keys()
            .filter(|(account, key)| {
                matches!(key, ApiKey::Plain { .. })
                    && !current.api_keys().any(|saved| saved == (*account, *key))
            })
            .map(|(account, key)| (account.to_owned(), key.value().to_owned()))
            .collect();
        if new.is_empty() {
            return Ok(None);
        }
        let held = config
            .api_keys()
            .filter(|(_, key)| **key != ApiKey::None)
            .map(|(account, _)| account);
        match distinct(held).and_then(|()| self.keyring.put(&new)) {
            Ok(changed) => {
                for (account, key) in config.api_keys_mut() {
                    if new.iter().any(|(stored, _)| stored == account) {
                        *key = ApiKey::Stored(key.value().to_owned());
                    }
                }
                Ok(Some(changed))
            }
            Err(KeyringError::Unavailable) => Ok(None),
            Err(KeyringError::Refused(reason)) => Err(format!(
                "The API key could not be saved to the {}: {reason}.",
                Desktop::KEYRING
            )),
        }
    }

    /// Validates `settings` as [`Store::save`] does, without writing anything.
    ///
    /// # Errors
    /// The loader's message when the settings are invalid.
    pub fn check(mut settings: Value, current: &DesktopConfig) -> Result<DesktopConfig, String> {
        prepare(&mut settings, current);
        check_keys(&settings, current, Desktop::check_hold_keys)?;
        load(&settings, current)
    }

    /// Replaces the file with `config` in one step.
    ///
    /// # Errors
    /// Why the file could not be written.
    pub fn write(&self, config: &DesktopConfig) -> Result<(), String> {
        let json = serde_json::to_string_pretty(config)
            .map_err(|error| format!("The settings could not be written: {error}"))?;
        write_atomically(&self.path, &json).map_err(|error| {
            format!(
                "The settings could not be saved to {}: {error}",
                self.path.display()
            )
        })
    }

    /// Writes `config` again, including its OS switches' preferences.
    ///
    /// # Errors
    /// Why the file could not be written.
    pub fn save_switches(&self, config: &DesktopConfig) -> Result<(), String> {
        let settings = serde_json::to_value(config).map_err(|error| error.to_string())?;
        self.save(settings, config).map(drop)
    }
}

/// The name the original file is kept under when a start ignores one of its settings.
const BACKUP_IGNORED: &str = "desktop.json.ignored";

/// What a start ignored in the file, and where the original is kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ignored {
    pub reasons: Vec<IgnoredSetting>,
    pub backup: PathBuf,
}

impl Ignored {
    /// The dialog's title: one calm line, with no warning glyph.
    #[must_use]
    pub fn title(&self) -> &'static str {
        if self.reasons.len() == 1 {
            "A setting couldn't be read"
        } else {
            "Some settings couldn't be read"
        }
    }

    /// One calm notice naming every ignored setting and the copy of the original.
    #[must_use]
    pub fn notice(&self) -> String {
        let count = self.reasons.len();
        let mut lines = vec![format!(
            "Thalvi couldn't read {} in desktop.json, so it uses {} for now:",
            if count == 1 {
                "this setting"
            } else {
                "these settings"
            },
            if count == 1 {
                "the default"
            } else {
                "their defaults"
            },
        )];
        lines.extend(self.reasons.iter().map(ToString::to_string));
        lines.push(format!(
            "Your original file is kept at {}.",
            self.backup.display()
        ));
        lines.join("\n")
    }
}

/// Fills in what the form never carries: the OS switches' preferences are `current`'s, and each
/// endpoint without an `api_key` keeps the one saved for it. What the form only shows,
/// the default writing prompt, is dropped.
fn prepare(settings: &mut Value, current: &DesktopConfig) {
    if let Some(settings) = settings.as_object_mut() {
        settings.remove("writing_default_prompt");
        settings.insert(
            "start_at_login".to_owned(),
            Value::Bool(current.start_at_login),
        );
        settings.insert("show_in_menu".to_owned(), Value::Bool(current.show_in_menu));
    }
    unmask_keys(settings, current);
}

/// Refuses changed key rows this desktop can never bind, before the loader reads them. A row that
/// is no key or mode is the loader's to refuse, and a row that did not change needs no check.
fn check_keys(
    settings: &Value,
    current: &DesktopConfig,
    check: impl FnOnce(&[KeyBind]) -> Result<(), HostError>,
) -> Result<(), String> {
    let Ok(keys) = serde_json::from_value::<Vec<KeyBind>>(
        settings.get("keys").cloned().unwrap_or(Value::Null),
    ) else {
        return Ok(());
    };
    if keys == current.keys {
        return Ok(());
    }
    check(&keys).map_err(|error| format!("{error} The keys that were set before still work."))
}

/// Whether the form's writing settings name an endpoint. Local formatting can be kept without one.
fn writing_has_endpoint(writing: &serde_json::Map<String, Value>) -> bool {
    if writing.get("local") == Some(&Value::Bool(true)) {
        return true;
    }
    let filled = |key: &str| {
        writing
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty())
    };
    filled("url") && filled("model")
}

/// Validates `settings` as the loader does at startup, with the unchanged keys of `current`.
fn load(settings: &Value, current: &DesktopConfig) -> Result<DesktopConfig, String> {
    let mut config =
        DesktopConfig::from_json_str(&settings.to_string()).map_err(|error| match error {
            // The window writes this JSON itself, so a line and column would mean nothing.
            ConfigError::Invalid(error) => {
                let text = error.to_string();
                let position = format!(" at line {} column {}", error.line(), error.column());
                text.strip_suffix(&position).unwrap_or(&text).to_owned()
            }
            error => error.to_string(),
        })?;
    for (account, key) in config.api_keys_mut() {
        let saved = current
            .api_keys()
            .find(|(known, saved)| *known == account && **saved != ApiKey::None);
        if let Some((_, saved)) = saved
            && (*key == ApiKey::Unread || (*key != ApiKey::None && key.value() == saved.value()))
        {
            *key = saved.clone();
        }
    }
    Ok(config)
}

/// Every place in `settings` that can hold an API key, with its account.
fn key_holders(settings: &mut Value) -> Vec<(String, &mut Map<String, Value>)> {
    let mut holders = Vec::new();
    for (name, value) in settings.as_object_mut().into_iter().flatten() {
        if name == "stt" {
            let entries = value.get_mut("entries").and_then(Value::as_array_mut);
            for entry in entries
                .into_iter()
                .flatten()
                .filter_map(Value::as_object_mut)
            {
                let id = entry.get("id").and_then(Value::as_str).unwrap_or_default();
                let id = id.trim().to_owned();
                if !id.is_empty() {
                    holders.push((id, entry));
                }
            }
        } else if name == WRITING
            && let Some(writing) = value.as_object_mut()
        {
            holders.push((WRITING.to_owned(), writing));
        }
    }
    holders
}

fn plain_key(fields: &Map<String, Value>) -> Option<&str> {
    fields
        .get("api_key")
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
}

/// Refuses two endpoints whose keys would share one item, where one would replace the other.
fn distinct<'a>(accounts: impl Iterator<Item = &'a str>) -> Result<(), KeyringError> {
    let mut seen: Vec<&str> = Vec::new();
    for account in accounts {
        if seen.iter().any(|known| same_account(known, account)) {
            return Err(KeyringError::Refused(format!(
                "two endpoints have the id “{account}”, so one key would replace the other"
            )));
        }
        seen.push(account);
    }
    Ok(())
}

/// `patch` merged over the form of `current`: how every change to the settings is built, so that
/// a change sends only what it changes and cannot undo one saved since its sender last looked.
/// Called under the save lock, on the config in use.
///
/// # Errors
/// That `patch` is not a JSON object, or why `current` has no form.
pub fn merged(current: &DesktopConfig, patch: &Value) -> Result<Value, String> {
    if !patch.is_object() {
        return Err("The settings change must be a JSON object.".to_owned());
    }
    let mut form = settings_json(current)?;
    merge_patch(&mut form, patch);
    Ok(form)
}

/// Applies a JSON merge patch (RFC 7386) to `target`: objects merge, `null` removes a key, and
/// anything else, an array included, replaces.
pub fn merge_patch(target: &mut Value, patch: &Value) {
    let Value::Object(patch) = patch else {
        *target = patch.clone();
        return;
    };
    if !target.is_object() {
        *target = Value::Object(serde_json::Map::new());
    }
    if let Some(target) = target.as_object_mut() {
        for (key, value) in patch {
            if value.is_null() {
                target.remove(key);
            } else {
                merge_patch(target.entry(key.clone()).or_insert(Value::Null), value);
            }
        }
    }
}

/// Everything Settings checks before a save, without writing: the loader's
/// validation, and for what differs from `current` the checks Settings runs as an entry, a model
/// folder or a wake model is chosen.
///
/// # Errors
/// The plain message Settings would show.
pub fn judge(mut settings: Value, current: &DesktopConfig) -> Result<DesktopConfig, String> {
    prepare(&mut settings, current);
    check_keys(&settings, current, Desktop::check_hold_keys)?;
    let config = load(&settings, current)?;
    let mut before = serde_json::to_value(current).map_err(|error| error.to_string())?;
    let known: Vec<Value> = entries_of(&mut before)
        .map(|entry| Value::Object(entry.clone()))
        .collect();
    for entry in entries_of(&mut settings) {
        let entry = Value::Object(entry.clone());
        if !known.contains(&entry) {
            entries::check(&entry)?;
        }
    }
    for entry in config.stt.entries.live() {
        if let LiveKind::OnDevice(SpeechChoice::Folder(folder)) = &entry.kind
            && !current
                .stt
                .entries
                .live()
                .iter()
                .any(|known| known.kind == entry.kind)
        {
            check_folder(folder).map_err(|error| error.to_string())?;
        }
    }
    if settings.pointer("/wake/capture") != before.pointer("/wake/capture") {
        let model = settings
            .pointer("/wake/capture/model")
            .and_then(Value::as_str)
            .unwrap_or_default();
        validate_wake_model(model).map_err(|error| error.to_string())?;
    }
    Ok(config)
}

/// The settings window's form of `config`: the file form, without the OS switches, with API keys
/// replaced by whether the entry has one and what to warn about, the writing prompt in effect, and the default prompt
/// the window offers to restore.
///
/// # Errors
/// Fails when the config cannot be written as JSON.
pub fn settings_json(config: &DesktopConfig) -> Result<Value, String> {
    let mut settings = serde_json::to_value(config).map_err(|error| error.to_string())?;
    if let Some(settings) = settings.as_object_mut() {
        settings.remove("start_at_login");
        settings.remove("show_in_menu");
        // The file keeps the rows only when they are not the desktop's default; the form shows the rows in effect.
        settings.insert(
            "keys".to_owned(),
            serde_json::to_value(&config.keys).unwrap_or(Value::Null),
        );
        // The file keeps the Control switch only when it is on and the key only when it differs
        // from the desktop's default; the form shows both.
        settings.insert("desktop_control".to_owned(), config.desktop_control.into());
        settings.insert(
            "control_key".to_owned(),
            Value::String(config.control_key.to_string()),
        );
    }
    // The file keeps the switch only when it is off; the form always shows it.
    if let Some(wake) = settings.get_mut("wake").and_then(Value::as_object_mut) {
        wake.insert("enabled".to_owned(), config.wake.enabled().into());
    }
    // The file keeps this switch only when it is on; the form always shows it.
    if let Some(stt) = settings.get_mut("stt").and_then(Value::as_object_mut) {
        stt.insert(
            "learn_from_corrections".to_owned(),
            config.stt.learn_from_corrections.into(),
        );
    }
    for entry in entries_of(&mut settings) {
        let saved = entry
            .get("id")
            .and_then(Value::as_str)
            .and_then(|id| config.stt.entries.key_of(id));
        if let Some(key) = saved {
            show_key(entry, key);
        }
    }
    if let Some(writing) = settings.get_mut("writing").and_then(Value::as_object_mut) {
        let saved = config.writing.as_ref().and_then(Writing::api_key);
        show_key(writing, saved.unwrap_or(&ApiKey::None));
        writing.insert(
            "prompt".to_owned(),
            Value::String(
                config
                    .writing
                    .as_ref()
                    .map_or(DEFAULT_PROMPT, Writing::prompt)
                    .to_owned(),
            ),
        );
        writing.insert(
            "numbers_as_digits".to_owned(),
            Value::Bool(
                config
                    .writing
                    .as_ref()
                    .is_none_or(Writing::numbers_as_digits),
            ),
        );
    }
    if let Some(settings) = settings.as_object_mut() {
        settings.insert(
            "writing_default_prompt".to_owned(),
            Value::String(DEFAULT_PROMPT.to_owned()),
        );
        // The file keeps this switch only when it is on; the form always shows it.
        settings.insert("gnome_paste".to_owned(), config.gnome_paste.into());
    }
    Ok(settings)
}

/// The settings form that makes `name` the model of the active on-device entry, as a pick of the
/// Model drop-down is saved.
///
/// # Errors
/// When the live recognizer is not on this computer, `name` is not a catalog model, or it is not
/// lighter than the model in use.
pub fn switched_to_lighter_model(current: &DesktopConfig, name: &str) -> Result<Value, String> {
    let LiveKind::OnDevice(choice) = &current.stt.entries.active_live().kind else {
        return Err(
            "The live recognizer is not on this computer, so there is no model to switch."
                .to_owned(),
        );
    };
    let Some(lighter) = CatalogSpeech::named(name) else {
        return Err(format!("{name} is not a speech model Thalvi can download."));
    };
    if choice.lighter() != Some(lighter) {
        return Err(format!(
            "{} is not a lighter model for {}.",
            lighter.title(),
            choice.title()
        ));
    }
    with_speech_model(
        current,
        &current.stt.entries.active_live().id,
        lighter.name(),
    )
}

/// The settings form of `current` with `model`, a catalog name or a model folder, as the model of
/// the on-device entry `id`; saving it checks the model.
///
/// # Errors
/// When no on-device entry has that id.
pub fn with_speech_model(current: &DesktopConfig, id: &str, model: &str) -> Result<Value, String> {
    let on_device = current
        .stt
        .entries
        .live()
        .iter()
        .any(|entry| entry.id == id && matches!(entry.kind, LiveKind::OnDevice(_)));
    if !on_device {
        return Err("That recognizer no longer runs on this computer.".to_owned());
    }
    let mut settings = settings_json(current)?;
    for entry in entries_of(&mut settings) {
        if entry.get("id").and_then(Value::as_str) == Some(id) {
            entry.insert("model".to_owned(), Value::String(model.to_owned()));
        }
    }
    Ok(settings)
}

/// The entry objects of the speech server list in `settings`.
fn entries_of(settings: &mut Value) -> impl Iterator<Item = &mut serde_json::Map<String, Value>> {
    settings
        .pointer_mut("/stt/entries")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object_mut)
}

/// Replaces the key in `fields` with what the form shows of it.
fn show_key(fields: &mut Map<String, Value>, key: &ApiKey) {
    fields.remove("api_key");
    fields.remove("key");
    fields.insert("has_key".to_owned(), (*key != ApiKey::None).into());
    if let Some(warning) = key.warning() {
        fields.insert("key_warning".to_owned(), warning.into());
    }
}

/// Drops what the form shows of a key, and gives fields without an `api_key` the `saved` one.
fn unmask_key(fields: &mut Map<String, Value>, keyed: bool, saved: Option<&ApiKey>) {
    for shown in ["has_key", "key_warning", "key"] {
        fields.remove(shown);
    }
    if keyed && !fields.contains_key("api_key") {
        let saved = serde_json::to_value(saved.unwrap_or(&ApiKey::None));
        if let Ok(Value::Object(saved)) = saved {
            fields.extend(saved);
        }
    }
}

/// Gives each endpoint without an `api_key` the one saved for it: the form only carries a key it
/// replaces or clears.
fn unmask_keys(settings: &mut Value, current: &DesktopConfig) {
    for entry in entries_of(settings) {
        let keyed = matches!(
            entry.get("kind").and_then(Value::as_str),
            Some("realtime" | "open_ai")
        );
        let saved = entry
            .get("id")
            .and_then(Value::as_str)
            .and_then(|id| current.stt.entries.key_of(id));
        unmask_key(entry, keyed, saved);
    }
    if let Some(writing) = settings.get_mut("writing").and_then(Value::as_object_mut) {
        // A key belongs to an endpoint, so it goes when only local formatting is left.
        let keyed = writing_has_endpoint(writing);
        let saved = current.writing.as_ref().and_then(Writing::api_key);
        unmask_key(writing, keyed, saved);
    }
}

pub(crate) fn write_atomically(path: &Path, contents: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    thalvi_desktop::private::write_atomically(path, contents.as_bytes())
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use thalvi_desktop::config::Look;
    use thalvi_desktop::entries::LiveKind;
    use thalvi_desktop::hold::{Action, KeyMode, KeyName};
    use thalvi_desktop::keyring::Items;
    use thalvi_desktop::transducer::SpeechChoice;

    use super::fakes::{FakeKeyring, Fault};
    use super::*;

    fn speech_key<'a>(config: &'a DesktopConfig, id: &str) -> &'a str {
        config.stt.entries.key_of(id).map_or("", ApiKey::value)
    }

    fn writing_key(config: &DesktopConfig) -> &str {
        let writing = config.writing.as_ref().unwrap();
        writing.api_key().map_or("", ApiKey::value)
    }

    #[test]
    fn switching_to_the_lighter_model_changes_only_the_active_on_device_entry() {
        let current = DesktopConfig::from_json_str(
            r#"{"stt":{"entries":[{"kind":"on_device","id":"dev","name":"On this computer","active":true,"model":"nemotron_160ms"},{"kind":"open_ai","id":"server","name":"Server","active":false,"address":"http://127.0.0.1:1/v1","model":"m","api_key":"saved"}]}}"#,
        )
        .unwrap();
        let form = switched_to_lighter_model(&current, "parakeet_tdt_v3").unwrap();
        let saved = Store::check(form, &current).unwrap();
        let LiveKind::OnDevice(choice) = &saved.stt.entries.active_live().kind else {
            panic!("the on-device entry is still live");
        };
        assert_eq!(choice, &SpeechChoice::Catalog(CatalogSpeech::ParakeetTdtV3));
        assert_eq!(
            saved.stt.entries.live().len(),
            current.stt.entries.live().len()
        );
        assert_eq!(
            speech_key(&saved, "server"),
            "saved",
            "a server's key survives the switch"
        );
        let refusals = [
            (&saved, "nemotron_160ms", "is not a lighter model"),
            (&current, "no_such_model", "is not a speech model"),
        ];
        for (config, name, reason) in refusals {
            let refused = switched_to_lighter_model(config, name).unwrap_err();
            assert!(refused.contains(reason), "{name}: {refused}");
        }
        let on_server = DesktopConfig::from_json_str(
            r#"{"stt":{"entries":[{"kind":"on_device","id":"dev","name":"On this computer","active":false,"model":"nemotron_160ms"},{"kind":"open_ai","id":"server","name":"Server","active":true,"address":"http://127.0.0.1:1/v1","model":"m"}]}}"#,
        )
        .unwrap();
        let refused = switched_to_lighter_model(&on_server, "parakeet_tdt_v3").unwrap_err();
        assert!(refused.contains("not on this computer"), "{refused}");

        let folder = with_speech_model(&on_server, "dev", "/models/mine").unwrap();
        let saved = Store::check(folder, &on_server).unwrap();
        assert_eq!(
            saved.stt.entries.live()[0].kind,
            LiveKind::OnDevice(SpeechChoice::Folder(PathBuf::from("/models/mine"))),
            "an inactive on-device entry takes a folder too"
        );
        let refused = with_speech_model(&on_server, "server", "parakeet_tdt_v3").unwrap_err();
        assert!(
            refused.contains("no longer runs on this computer"),
            "{refused}"
        );
    }

    fn store(name: &str) -> (Store, PathBuf) {
        store_with(name, &FakeKeyring::default())
    }

    fn store_with(name: &str, keyring: &FakeKeyring) -> (Store, PathBuf) {
        let dir = std::env::temp_dir().join(format!("thalvi-app-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("nested").join("desktop.json");
        (Store::new(Some(path), keyring.keyring()).unwrap(), dir)
    }

    #[test]
    fn local_chat_keeps_the_manual_setup_key_and_prompt_across_saved_source_switches() {
        let config = DesktopConfig::from_json_str(r#"{"writing":{"url":"http://localhost:8080/v1","model":"saved","api_key":"test-secret","prompt":"Keep my wording."}}"#).unwrap();
        let local = merged(
            &config,
            &json!({"writing":{"local":true,"chat_build":"cpu"}}),
        )
        .unwrap();
        let config = judge(local, &config).unwrap();
        let shown = settings_json(&config).unwrap();
        assert_eq!(shown["writing"]["local"], true);
        assert_eq!(shown["writing"]["prompt"], "Keep my wording.");
        assert_eq!(shown["writing"]["has_key"], true);
        assert!(shown["writing"].get("api_key").is_none());
        assert!(!format!("{:?}", config.writing).contains("test-secret"));
        let manual = merged(&config, &json!({"writing":{"local":false}})).unwrap();
        let config = judge(manual, &config).unwrap();
        assert_eq!(writing_key(&config), "test-secret");
        assert_eq!(
            config.writing.as_ref().unwrap().chat_build(),
            Some(thalvi_desktop::chat::Build::Cpu)
        );
        assert_eq!(settings_json(&config).unwrap()["writing"]["model"], "saved");
        let local = DesktopConfig::from_json_str(r#"{"writing":{"local":true}}"#).unwrap();
        assert_eq!(
            settings_json(&local).unwrap()["writing"]["prompt"],
            DEFAULT_PROMPT
        );
    }

    #[test]
    fn the_update_marker_is_kept_beside_the_config() {
        let (store, dir) = store("sibling");
        assert_eq!(
            store.sibling("update.json"),
            dir.join("nested").join("update.json")
        );
    }

    #[test]
    fn the_effective_config_has_every_field_and_says_what_is_recorded() {
        let config =
            DesktopConfig::from_json_str(r#"{"recordings": {"metrics": true, "audio": true}}"#)
                .unwrap();
        let settings = settings_json(&config).unwrap();

        let mut keys: Vec<&str> = settings
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        let contract = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("ui/src/contract.ts"),
        )
        .unwrap();
        let mut declared: Vec<&str> = contract
            .split("export interface Settings {\n")
            .nth(1)
            .and_then(|rest| rest.split("\n}").next())
            .unwrap()
            .lines()
            .filter_map(|line| line.strip_prefix("  "))
            .filter_map(|line| line.split_once(':'))
            .map(|(name, _)| name)
            .filter(|name| name.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
            .collect();
        declared.sort_unstable();
        assert_eq!(keys, declared, "the fields contract.ts's Settings declares");
        assert_eq!(
            settings["recordings"],
            json!({"metrics": true, "text": false, "audio": true})
        );
        assert_eq!(settings["history"], json!({"enabled": true, "limit": 200}));
        assert_eq!(settings["microphone"], Value::Null);
        assert_eq!(settings["look"], json!("plain"));
        assert_eq!(settings["overlay"], json!({"show": true, "draft": true}));
    }

    #[test]
    fn saved_settings_replace_the_file_and_are_what_the_next_start_loads() {
        let (store, dir) = store("save");
        let mut settings = settings_json(&store_defaults()).unwrap();
        settings["overlay"]["draft"] = json!(false);
        settings["microphone"] = json!("USB Mic");
        settings["look"] = json!("holo");
        settings["recordings"] = json!({"metrics": true, "text": false, "audio": true});

        let saved = store.save(settings, &store_defaults()).unwrap();
        let reloaded = store.load().unwrap();
        let leftovers: Vec<_> = std::fs::read_dir(store.path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(!saved.overlay.draft);
        assert_eq!(saved.microphone.as_deref(), Some("USB Mic"));
        assert_eq!(saved.look, Look::Holo);
        assert_eq!(reloaded, saved);
        assert!(
            !serde_json::to_string(&saved).unwrap().contains("themes"),
            "a save never writes themes"
        );
        assert_eq!(
            (
                saved.recordings.metrics,
                saved.recordings.text,
                saved.recordings.audio
            ),
            (true, false, true)
        );
        assert_eq!(leftovers, ["desktop.json"]);
    }

    #[test]
    fn the_form_shows_the_keys_in_effect_and_the_file_keeps_only_changed_rows() {
        let (store, dir) = store("hold-keys");
        let (dictate, audio) = Desktop::default_hold_keys();
        let mut settings = settings_json(&store_defaults()).unwrap();
        assert_eq!(
            settings["keys"],
            json!([
                {"action": "dictate", "mode": "hold", "key": dictate.to_string()},
                {"action": "audio", "mode": "hold", "key": audio.to_string()},
            ])
        );

        let file = || -> Value {
            serde_json::from_str(&std::fs::read_to_string(&store.path).unwrap()).unwrap()
        };
        store.save(settings.clone(), &store_defaults()).unwrap();
        assert_eq!(file().get("keys"), None, "the defaults are not stored");

        settings["keys"] = json!([
            {"action": "dictate", "mode": "toggle", "key": "F8"},
            {"action": "write", "mode": "hold", "key": "F10"},
        ]);
        let saved = store.save(settings, &store_defaults()).unwrap();
        let kept = file()["keys"].clone();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            saved
                .keys
                .iter()
                .map(|bind| bind.key.to_string())
                .collect::<Vec<_>>(),
            ["F8", "F10"]
        );
        assert_eq!(saved.keys[0].action, Action::Dictate);
        assert_eq!(saved.keys[0].mode, KeyMode::Toggle);
        assert_eq!(
            kept,
            json!([
                {"action": "dictate", "mode": "toggle", "key": "F8"},
                {"action": "write", "mode": "hold", "key": "F10"},
            ])
        );
    }

    #[test]
    fn the_form_shows_the_control_switch_and_key_and_the_file_keeps_only_differences() {
        let (store, dir) = store("desktop-control");
        let file = || -> Value {
            serde_json::from_str(&std::fs::read_to_string(&store.path).unwrap()).unwrap()
        };
        let defaults = store_defaults();
        let mut settings = settings_json(&defaults).unwrap();
        assert_eq!(settings["desktop_control"], json!(false));
        assert_eq!(
            settings["control_key"],
            json!(defaults.control_key.to_string())
        );
        store.save(settings.clone(), &defaults).unwrap();
        assert!(file().get("desktop_control").is_none(), "off is not stored");
        assert!(
            file().get("control_key").is_none(),
            "the desktop's default key is not stored"
        );

        settings["desktop_control"] = json!(true);
        settings["control_key"] = json!("F7");
        let saved = store.save(settings, &defaults).unwrap();
        assert!(saved.desktop_control);
        assert_eq!(saved.control_key.to_string(), "F7");
        assert_eq!(file()["desktop_control"], json!(true));
        assert_eq!(file()["control_key"], json!("F7"));
        let _ = std::fs::remove_dir_all(&dir);

        let mut refused = settings_json(&saved).unwrap();
        refused["control_key"] = json!("Nope");
        let reason = Store::check(refused, &saved).unwrap_err();
        assert!(reason.contains("is not a key name"), "{reason}");
    }

    #[test]
    fn a_changed_key_row_the_desktop_can_never_bind_is_refused_even_when_it_was_the_old_default() {
        let refuse_modifiers =
            |keys: &[KeyBind]| match keys.iter().find(|bind| !bind.key.modifiers().is_empty()) {
                Some(bind) => Err(HostError::Unsupported(format!("No {} here.", bind.key))),
                None => Ok(()),
            };
        let mut current = store_defaults();
        let row = |action, key| KeyBind::new(action, KeyMode::Hold, KeyName::parse(key).unwrap());
        current.keys = vec![row(Action::Dictate, "F9"), row(Action::Write, "F10")];
        let asked = |hold: &str, write: &str| {
            let mut settings = settings_json(&current).unwrap();
            settings["keys"] = json!([
                {"action": "dictate", "mode": "hold", "key": hold},
                {"action": "write", "mode": "hold", "key": write},
            ]);
            check_keys(&settings, &current, refuse_modifiers)
        };

        for (hold, write, refused) in [
            ("F9", "F10", None),
            ("F8", "F10", None),
            ("Alt+KeyZ", "F10", Some("No Alt+KeyZ here.")),
            ("F9", "Alt+KeyX", Some("No Alt+KeyX here.")),
            ("Ctrl+F8", "F10", Some("No Ctrl+F8 here.")),
            ("Alt+Hyper", "F10", None),
        ] {
            assert_eq!(
                asked(hold, write),
                refused.map_or(Ok(()), |reason| Err(format!(
                    "{reason} The keys that were set before still work."
                ))),
                "{hold} {write}"
            );
        }
    }

    #[test]
    fn the_form_always_shows_the_wake_switch_and_the_file_keeps_it_only_when_off() {
        let (store, dir) = store("wake-words");
        let file = || -> Value {
            serde_json::from_str(&std::fs::read_to_string(&store.path).unwrap()).unwrap()
        };
        let mut settings = settings_json(&store_defaults()).unwrap();
        assert_eq!(settings["wake"]["enabled"], json!(true));

        settings["wake"]["enabled"] = json!(false);
        let off = store.save(settings.clone(), &store_defaults()).unwrap();
        let kept = file()["wake"]["enabled"].clone();
        let reloaded = store.load().unwrap();
        assert_eq!(
            settings_json(&off).unwrap()["wake"]["enabled"],
            json!(false)
        );

        settings["wake"]["enabled"] = json!(true);
        store.save(settings, &store_defaults()).unwrap();
        let absent = file()["wake"].get("enabled").cloned();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!off.wake.enabled());
        assert_eq!(kept, json!(false));
        assert!(!reloaded.wake.enabled(), "it survives a restart");
        assert_eq!(absent, None);
    }

    #[test]
    fn the_form_always_shows_the_learning_switch_and_the_file_keeps_it_only_when_on() {
        let (store, dir) = store("learning-switch");
        let file = || -> Value {
            serde_json::from_str(&std::fs::read_to_string(&store.path).unwrap()).unwrap()
        };
        let defaults = store_defaults();
        let mut settings = settings_json(&defaults).unwrap();
        assert_eq!(settings["stt"]["learn_from_corrections"], json!(false));

        settings["stt"]["learn_from_corrections"] = json!(true);
        let on = store.save(settings.clone(), &defaults).unwrap();
        assert_eq!(file()["stt"]["learn_from_corrections"], json!(true));
        assert!(on.stt.learn_from_corrections);
        assert!(
            store.load().unwrap().stt.learn_from_corrections,
            "it survives a restart"
        );

        settings["stt"]["learn_from_corrections"] = json!(false);
        store.save(settings, &defaults).unwrap();
        let absent = file()["stt"].get("learn_from_corrections").cloned();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(absent, None);
    }

    #[test]
    fn a_start_writes_the_first_defaults() {
        let dir = std::env::temp_dir().join(format!("thalvi-app-first-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("nested").join("desktop.json");
        let store = Store {
            path: path.clone(),
            required: false,
            keyring: FakeKeyring::default().keyring(),
        };

        let StartedSettings {
            config,
            first_start: first,
            ..
        } = store.start().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let file: Value = serde_json::from_str(&text).unwrap();
        assert!(first, "no file yet");
        assert_eq!(
            file["stt"]["entries"],
            json!([{"kind": "on_device", "id": "on-device", "name": "On this computer", "active": true, "model": "nemotron_160ms"}])
        );
        assert_eq!(
            file["writing"],
            Value::Null,
            "no stored-override field: {text}"
        );
        assert!(!text.contains("\"prompt\""), "{text}");

        let StartedSettings {
            config: again,
            first_start: first,
            ..
        } = store.start().unwrap();
        assert!(!first, "the written file ends the first start");
        assert_eq!(again, config);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);

        let saved = r#"{"keys": [{"action": "dictate", "mode": "hold", "key": "F8"}]}"#;
        std::fs::write(&path, saved).unwrap();
        let StartedSettings {
            config: loaded,
            first_start: first,
            ..
        } = store.start().unwrap();
        assert!(!first);
        assert_eq!(loaded.keys[0].key.to_string(), "F8");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), saved);

        let required = Store {
            path: dir.join("missing.json"),
            required: true,
            keyring: FakeKeyring::default().keyring(),
        };
        assert!(
            required.start().is_err(),
            "a path given on the command line must exist"
        );
        assert!(!dir.join("missing.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn a_start_from_a_named_backup_keeps_the_original_after_a_save(original: &str) {
        let (store, dir) = self::store("lenient-backup-named-source");
        std::fs::create_dir_all(store.path.parent().unwrap()).unwrap();
        std::fs::write(&store.path, original).unwrap();
        let backup = store.sibling("desktop.json.ignored");
        store.start().unwrap();
        std::fs::write(&backup, "someone else's copy").unwrap();
        let StartedSettings { ignored, .. } = store.start().unwrap();
        let named = ignored.expect("a bad key must be reported").backup;
        std::fs::write(&named, original).unwrap();

        let from_backup =
            Store::new(Some(named.clone()), FakeKeyring::default().keyring()).unwrap();
        let StartedSettings {
            config: restored,
            ignored,
            ..
        } = from_backup
            .start()
            .unwrap_or_else(|error| panic!("a content-named backup should start: {error}"));
        let kept = ignored.expect("a bad key must be reported").backup;
        assert_ne!(kept, named, "the backup must not be the config file");
        let mut temporary = kept.as_os_str().to_owned();
        temporary.push(".tmp");
        assert_ne!(
            temporary.as_os_str(),
            named.as_os_str(),
            "the backup's temporary file must not be the config file"
        );
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), original);
        let mut form = settings_json(&restored).unwrap();
        form["microphone"] = json!("Restored Mic");
        from_backup.save(form, &restored).unwrap();
        assert_eq!(
            std::fs::read_to_string(&kept).unwrap(),
            original,
            "a save must leave the original intact"
        );
        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            "someone else's copy"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn a_config_at_a_backup_temp_name_survives_start(original: &str) {
        let (store, dir) = self::store("lenient-backup-temp-source");
        std::fs::create_dir_all(store.path.parent().unwrap()).unwrap();
        let path = store.sibling("desktop.json.ignored.tmp");
        std::fs::write(&path, original).unwrap();
        let from_temporary =
            Store::new(Some(path.clone()), FakeKeyring::default().keyring()).unwrap();
        let StartedSettings { ignored, .. } = from_temporary.start().unwrap_or_else(|error| {
            panic!("a config at a backup's temp name should start: {error}")
        });
        let kept = ignored.expect("a bad key must be reported").backup;
        assert_ne!(kept, path, "the backup must not be the config file");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            original,
            "start must not move a config at a backup's temp name"
        );
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), original);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn an_existing_backup_is_never_overwritten(original: &str) {
        let (occupied, dir) = self::store("lenient-backup-occupied");
        std::fs::create_dir_all(occupied.path.parent().unwrap()).unwrap();
        std::fs::write(&occupied.path, original).unwrap();
        let primary = occupied.sibling("desktop.json.ignored");
        std::fs::write(&primary, "first recovery copy").unwrap();
        let StartedSettings { ignored, .. } =
            occupied.start().unwrap_or_else(|error| panic!("{error}"));
        let derived = ignored.expect("a bad key must be reported").backup;
        assert_eq!(std::fs::read_to_string(&derived).unwrap(), original);
        std::fs::write(&derived, "second recovery copy").unwrap();
        for _ in 0..2 {
            let StartedSettings { ignored, .. } =
                occupied.start().unwrap_or_else(|error| panic!("{error}"));
            let kept = ignored.expect("a bad key must be reported").backup;
            assert_ne!(kept, primary, "an existing backup must survive");
            assert_ne!(kept, derived, "an existing backup must survive");
            assert_eq!(std::fs::read_to_string(&kept).unwrap(), original);
            assert_eq!(
                std::fs::read_to_string(&primary).unwrap(),
                "first recovery copy"
            );
            assert_eq!(
                std::fs::read_to_string(&derived).unwrap(),
                "second recovery copy"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn a_duplicate_key_is_backed_up() {
        let (store, dir) = self::store("lenient-backup-duplicate");
        std::fs::create_dir_all(store.path.parent().unwrap()).unwrap();
        let duplicated = r#"{"ending_pause": {"paste": 9, "paste": 2}, "microphone": "USB Mic"}"#;
        std::fs::write(&store.path, duplicated).unwrap();
        let StartedSettings { ignored, .. } =
            store.start().unwrap_or_else(|error| panic!("{error}"));
        let ignored = ignored.expect("a duplicated key must be reported");
        assert_eq!(ignored.reasons.len(), 1, "{:?}", ignored.reasons);
        assert_eq!(ignored.reasons[0].key, "ending_pause");
        assert!(
            ignored.reasons[0].reason.contains("duplicate"),
            "{ignored:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&ignored.backup).unwrap(),
            duplicated
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_lenient_start_keeps_the_file_and_copies_the_original_before_anything_is_saved() {
        // High risk: #761
        let (store, dir) = store("lenient-backup");
        let path = store.path.clone();
        let backup = store.sibling("desktop.json.ignored");
        let original = r#"{"ending_pause": {"paste": 9}, "microphone": "USB Mic"}"#;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, original).unwrap();

        let StartedSettings {
            config,
            ignored,
            unknown,
            ..
        } = store
            .start()
            .unwrap_or_else(|error| panic!("a bad pause should start: {error}"));
        assert_eq!(unknown, Vec::<String>::new());
        let ignored = ignored.expect("a bad key must be reported");
        assert_eq!(ignored.backup, backup);
        assert_eq!(ignored.reasons.len(), 1, "{:?}", ignored.reasons);
        assert_eq!(ignored.reasons[0].key, "ending_pause");
        assert_eq!(config.microphone.as_deref(), Some("USB Mic"));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            original,
            "a lenient start never rewrites the file"
        );
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);

        // A backup that already holds the original is reused, not copied again under a new name.
        let StartedSettings { ignored, .. } = store.start().unwrap();
        let ignored = ignored.expect("the bad key is still there");
        assert_eq!(
            ignored.backup, backup,
            "an identical backup is reused as it is"
        );
        let mut contents = DefaultHasher::new();
        original.hash(&mut contents);
        let derived = store.sibling(&format!("desktop.json.ignored-{:016x}", contents.finish()));
        assert!(!derived.exists(), "no second copy is written beside it");

        let someone_elses = "someone else's copy";
        std::fs::write(&backup, someone_elses).unwrap();
        let StartedSettings { ignored, .. } = store
            .start()
            .unwrap_or_else(|error| panic!("a bad pause should still start: {error}"));
        let ignored = ignored.expect("the bad key is still there");
        let mut contents = DefaultHasher::new();
        original.hash(&mut contents);
        let named = store.sibling(&format!("desktop.json.ignored-{:016x}", contents.finish()));
        assert_eq!(ignored.backup, named);
        assert_eq!(std::fs::read_to_string(&named).unwrap(), original);
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), someone_elses);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);

        a_start_from_a_named_backup_keeps_the_original_after_a_save(original);
        a_config_at_a_backup_temp_name_survives_start(original);
        an_existing_backup_is_never_overwritten(original);
        a_duplicate_key_is_backed_up();
        let _ = std::fs::remove_dir_all(&dir);

        a_start_with_an_obstructed_backup(original);
    }

    fn a_start_with_an_obstructed_backup(unreadable: &str) {
        // High risk: #988 — unknown-only files can start even when a backup would fail.
        let unknown = r#"{"live_words": "field", "microphone": "USB Mic"}"#;
        for (case, original, needs_backup) in [
            ("lenient-backup-refused", unreadable, true),
            ("lenient-quiet-refused", unknown, false),
        ] {
            let (store, dir) = self::store(case);
            std::fs::create_dir_all(store.path.parent().unwrap()).unwrap();
            std::fs::write(&store.path, original).unwrap();
            std::fs::create_dir_all(store.sibling("desktop.json.ignored")).unwrap();
            let mut contents = DefaultHasher::new();
            original.hash(&mut contents);
            let derived =
                store.sibling(&format!("desktop.json.ignored-{:016x}", contents.finish()));
            std::fs::create_dir_all(derived).unwrap();

            if needs_backup {
                let refused = store.start().unwrap_err();
                assert!(
                    refused.contains("desktop.json.ignored")
                        && refused.contains("could not be saved"),
                    "{refused}"
                );
            } else {
                let started = store
                    .start()
                    .unwrap_or_else(|error| panic!("an unknown-only file must start: {error}"));
                assert!(
                    started.ignored.is_none(),
                    "unknown keys do not trigger a notice"
                );
                assert_eq!(started.unknown, ["live_words"]);
                assert_eq!(started.config.microphone.as_deref(), Some("USB Mic"));
            }
            assert_eq!(std::fs::read_to_string(&store.path).unwrap(), original);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_lenient_start_lets_the_next_save_drop_the_bad_key_from_the_file() {
        // High risk: #986 — lenient startup must preserve the user's other settings.
        // High risk: #988 — a retired key is dropped quietly: no notice, no backup, no ⚠.
        let singular =
            "Thalvi couldn't read this setting in desktop.json, so it uses the default for now:";
        // (case, settings the file holds, name for the test dir, notice expected: key, reason part, first line)
        for (case, ignored_settings, bad_key, expected_notice, saved_microphone) in [
            (
                "a bad pause",
                r#""ending_pause": {"paste": 9}"#,
                "ending_pause",
                Some(("ending_pause", "paste pause", singular)),
                "Another Mic",
            ),
            (
                "a bad pause and retired live words",
                r#""ending_pause": {"paste": 9}, "live_words": "field""#,
                "ending_pause",
                Some(("ending_pause", "paste pause", singular)),
                "Another Mic",
            ),
            (
                "the legacy field choice",
                r#""live_words": "field""#,
                "live_words",
                None,
                "USB Mic",
            ),
            (
                "the legacy overlay choice",
                r#""live_words": "overlay""#,
                "live_words",
                None,
                "USB Mic",
            ),
        ] {
            let original =
                format!(r#"{{"microphone": "USB Mic", "look": "gunmetal", {ignored_settings}}}"#);
            let (store, dir) = store(&format!("lenient-save-{bad_key}"));
            std::fs::create_dir_all(store.path.parent().unwrap()).unwrap();
            std::fs::write(&store.path, &original).unwrap();

            let StartedSettings {
                config,
                ignored,
                unknown,
                ..
            } = store
                .start()
                .unwrap_or_else(|error| panic!("{case} should start: {error}"));
            assert_eq!(config.microphone.as_deref(), Some("USB Mic"), "{case}");
            assert_eq!(config.look, Look::Gunmetal, "{case}");
            assert_eq!(
                std::fs::read(&store.path).unwrap(),
                original.as_bytes(),
                "{case}: start leaves desktop.json byte-for-byte unchanged"
            );
            let expected_unknown = if ignored_settings.contains("live_words") {
                &["live_words"][..]
            } else {
                &[][..]
            };
            assert_eq!(unknown, expected_unknown, "{case}");
            assert_startup_notice(&store, case, &original, expected_notice, ignored);

            let mut settings = settings_json(&config).unwrap();
            settings["microphone"] = json!(saved_microphone);
            store.save(settings, &config).unwrap();
            let saved = std::fs::read_to_string(&store.path).unwrap();
            let saved: Value = serde_json::from_str(&saved).unwrap();
            assert_eq!(saved["ending_pause"]["paste"], json!(0.7), "{case}");
            assert!(saved.get("live_words").is_none(), "{case}");
            assert_eq!(saved["microphone"], saved_microphone, "{case}");
            assert_eq!(saved["look"], "gunmetal", "{case}");

            let StartedSettings {
                config: reloaded,
                ignored: reloaded_ignored,
                unknown: reloaded_unknown,
                ..
            } = store
                .start()
                .unwrap_or_else(|error| panic!("{case} saved file should start: {error}"));
            assert!(reloaded_ignored.is_none(), "{case}");
            assert!(reloaded_unknown.is_empty(), "{case}");
            assert_eq!(
                reloaded.microphone.as_deref(),
                Some(saved_microphone),
                "{case}"
            );
            assert_eq!(reloaded.look, Look::Gunmetal, "{case}");
            if expected_notice.is_some() {
                assert_eq!(
                    std::fs::read_to_string(store.sibling("desktop.json.ignored")).unwrap(),
                    original,
                    "{case}"
                );
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    fn assert_startup_notice(
        store: &Store,
        case: &str,
        original: &str,
        expected_notice: Option<(&str, &str, &str)>,
        ignored: Option<Ignored>,
    ) {
        match (expected_notice, ignored) {
            (Some((key, reason_part, first_line)), Some(ignored)) => {
                let notice = ignored.notice();
                assert!(!notice.contains('⚠'), "{case}: {notice}");
                assert_eq!(notice.lines().next(), Some(first_line), "{case}");
                assert!(notice.contains(key), "{case}: {notice}");
                assert!(notice.contains(reason_part), "{case}: {notice}");
                assert!(notice.contains("desktop.json.ignored"), "{case}: {notice}");
                assert!(
                    !notice.contains("live_words"),
                    "{case}: a retired key is not in the notice: {notice}"
                );
                assert_eq!(
                    std::fs::read_to_string(&ignored.backup).unwrap(),
                    original,
                    "{case}"
                );
            }
            (None, None) => {
                assert!(
                    !store.sibling("desktop.json.ignored").exists(),
                    "{case}: a retired key writes no backup"
                );
            }
            (expected, got) => panic!("{case}: {expected:?} vs {got:?}"),
        }
    }

    #[test]
    fn an_unreadable_settings_notice_is_calm_for_one_and_for_two_settings() {
        // High risk: #988 — the issue's exact title and body, with no warning glyph and the
        // backup path, for one and for two unreadable settings.
        for (case, bad, keys, title, first_line) in [
            (
                "one bad setting",
                r#""ending_pause": {"paste": 9}"#,
                &["ending_pause"][..],
                "A setting couldn't be read",
                "Thalvi couldn't read this setting in desktop.json, so it uses the default for now:",
            ),
            (
                "two bad settings",
                r#""ending_pause": {"paste": 9}, "history": {"limit": 0}"#,
                &["ending_pause", "history"][..],
                "Some settings couldn't be read",
                "Thalvi couldn't read these settings in desktop.json, so it uses their defaults for now:",
            ),
        ] {
            let original = format!(r#"{{"microphone": "USB Mic", {bad}}}"#);
            let (store, dir) = store(&format!("notice-{}", case.replace(' ', "-")));
            std::fs::create_dir_all(store.path.parent().unwrap()).unwrap();
            std::fs::write(&store.path, &original).unwrap();
            let StartedSettings { ignored, .. } = store
                .start()
                .unwrap_or_else(|error| panic!("{case} should start: {error}"));
            let ignored = ignored.expect("{case}: unreadable values are reported");
            assert_eq!(ignored.title(), title, "{case}");
            let notice = ignored.notice();
            assert!(!notice.contains('⚠'), "{case}: {notice}");
            assert_eq!(notice.lines().next(), Some(first_line), "{case}");
            for key in keys {
                assert!(notice.contains(key), "{case}: {notice}");
            }
            assert!(notice.contains("desktop.json.ignored"), "{case}: {notice}");
            assert_eq!(
                std::fs::read_to_string(&ignored.backup).unwrap(),
                original,
                "{case}: the original is backed up"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn the_switch_preferences_are_kept_by_their_switches_and_never_by_the_form() {
        let (store, dir) = store("switches");
        let off = store_defaults();
        let on = DesktopConfig {
            start_at_login: true,
            show_in_menu: true,
            ..off.clone()
        };
        let form = settings_json(&off).unwrap();
        assert!(form.get("start_at_login").is_none() && form.get("show_in_menu").is_none());
        let switches = |config: &DesktopConfig| (config.start_at_login, config.show_in_menu);

        store.save_switches(&on).unwrap();
        let after_switches = switches(&store.load().unwrap());
        // A form opened before the switches were flipped saves them as they were then.
        let mut stale = form;
        stale["start_at_login"] = json!(false);
        stale["show_in_menu"] = json!(false);
        let after_stale_save = switches(&store.save(stale, &on).unwrap());
        store.save_switches(&off).unwrap();
        let after_off = switches(&store.load().unwrap());
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            (after_switches, after_stale_save, after_off),
            ((true, true), (true, true), (false, false))
        );
    }

    #[test]
    fn a_custom_speech_model_folder_survives_save_and_reload() {
        let (store, dir) = store("folder");
        let mut settings = settings_json(&store_defaults()).unwrap();
        settings["stt"] = json!({"entries": [
            {"kind": "on_device", "id": "d", "name": "On this computer", "active": true, "model": "/models/mine"}
        ]});

        let saved = store.save(settings, &store_defaults()).unwrap();
        let reloaded = store.load().unwrap();
        let shown = settings_json(&reloaded).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            saved.stt.entries.active_live().kind,
            LiveKind::OnDevice(SpeechChoice::Folder("/models/mine".into()))
        );
        assert_eq!(reloaded, saved);
        assert_eq!(shown["stt"]["entries"][0]["model"], json!("/models/mine"));
    }

    #[test]
    fn keys_never_reach_the_form_and_stay_unless_replaced_or_cleared() {
        let keyring = FakeKeyring::default();
        let (store, dir) = store_with("keys", &keyring);
        let file = || std::fs::read_to_string(&store.path).unwrap();
        let entry = |id: &str, kind: &str, address: &str, key: Option<&str>| {
            let mut entry = json!({"kind": kind, "id": id, "name": id, "active": id == "live",
                "address": address, "model": "m"});
            if let Some(key) = key {
                entry["api_key"] = json!(key);
            }
            entry
        };
        let mut settings = settings_json(&store_defaults()).unwrap();
        settings["stt"] = json!({"entries": [
            entry("live", "realtime", "ws://127.0.0.1:8012", Some("live-secret")),
            entry("open-ai", "open_ai", "http://127.0.0.1:9/v1", Some("open-ai-secret")),
            entry("second", "realtime", "ws://127.0.0.1:8013", Some("second-secret")),
            entry("blank", "open_ai", "http://127.0.0.1:9/v2", None),
        ]});
        store.save(settings, &store_defaults()).unwrap();
        let saved = store.load().unwrap();
        assert_eq!(speech_key(&saved, "open-ai"), "open-ai-secret");

        assert_eq!(
            keyring.items(),
            items(&[
                ("live", "live-secret"),
                ("open-ai", "open-ai-secret"),
                ("second", "second-secret")
            ])
        );
        assert!(!file().contains("secret"), "{}", file());
        let written: Value = serde_json::from_str(&file()).unwrap();
        assert_eq!(written["stt"]["entries"][0]["key"], json!("keyring"));
        assert_eq!(written["stt"]["entries"][0].get("api_key"), None);

        let form = settings_json(&saved).unwrap();
        assert!(!form.to_string().contains("secret"), "{form}");
        let has: Vec<_> = form["stt"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["has_key"].clone())
            .collect();
        assert_eq!(has, [json!(true), json!(true), json!(true), json!(false)]);
        for shown in form["stt"]["entries"].as_array().unwrap() {
            let mut sent = shown.clone();
            sent.as_object_mut().unwrap().remove("has_key");
            entries::check(&sent).unwrap();
        }

        // An untouched form keeps both keys; a replaced key changes and a cleared one empties.
        let keys = |config: &DesktopConfig| {
            ["live", "open-ai", "second", "blank"].map(|id| speech_key(config, id).to_owned())
        };
        let after_untouched = store.save(form.clone(), &saved).unwrap();
        let mut edited = form;
        edited["stt"]["entries"][0]["api_key"] = json!("replaced");
        edited["stt"]["entries"][1]["api_key"] = json!("open-ai-replaced");
        edited["stt"]["entries"][2]["api_key"] = json!("");
        let after_edit = store.save(edited, &after_untouched).unwrap();
        assert_eq!(
            keyring.items(),
            items(&[("live", "replaced"), ("open-ai", "open-ai-replaced")]),
            "a cleared key leaves the keyring"
        );
        assert_eq!(store.load().unwrap(), after_edit);
        let mut removed = settings_json(&after_edit).unwrap();
        removed["stt"]["entries"].as_array_mut().unwrap().remove(1);
        store.save(removed, &after_edit).unwrap();
        assert_eq!(
            keyring.items(),
            items(&[("live", "replaced")]),
            "a deleted entry's key leaves the keyring"
        );
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            keys(&after_untouched),
            ["live-secret", "open-ai-secret", "second-secret", ""]
        );
        assert_eq!(keys(&after_edit), ["replaced", "open-ai-replaced", "", ""]);
    }

    fn items(expected: &[(&str, &str)]) -> Vec<(String, String)> {
        let owned = |(account, key): &(&str, &str)| ((*account).to_owned(), (*key).to_owned());
        expected.iter().map(owned).collect()
    }

    /// A file with two speech servers and a writing endpoint, each with the fields of its key.
    fn keyed_file(home: &Value, office: &Value, writing: &Value) -> Value {
        let with = |mut fields: Value, key: &Value| {
            let key = key.as_object().unwrap().clone();
            fields.as_object_mut().unwrap().extend(key);
            fields
        };
        json!({
            "stt": {"entries": [
                with(json!({"kind": "realtime", "id": "home", "name": "Home", "active": true,
                    "address": "ws://127.0.0.1:8012", "model": "m"}), home),
                with(json!({"kind": "open_ai", "id": "office", "name": "Office", "active": false,
                    "address": "http://127.0.0.1:9/v1", "model": "m"}), office),
            ]},
            "writing": with(json!({"url": "http://127.0.0.1:9/v1", "model": "m"}), writing),
        })
    }

    fn write_file(store: &Store, contents: &str) {
        std::fs::create_dir_all(store.path.parent().unwrap()).unwrap();
        std::fs::write(&store.path, contents).unwrap();
    }

    #[test]
    fn a_save_whose_key_change_fails_leaves_the_file_and_the_keyring() {
        let typed = |key: &str| json!({"api_key": key});
        let home = |key: &str| json!({"stt": {"entries": keyed_file(&typed(key), &json!({}), &json!({}))["stt"]["entries"]}});
        // (what goes wrong, the change, what the refusal says)
        let cases = [
            (Fault::Write("home"), home("new"), "the disk is full"),
            (Fault::Cut("home"), home("replaced"), "read back"),
            (
                Fault::Write("writing"),
                json!({"stt": home("new")["stt"], "writing": {"api_key": "new"}}),
                "the disk is full",
            ),
            (Fault::Delete, home(""), "the item is in use"),
            (
                Fault::None,
                json!({"stt": {"entries": [
                    {"kind": "realtime", "id": "Writing", "name": "W", "active": true,
                     "address": "ws://127.0.0.1:8012", "model": "m", "api_key": "new"}]}}),
                "one key would replace the other",
            ),
        ];
        for (fault, change, reason) in cases {
            let keyring = FakeKeyring::default();
            let (store, dir) = store_with("key-fails", &keyring);
            write_file(
                &store,
                &keyed_file(&typed("old"), &json!({}), &typed("w")).to_string(),
            );
            let current = store.start().unwrap().config;
            let before = std::fs::read_to_string(&store.path).unwrap();
            keyring.fail(fault);
            let form = merged(&current, &change).unwrap();
            let refused = store.save(form, &current).unwrap_err();
            let after = std::fs::read_to_string(&store.path).unwrap();
            assert!(refused.contains(reason), "{fault:?}: {refused}");
            for key in ["new", "replaced", "old"] {
                assert!(!refused.contains(&format!("“{key}”")), "{refused}");
            }
            assert_eq!(
                keyring.items(),
                items(&[("home", "old"), ("writing", "w")]),
                "{fault:?}"
            );
            let json = |text: &str| serde_json::from_str::<DesktopConfig>(text).unwrap();
            assert_eq!(json(&after), json(&before), "{fault:?}");

            // A file that cannot be written takes the stored key back too.
            keyring.fail(Fault::None);
            let config = Store::check(merged(&current, &home("new")).unwrap(), &current).unwrap();
            let refused = store.replace(config, &current, |_, _| Err("No space left.".to_owned()));
            assert_eq!(refused.unwrap_err(), "No space left.");
            assert_eq!(
                keyring.items(),
                items(&[("home", "old"), ("writing", "w")]),
                "{fault:?}"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn without_a_keyring_a_key_stays_in_the_file_with_a_warning_until_a_start_finds_one() {
        let keyring = FakeKeyring::default();
        let (store, dir) = store_with("no-keyring", &keyring);
        keyring.fail(Fault::Unavailable);
        let typed = json!({"api_key": "secret"});
        let change = keyed_file(&typed, &json!({}), &typed);
        let form = merged(&store_defaults(), &change).unwrap();
        let saved = store.save(form, &store_defaults()).unwrap();
        let file = || std::fs::read_to_string(&store.path).unwrap();
        assert_eq!(file().matches("\"api_key\": \"secret\"").count(), 2);
        let warning = format!(
            "This key is stored in plain text in desktop.json because {}.",
            Desktop::NO_KEYRING
        );
        let shown = settings_json(&saved).unwrap();
        assert_eq!(shown["stt"]["entries"][0]["key_warning"], warning);
        assert_eq!(shown["stt"]["entries"][1].get("key_warning"), None);
        assert_eq!(shown["writing"]["key_warning"], warning);
        assert!(!shown.to_string().contains("secret"), "{shown}");

        let started = store.start().unwrap();
        assert_eq!((started.config, started.keys), (saved.clone(), Vec::new()));

        keyring.fail(Fault::None);
        let look = merged(&saved, &json!({"look": "holo"})).unwrap();
        store.save(look, &saved).unwrap();
        assert_eq!(keyring.items(), [], "only a start moves a saved key");

        let started = store.start().unwrap();
        assert_eq!(
            keyring.items(),
            items(&[("home", "secret"), ("writing", "secret")])
        );
        assert!(!file().contains("secret"), "{}", file());
        assert_eq!(started.keys.len(), 1);
        let shown = settings_json(&started.config).unwrap();
        assert_eq!(shown["writing"]["has_key"], true);
        assert!(!shown.to_string().contains("key_warning"), "{shown}");
        assert_eq!(store.start().unwrap().keys, [], "told once");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A start on a file with plaintext keys, with the key of `home` stored as `old` before.
    struct Move {
        case: &'static str,
        file: String,
        fault: Fault,
        stored: &'static [(&'static str, &'static str)],
        /// Why nothing moved.
        refusal: Option<&'static str>,
    }

    fn moves() -> Vec<Move> {
        const ALL: &[(&str, &str)] =
            &[("home", "h-key"), ("office", "o-key"), ("writing", "w-key")];
        const OLD: &[(&str, &str)] = &[("home", "old")];
        let plain = |key: &str| json!({"api_key": key});
        let (stored, none) = (json!({"key": "keyring"}), json!({}));
        let all = keyed_file(&plain("h-key"), &plain("o-key"), &plain("w-key"));
        let changed = |pointer: &str, value: Value| {
            let mut file = all.clone();
            *file.pointer_mut(pointer).unwrap() = value;
            file.to_string()
        };
        let mut unreadable = all.clone();
        unreadable["ending_pause"] = json!({"paste": 9});
        let pasted = json!({"key": "keyring", "api_key": "h-key"});
        let twice = r#""api_key":"h-key","api_key":"other""#;
        let moved = |case, file: String, stored| Move {
            case,
            file,
            fault: Fault::None,
            stored,
            refusal: None,
        };
        let refused = |case, file: String, fault, reason| Move {
            case,
            file,
            fault,
            stored: OLD,
            refusal: Some(reason),
        };
        vec![
            moved("every key", all.to_string(), ALL),
            moved("an unreadable setting", unreadable.to_string(), ALL),
            moved(
                "an unreadable server",
                changed("/stt/entries/1/address", json!("no address")),
                ALL,
            ),
            moved(
                "one is stored already",
                keyed_file(&stored, &plain("o-key"), &none).to_string(),
                &[("home", "old"), ("office", "o-key")],
            ),
            moved(
                "a key pasted over a stored one",
                keyed_file(&pasted, &none, &none).to_string(),
                &[("home", "h-key")],
            ),
            moved(
                "nothing to move",
                keyed_file(&stored, &none, &none).to_string(),
                OLD,
            ),
            refused(
                "the last write fails",
                all.to_string(),
                Fault::Write("writing"),
                "the disk is full",
            ),
            refused(
                "a key is cut",
                all.to_string(),
                Fault::Cut("office"),
                "read back",
            ),
            refused(
                "two ids share an item",
                changed("/stt/entries/1/id", json!("HOME")),
                Fault::None,
                "one key would replace the other",
            ),
            refused(
                "a repeated field",
                all.to_string().replace(r#""api_key":"h-key""#, twice),
                Fault::None,
                "“api_key” twice",
            ),
        ]
    }

    #[test]
    fn a_start_moves_every_plaintext_key_or_leaves_the_file_and_says_why() {
        // High risk: a key that is in neither place is lost.
        for Move {
            case,
            file: original,
            fault,
            stored,
            refusal,
        } in moves()
        {
            let keyring = FakeKeyring::default();
            let (store, dir) = store_with("moves", &keyring);
            keyring.set("home", "old").unwrap();
            keyring.fail(fault);
            write_file(&store, &original);
            let copy = store.sibling("desktop.json.ignored-1");
            std::fs::write(&copy, &original).unwrap();

            let started = store.start().unwrap();
            let file = std::fs::read_to_string(&store.path).unwrap();
            let kept = std::fs::read_to_string(&copy).unwrap();
            let backup = started
                .ignored
                .map(|ignored| std::fs::read_to_string(ignored.backup).unwrap());
            let _ = std::fs::remove_dir_all(&dir);

            assert_eq!(keyring.items(), items(stored), "{case}");
            assert_eq!(kept, original, "{case}: an older copy is not rewritten");
            if let Some(reason) = refusal {
                assert_eq!(file, original, "{case}");
                let [told] = started.keys.as_slice() else {
                    panic!("{case}: {:?}", started.keys);
                };
                assert!(
                    told.failed && told.notice.contains(reason),
                    "{case}: {told:?}"
                );
                assert!(!told.notice.contains("-key"), "{case}: {told:?}");
                let shown = settings_json(&started.config).unwrap().to_string();
                assert!(!shown.contains(Desktop::NO_KEYRING), "{case}: {shown}");
            } else {
                assert_moved(case, &original, &file, backup.as_deref(), &started.keys);
            }
        }
    }

    fn assert_moved(
        case: &str,
        original: &str,
        file: &str,
        backup: Option<&str>,
        told: &[KeyNotice],
    ) {
        for text in std::iter::once(file).chain(backup) {
            assert!(!text.contains("-key\""), "{case}: {text}");
        }
        let mut wanted: Value = serde_json::from_str(original).unwrap();
        for (_, fields) in key_holders(&mut wanted) {
            if fields.remove("api_key").is_some() {
                fields.insert("key".to_owned(), json!("keyring"));
            }
        }
        assert_eq!(
            serde_json::from_str::<Value>(file).unwrap(),
            wanted,
            "{case}: nothing else changes"
        );
        assert_eq!(told.len(), usize::from(file != original), "{case}");
        for told in told {
            assert!(
                !told.failed && told.notice.contains("desktop.json.ignored-1"),
                "{case}: {told:?}"
            );
        }
    }

    #[test]
    fn a_stored_key_that_cannot_be_read_is_told_and_its_reference_is_kept() {
        let stored = json!({"key": "keyring"});
        let original = keyed_file(&stored, &json!({}), &stored).to_string();
        for (fault, reason) in [
            (Fault::Unavailable, Desktop::NO_KEYRING),
            (Fault::None, "it has no key for “home”"),
        ] {
            let keyring = FakeKeyring::default();
            let (store, dir) = store_with("unread", &keyring);
            write_file(&store, &original);
            keyring.fail(fault);
            let started = store.start().unwrap();
            assert_eq!(started.keys.len(), 1);
            assert!(
                started.keys[0].notice.contains(reason),
                "{:?}",
                started.keys
            );
            let shown = settings_json(&started.config).unwrap();
            assert_eq!(shown["writing"]["has_key"], true);
            let warning = shown["writing"]["key_warning"].as_str().unwrap();
            assert!(warning.contains("could not be read"), "{warning}");

            let form = merged(&started.config, &json!({"look": "holo"})).unwrap();
            store.save(form, &started.config).unwrap();
            keyring.fail(Fault::None);
            keyring.set("home", "h").unwrap();
            keyring.set("writing", "w").unwrap();
            let again = store.start().unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            assert_eq!(again.keys, []);
            assert_eq!(
                (
                    speech_key(&again.config, "home"),
                    writing_key(&again.config)
                ),
                ("h", "w")
            );
        }
    }

    #[test]
    fn the_writing_prompt_is_shown_as_in_effect_saved_when_changed_and_refused_when_blank() {
        let (store, dir) = store("prompt");
        let endpoint = json!({"url": "http://127.0.0.1:8000/v1", "model": "m", "api_key": "k"});
        let mut settings = settings_json(&store_defaults()).unwrap();
        assert_eq!(settings["writing_default_prompt"], DEFAULT_PROMPT);
        settings["writing"] = endpoint;
        let mut current = store.save(settings, &store_defaults()).unwrap();
        let file = || std::fs::read_to_string(&store.path).unwrap();
        assert!(!file().contains("prompt"), "the default is not stored");
        let mut shown = settings_json(&current).unwrap();
        assert_eq!(shown["writing"]["prompt"], DEFAULT_PROMPT);

        shown["writing"]["prompt"] = json!("  Be brief.\nNo greeting.  ");
        current = store.save(shown, &current).unwrap();
        assert_eq!(
            current.writing.as_ref().unwrap().prompt(),
            "Be brief.\nNo greeting."
        );
        assert_eq!(store.load().unwrap(), current, "kept after a restart");
        let mut shown = settings_json(&current).unwrap();
        assert_eq!(shown["writing"]["prompt"], "Be brief.\nNo greeting.");

        for blank in ["", " \n\t"] {
            shown["writing"]["prompt"] = json!(blank);
            let refused = store.save(shown.clone(), &current).unwrap_err();
            assert!(
                refused.starts_with("writing.prompt must not be blank"),
                "{refused}"
            );
            assert_eq!(store.load().unwrap(), current, "nothing was written");
        }

        shown["writing"]["prompt"] = json!(DEFAULT_PROMPT);
        store.save(shown, &current).unwrap();
        assert!(
            !file().contains("prompt"),
            "restoring the default removes it"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn writing_openings_are_shown_saved_across_a_restart_and_refused_when_unusable() {
        let (store, dir) = store("openings");
        let mut settings = settings_json(&store_defaults()).unwrap();
        settings["writing"] =
            json!({"url": "http://127.0.0.1:8000/v1", "model": "m", "api_key": "k"});
        let mut current = store.save(settings, &store_defaults()).unwrap();
        let file = || std::fs::read_to_string(&store.path).unwrap();
        assert!(!file().contains("openings"));
        assert!(
            settings_json(&current).unwrap()["writing"]
                .get("openings")
                .is_none()
        );

        let mut shown = settings_json(&current).unwrap();
        shown["writing"]["openings"] = json!([
            {"phrase": "Write me an email", "prompt": " Greeting, body, sign-off. "},
            {"phrase": "write a message", "prompt": "Short and casual."},
        ]);
        current = store.save(shown, &current).unwrap();
        let expected = json!([
            {"phrase": "write me an email", "prompt": "Greeting, body, sign-off."},
            {"phrase": "write a message", "prompt": "Short and casual."},
        ]);
        assert_eq!(
            settings_json(&current).unwrap()["writing"]["openings"],
            expected
        );
        assert_eq!(store.load().unwrap(), current, "kept after a restart");

        for (openings, refusal) in [
            (
                json!([{"phrase": "a", "prompt": "x"}, {"phrase": "A!", "prompt": "y"}]),
                "writing.openings has “a” twice.",
            ),
            (
                json!([{"phrase": "a", "prompt": "  "}]),
                "writing.openings has a blank prompt for “a”.",
            ),
            (
                json!([{"phrase": " ", "prompt": "x"}]),
                "writing.openings needs a phrase",
            ),
        ] {
            let mut shown = settings_json(&current).unwrap();
            shown["writing"]["openings"] = openings;
            let refused = store.save(shown, &current).unwrap_err();
            assert!(refused.starts_with(refusal), "{refused}");
            assert_eq!(store.load().unwrap(), current, "nothing was written");
        }

        let mut shown = settings_json(&current).unwrap();
        shown["writing"]["openings"] = json!([]);
        store.save(shown, &current).unwrap();
        assert!(!file().contains("openings"), "an empty list is not written");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_writing_endpoint_is_checked_and_its_key_is_hidden_preserved_replaced_or_cleared() {
        let (store, dir) = store("writing");
        let mut settings = settings_json(&store_defaults()).unwrap();
        settings["writing"] = json!({"url": "ftp://x", "model": "m", "api_key": "k"});
        let refused = store.save(settings.clone(), &store_defaults()).unwrap_err();
        assert!(refused.starts_with("writing.url must be"), "{refused}");
        assert!(!store.path.exists());
        settings["writing"] =
            json!({"url": "http://127.0.0.1:8000/v1/", "model": "m", "api_key": "k"});
        let mut current = store.save(settings, &store_defaults()).unwrap();
        for replacement in [None, Some("new-key"), Some("")] {
            let mut shown = settings_json(&current).unwrap();
            assert!(shown["writing"].get("api_key").is_none());
            assert_eq!(
                shown["writing"]["has_key"],
                !writing_key(&current).is_empty()
            );
            shown["writing"]["model"] = json!("updated");
            let expected = replacement.unwrap_or("k");
            if let Some(key) = replacement {
                shown["writing"]["api_key"] = json!(key);
            }
            current = store.save(shown, &current).unwrap();
            assert_eq!(writing_key(&current), expected);
            assert_eq!(store.load().unwrap(), current);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_saved_config_stays_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let (store, dir) = store("private");
        let mut settings = settings_json(&store_defaults()).unwrap();
        settings["writing"] = json!({"url": "http://127.0.0.1:8000/v1", "model": "m"});
        settings["stt"] = json!({"entries": [
            {"kind": "realtime", "id": "s", "name": "Realtime", "active": true, "address": "ws://127.0.0.1:8012", "model": "m"},
            {"kind": "open_ai", "id": "p", "name": "P", "active": false, "address": "http://127.0.0.1:9/v1", "model": "m", "api_key": "k"}
        ]});
        // A leftover from an earlier crash must not lend its permissions to the new file.
        std::fs::create_dir_all(store.path.parent().unwrap()).unwrap();
        let leftover = store.path.with_extension("json.tmp");
        std::fs::write(&leftover, "old").unwrap();
        std::fs::set_permissions(&leftover, std::fs::Permissions::from_mode(0o644)).unwrap();

        store.save(settings.clone(), &store_defaults()).unwrap();
        let first = std::fs::metadata(&store.path).unwrap().permissions().mode() & 0o777;
        store.save(settings, &store_defaults()).unwrap();
        let again = std::fs::metadata(&store.path).unwrap().permissions().mode() & 0o777;
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!((first, again), (0o600, 0o600));
    }

    #[test]
    fn invalid_settings_are_refused_with_the_loaders_message_and_nothing_is_written() {
        let (store, dir) = store("invalid");
        let mut settings = settings_json(&store_defaults()).unwrap();
        settings["ending_pause"] = json!({"paste": 9});

        let error = store.save(settings, &store_defaults()).unwrap_err();
        let exists = store.path.exists() || store.path.parent().unwrap().exists();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            error,
            "The paste pause must be a number of seconds from 0 to 5."
        );
        assert!(!exists, "nothing is created for invalid settings");
    }

    #[test]
    fn a_merge_patch_merges_objects_removes_nulls_and_replaces_lists() {
        for (target, patch, expected) in [
            (
                json!({"a": {"b": 1, "c": 2}}),
                json!({"a": {"b": 3}}),
                json!({"a": {"b": 3, "c": 2}}),
            ),
            (json!({"a": 1, "b": 2}), json!({"a": null}), json!({"b": 2})),
            (
                json!({"a": [1, 2, 3]}),
                json!({"a": [4]}),
                json!({"a": [4]}),
            ),
            (
                json!({"a": 1}),
                json!({"a": {"b": 1}}),
                json!({"a": {"b": 1}}),
            ),
            (json!({"a": {"b": 1}}), json!({"a": 5}), json!({"a": 5})),
            (
                json!({"a": 1}),
                json!({"b": {"c": null}}),
                json!({"a": 1, "b": {}}),
            ),
        ] {
            let mut merged = target.clone();
            merge_patch(&mut merged, &patch);
            assert_eq!(merged, expected, "{target} + {patch}");
        }
    }

    /// The form of the default config with `change` merged in, as the commands build it.
    fn judged(current: &DesktopConfig, change: &Value) -> Result<DesktopConfig, String> {
        judge(merged(current, change).unwrap(), current)
    }

    #[test]
    fn only_what_a_change_touches_gets_the_checks_settings_runs_on_it() {
        let missing = |folder: &str| json!({"kind": "on_device", "id": "d", "name": "Here", "active": true, "model": folder});
        let current = judged(
            &store_defaults(),
            &json!({"stt": {"entries": [missing("/models/gone")]}}),
        )
        .unwrap_err();
        assert!(
            current.contains("/models/gone"),
            "a new folder is checked: {current}"
        );

        // Settings checks a folder when it is chosen, so one already saved stays through other changes.
        let mut config = store_defaults();
        let mut form = settings_json(&config).unwrap();
        form["stt"]["entries"] = json!([missing("/models/gone")]);
        form.as_object_mut()
            .unwrap()
            .remove("writing_default_prompt");
        config = DesktopConfig::from_json_str(&form.to_string()).unwrap();
        assert!(judged(&config, &json!({"look": "neon"})).is_ok());

        let (_, dir) = store("judge-wake");
        let missing = dir.join("missing.onnx");
        let defaults = store_defaults();
        let patch = json!({"wake": {"capture": {"model": missing}}});
        let refused = judged(&defaults, &patch).unwrap_err();
        assert!(
            refused.contains("could not be loaded") && refused.contains("missing.onnx"),
            "{refused}"
        );
        let saved = load(&patch, &defaults).unwrap();
        assert!(judged(&saved, &json!({"look": "neon"})).is_ok());
    }

    fn store_defaults() -> DesktopConfig {
        DesktopConfig::from_json_str("{}").unwrap()
    }
}
