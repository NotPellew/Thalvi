//! Moving the lists out of the config file, saving them together with it, and merging into them.

use std::path::PathBuf;

use serde_json::json;

use super::super::fakes::{FakeKeyring, Fault, speech_key, store_at};
use super::super::{StartedSettings, settings_json};
use super::*;

/// A config folder of its own, deleted after the test.
struct Home(PathBuf);

impl Home {
    fn new(name: &str, config: &Value) -> Self {
        let home = Self(
            std::env::temp_dir().join(format!("thalvi-app-words-{name}-{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(&home.0);
        std::fs::create_dir_all(&home.0).unwrap();
        std::fs::write(home.0.join("desktop.json"), config.to_string()).unwrap();
        home
    }

    /// The store as a start of the app makes it.
    fn store(&self) -> Store {
        store_at(self.0.join("desktop.json"))
    }

    fn started(&self) -> (Store, DesktopConfig) {
        let store = self.store();
        let started = store.start().unwrap();
        assert_eq!(started.words_problem, None);
        (store, started.config)
    }

    fn text(&self, name: &str) -> String {
        std::fs::read_to_string(self.0.join(name)).unwrap()
    }

    fn json(&self, name: &str) -> Value {
        serde_json::from_str(&self.text(name)).unwrap()
    }

    /// Makes every write of the config file fail: a folder is where its new content goes first.
    fn keep_config_file(&self) {
        std::fs::create_dir_all(self.0.join("desktop.json.tmp")).unwrap();
    }

    fn free_config_file(&self) {
        std::fs::remove_dir(self.0.join("desktop.json.tmp")).unwrap();
    }

    fn files(&self) -> Vec<String> {
        let mut files: Vec<String> = std::fs::read_dir(&self.0)
            .unwrap()
            .map(|file| file.unwrap().file_name().into_string().unwrap())
            .collect();
        files.sort();
        files
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn filled() -> Value {
    json!({
        "look": "holo",
        "a_newer_setting": {"kept": true},
        "stt": {
            "phrases": ["Thalvi", "Cybrex2"],
            "replacements": [
                {"heard": "neon", "written": "Gemini 4 Neon", "app": "T3 Code"},
                {"heard": "get hub", "written": "GitHub"},
            ],
        },
        "apps": {"T3 Code": {"classes": ["t3-code"], "input_keys": ["ctrl", "l"]}},
    })
}

fn lists(config: &DesktopConfig) -> Value {
    let stt = settings_json(config).unwrap()["stt"].clone();
    json!([stt["phrases"], stt["replacements"]])
}

#[test]
fn the_first_start_moves_the_lists_and_leaves_the_rest_of_the_config_file() {
    let mut original = filled();
    let home = Home::new("move", &original);
    let before = home.store().load().unwrap();
    let (_, config) = home.started();
    let shown = json!([original["stt"]["phrases"], original["stt"]["replacements"]]);
    assert_eq!(lists(&config), shown);
    assert_eq!(config, before, "dictation sees no difference");
    let mut rest = original.clone();
    rest["stt"] = json!({});
    assert_eq!(home.json("desktop.json"), rest);
    assert_eq!(home.files(), ["desktop.json", "words.json"]);

    let moved = home.text("words.json");
    let (_, again) = home.started();
    assert_eq!(again, config);
    assert_eq!(
        home.text("words.json"),
        moved,
        "a later start changes nothing"
    );

    // An older version wrote the lists into the config file again.
    original["stt"]["phrases"] = json!(["Kubernetes"]);
    original["stt"]["replacements"] = json!([{"heard": "get hub", "written": "GitHub!"}]);
    std::fs::write(home.0.join("desktop.json"), original.to_string()).unwrap();
    home.keep_config_file();
    let started = home.store().start().unwrap();
    assert!(started.words_problem.is_some());
    assert_eq!(
        home.text("words.json"),
        moved,
        "a move that fails keeps the records it found"
    );
    home.free_config_file();
    let (_, both) = home.started();
    assert_eq!(
        lists(&both),
        json!([
            ["Thalvi", "Cybrex2", "Kubernetes"],
            [
                {"heard": "neon", "written": "Gemini 4 Neon", "app": "T3 Code"},
                {"heard": "get hub", "written": "GitHub!"},
            ],
        ])
    );
}

#[test]
fn a_move_that_fails_leaves_the_config_file_and_says_why() {
    type Write = fn(&Path, &str) -> io::Result<()>;
    let full = |_: &Path, _: &str| Err(io::Error::other("the disk is full"));
    let half = |path: &Path, json: &str| write_atomically(path, &json[..json.len() / 2]);
    let other = |path: &Path, json: &str| write_atomically(path, &json.replace("Thalvi", "Talvi"));
    let gone = |_: &Path, _: &str| Ok(());
    let failures: [(&str, Write, &str); 5] = [
        ("full", full, "the disk is full"),
        ("half", half, "did not read back"),
        ("other", other, "did not read back as it was written"),
        ("gone", gone, "(os error 2)"),
        (
            "kept",
            write_atomically,
            "desktop.json could not be changed",
        ),
    ];
    for (name, write, reason) in failures {
        let home = Home::new(name, &filled());
        if name == "kept" {
            home.keep_config_file();
        }
        let original = home.text("desktop.json");
        let store = home.store();
        let mut config = store.load().unwrap();
        let before = config.clone();
        let problem = store.open_words(&mut config, write).unwrap_err();
        assert!(problem.contains(reason), "{problem}");
        assert_eq!(config, before, "the lists stay in use");
        assert_eq!(home.text("desktop.json"), original);
        assert!(store.words().is_none(), "nothing is synced");
        if name == "kept" {
            home.free_config_file();
        }
        assert_eq!(home.files(), ["desktop.json"]);

        // Until a start moves them, a save keeps the lists where they are, and an entry deleted by
        // then does not come back.
        let mut form = settings_json(&config).unwrap();
        form["stt"]["phrases"] = json!(["Thalvi"]);
        store.save(form, &config).unwrap();
        assert_eq!(
            home.json("desktop.json")["stt"]["phrases"],
            json!(["Thalvi"])
        );
        let (_, config) = home.started();
        assert_eq!(config.stt.phrases.phrases(), ["Thalvi"]);
        assert_eq!(config.stt.replacements, before.stt.replacements);
    }
}

#[test]
fn a_config_with_a_setting_the_loader_ignores_as_doubled_is_not_rewritten_by_the_move() {
    let home = Home::new("doubled", &json!({}));
    let doubled =
        r#"{"recordings": {"audio": false, "audio": true}, "stt": {"phrases": ["Thalvi"]}}"#;
    std::fs::write(home.0.join("desktop.json"), doubled).unwrap();
    for start in ["first", "second"] {
        let started = home.store().start().unwrap();
        assert!(started.ignored.is_some(), "{start} start says so");
        assert!(!started.config.recordings.audio, "{start} start");
        assert_eq!(started.config.stt.phrases.phrases(), ["Thalvi"]);
        let problem = started.words_problem.unwrap();
        assert!(problem.contains("“audio” twice"), "{problem}");
        assert_eq!(home.text("desktop.json"), doubled);
    }
}

#[test]
fn a_word_deleted_after_a_move_that_failed_stays_deleted() {
    let home = Home::new("deleted", &filled());
    home.started();
    let moved = home.text("words.json");
    // The config file comes back from a backup, and can't be changed.
    std::fs::write(home.0.join("desktop.json"), filled().to_string()).unwrap();
    home.keep_config_file();
    let store = home.store();
    let started = store.start().unwrap();
    assert!(started.words_problem.is_some());
    let mut form = settings_json(&started.config).unwrap();
    form["stt"]["phrases"] = json!(["Cybrex2"]);
    store.save(form.clone(), &started.config).unwrap_err();
    assert_eq!(home.text("words.json"), moved);
    home.free_config_file();

    let mut look = settings_json(&started.config).unwrap();
    look["look"] = json!("neon");
    let config = store.save(look, &started.config).unwrap();
    assert!(
        store.words().is_none(),
        "only a change of a list moves them"
    );
    assert_eq!(lists(&config), lists(&started.config));
    let config = store.save(form, &config).unwrap();
    assert_eq!(config.stt.phrases.phrases(), ["Cybrex2"]);
    assert_eq!(home.json("desktop.json")["stt"].get("phrases"), None);
    assert_eq!(home.started().1, config);
}

#[test]
fn a_words_file_that_cannot_be_read_is_kept_and_named() {
    for (name, text, reason) in [
        ("damaged", "{\"version\":1,\"dev", "incomplete or damaged"),
        ("newer", "{\"version\":2}", "format version 2"),
    ] {
        let home = Home::new(name, &filled());
        std::fs::write(home.0.join("words.json"), text).unwrap();
        let original = home.text("desktop.json");
        let StartedSettings {
            config,
            words_problem,
            ..
        } = home.store().start().unwrap();
        let problem = words_problem.unwrap();
        assert!(
            problem.contains("words.json") && problem.contains(reason),
            "{problem}"
        );
        assert_eq!(config.stt.phrases.phrases(), ["Thalvi", "Cybrex2"]);
        assert!(
            problem.contains("stay in") && problem.contains("desktop.json"),
            "{problem}"
        );
        assert_eq!(home.text("desktop.json"), original);
        assert_eq!(home.text("words.json"), text);

        // A start before this one moved the lists out of the config file.
        std::fs::write(home.0.join("desktop.json"), "{}").unwrap();
        let started = home.store().start().unwrap();
        assert_eq!(lists(&started.config), json!([null, null]));
        let problem = started.words_problem.unwrap();
        assert!(
            problem.contains("words.json")
                && problem.contains(reason)
                && problem.contains("are not in use"),
            "{problem}"
        );
        assert!(!problem.contains("desktop.json"), "{problem}");
        assert_eq!(home.text("words.json"), text);
    }
}

#[test]
fn a_save_writes_both_files_or_neither() {
    let home = Home::new("both", &filled());
    let (store, config) = home.started();
    let (words, desktop) = (home.text("words.json"), home.text("desktop.json"));
    let mut form = settings_json(&config).unwrap();
    form["look"] = json!("neon");
    let config = store.save(form, &config).unwrap();
    assert_eq!(home.text("words.json"), words, "no list changed");
    assert_ne!(home.text("desktop.json"), desktop);

    let mut form = settings_json(&config).unwrap();
    form["stt"]["phrases"] = json!(["Cybrex2", "Kubernetes"]);
    // A folder in the way of the config file makes its write fail, after that of `words.json`.
    let desktop = home.text("desktop.json");
    let path = home.0.join("desktop.json");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir_all(path.join("in the way")).unwrap();
    store.save(form.clone(), &config).unwrap_err();
    assert_eq!(home.text("words.json"), words);
    std::fs::remove_dir_all(&path).unwrap();
    std::fs::write(&path, desktop).unwrap();

    let mut twice = form.clone();
    twice["stt"]["replacements"] = json!([
        {"heard": "neon", "written": "Gemini 4 Neon", "app": "T3 Code"},
        {"heard": "Neon", "written": "Neon light", "app": "t3 code"},
    ]);
    let refused = store.save(twice, &config).unwrap_err();
    assert_eq!(
        refused,
        "Each heard phrase must be unique, ignoring case, within one app."
    );
    assert_eq!(home.text("words.json"), words);

    let saved = store.save(form, &config).unwrap();
    assert_eq!(saved.stt.phrases.phrases(), ["Cybrex2", "Kubernetes"]);
    assert_eq!(home.json("desktop.json")["stt"].get("phrases"), None);
    assert_eq!(home.started().1, saved);
}

#[test]
fn a_save_that_changes_api_keys_keeps_the_lists_out_of_the_config_file() {
    let mut original = filled();
    original["stt"]["entries"] = json!([{"kind": "realtime", "id": "home", "name": "Home",
        "active": true, "address": "ws://127.0.0.1:8012", "model": "m", "api_key": "old"}]);
    let home = Home::new("keys", &original);
    let keyring = FakeKeyring::default();
    let path = home.0.join("desktop.json");
    let store = Store::new(Some(path), keyring.keyring()).unwrap();
    let config = store.start().unwrap().config;
    let listless = || {
        let stt = home.json("desktop.json")["stt"].clone();
        assert_eq!(
            (stt.get("phrases"), stt.get("replacements")),
            (None, None),
            "{stt}"
        );
    };
    listless();

    let mut form = settings_json(&config).unwrap();
    form["stt"]["entries"][0]["api_key"] = json!("new");
    form["stt"]["phrases"] = json!(["Kubernetes"]);
    let config = store.save(form, &config).unwrap();
    assert_eq!(speech_key(&config, "home"), "new");
    assert_eq!(config.stt.phrases.phrases(), ["Kubernetes"]);
    listless();

    // The key can't be deleted: the save fails after it replaced both files.
    keyring.fail(Fault::Delete);
    let (words, desktop, held) = (
        home.json("words.json"),
        home.json("desktop.json"),
        store.words(),
    );
    let mut form = settings_json(&config).unwrap();
    form["stt"]["entries"][0]["api_key"] = json!("");
    form["stt"]["phrases"] = json!(["Kubernetes", "Lost"]);
    store.save(form, &config).unwrap_err();
    assert_eq!(home.json("desktop.json"), desktop);
    assert_eq!(home.json("words.json"), words);
    assert_eq!(store.words(), held);
    assert_eq!(store.start().unwrap().config, config);
}

#[test]
fn a_change_made_on_an_older_list_keeps_what_was_merged_since() {
    let current = DesktopConfig::from_json_str(
        &json!({"stt": {
            "phrases": ["Thalvi", "Cybrex2", "Merged"],
            "replacements": [{"heard": "neon", "written": "Gemini"}, {"heard": "merged", "written": "M"}],
        }})
        .to_string(),
    )
    .unwrap();
    let seen = json!({
        "phrases": ["Thalvi", "Cybrex2", "Gone"],
        "replacements": [{"heard": "neon", "written": "Gemini"}],
    });
    for (change, expected) in [
        (
            json!({"phrases": ["Cybrex2", "Gone", "Added"]}),
            json!({"phrases": ["Cybrex2", "Merged", "Added"]}),
        ),
        (json!({"phrases": null}), json!({"phrases": ["Merged"]})),
        (
            json!({"replacements": [{"heard": "neon", "written": "Gemini 4"}]}),
            json!({"replacements": [{"heard": "merged", "written": "M"}, {"heard": "neon", "written": "Gemini 4"}]}),
        ),
        (json!({"wait": true}), json!({"wait": true})),
    ] {
        assert_eq!(
            over_merged(json!({"stt": change}), &seen, &current),
            json!({"stt": expected}),
            "{change}"
        );
    }
    let other = json!({"look": "neon"});
    assert_eq!(over_merged(other.clone(), &seen, &current), other);
}
