//! Keeps API keys out of the settings file: moves them to the credential store and masks them for
//! the form.

use std::path::PathBuf;

use serde_json::{Map, Value};
use thalvi_desktop::config::{DesktopConfig, duplicate_field};
use thalvi_desktop::host::Desktop;
use thalvi_desktop::keyring::{ApiKey, Changed, KeyringError, WRITING, same_account};
use thalvi_desktop::writing::Writing;

use super::{BACKUP_IGNORED, Store, entries_of, write_atomically, writing_has_endpoint};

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

    pub(super) fn unread(error: &KeyringError) -> Self {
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
    /// Moves every plaintext key in `text`, the file's contents, to the keyring, then replaces the
    /// file and `text` with one that says so; works on the JSON, so a setting that cannot be read
    /// stays as written. Without a keyring nothing changes, and Settings says so beside each key.
    pub(super) fn move_keys(&self, text: &mut String) -> Option<KeyNotice> {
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

    /// Replaces the saved `current` with `config`: new API keys go to the keyring first, then
    /// `take_effect` gets the config as saved and `write`, which replaces the file, and its words
    /// file when the lists changed, and deletes the items of keys that are gone. An error leaves
    /// the files and the keyring as they were.
    ///
    /// # Errors
    /// Why the lists can't be saved, why a key could not be stored or deleted, or the error of
    /// `take_effect`.
    pub fn replace(
        &self,
        mut config: DesktopConfig,
        current: &DesktopConfig,
        take_effect: impl FnOnce(&DesktopConfig, &dyn Fn() -> Result<(), String>) -> Result<(), String>,
    ) -> Result<DesktopConfig, String> {
        let before = self.words();
        let words = self.edit_words(current, &mut config)?;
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
            self.write_with(&config, words.as_ref())?;
            if gone.is_empty() {
                return Ok(());
            }
            self.keyring.remove(&gone).map(drop).map_err(|error| {
                let reason = format!(
                    "The API key could not be deleted from the {}: {error}.",
                    Desktop::KEYRING
                );
                match self.write_with(current, before.as_ref()) {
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

/// Gives each key of `config` that did not change the place `current` keeps it in.
pub(super) fn keep_saved(config: &mut DesktopConfig, current: &DesktopConfig) {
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
}

/// Replaces the key in `fields` with what the form shows of it.
pub(super) fn show_key(fields: &mut Map<String, Value>, key: &ApiKey) {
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
pub(super) fn unmask_keys(settings: &mut Value, current: &DesktopConfig) {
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

#[cfg(test)]
mod tests {
    use serde_json::json;
    use thalvi_desktop::entries;
    use thalvi_desktop::keyring::Items;

    use super::super::fakes::{FakeKeyring, Fault, speech_key, store_with, writing_key};
    use super::super::{merged, settings_json};
    use super::*;

    fn store_defaults() -> DesktopConfig {
        DesktopConfig::from_json_str("{}").unwrap()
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
}
