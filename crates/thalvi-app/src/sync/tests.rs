//! Computers that share a folder, and folders that are missing or do not answer.

use std::collections::BTreeSet;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;

use serde_json::{Value, json};
use thalvi_desktop::keyring::{Items, Keyring, KeyringError};
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::app::SyncedConfig;
use crate::settings::fakes::{FakeKeyring, store_at};
use crate::settings::{Store, settings_json};

/// Folders of one test, deleted after it.
struct Place(PathBuf);

impl Place {
    fn new(name: &str) -> Self {
        let place = Self(
            std::env::temp_dir().join(format!("thalvi-app-sync-{name}-{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(&place.0);
        std::fs::create_dir_all(place.0.join("shared")).unwrap();
        place
    }

    fn shared(&self) -> PathBuf {
        self.0.join("shared")
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One computer, and what Settings is told on it.
#[derive(Clone)]
struct Computer {
    saves: Arc<SyncedConfig>,
    shown: mpsc::UnboundedSender<Vec<String>>,
}

impl Computer {
    /// Starts the app on the config folder `name`.
    fn start(place: &Place, name: &str) -> (Self, UnboundedReceiver<Vec<String>>) {
        Self::start_on(place, &place.0.join(name).join("desktop.json"))
    }

    /// Starts the app on the config file `path`, which syncs when it is new.
    fn start_on(place: &Place, path: &Path) -> (Self, UnboundedReceiver<Vec<String>>) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        if !path.exists() {
            let folder = json!({"stt": {"words_folder": place.shared()}});
            std::fs::write(path, folder.to_string()).unwrap();
        }
        Self::start_with(store_at(path.to_owned()))
    }

    fn start_with(store: Store) -> (Self, UnboundedReceiver<Vec<String>>) {
        let started = store.start().unwrap();
        assert_eq!(started.words_problem, None);
        let (shown, notes) = mpsc::unbounded_channel();
        let saves = Arc::new(SyncedConfig::new(store, started.config));
        (Self { saves, shown }, notes)
    }

    fn save(&self, change: impl FnOnce(&mut Value)) {
        self.save_while(change, || ()).unwrap();
    }

    /// Saves, and runs `meanwhile` after the files are written and before the config is in use.
    fn save_while(
        &self,
        change: impl FnOnce(&mut Value),
        meanwhile: impl FnOnce(),
    ) -> Result<(), String> {
        self.saves
            .save_form(
                |current| {
                    let mut form = settings_json(current)?;
                    change(&mut form);
                    Ok(((), Some(form)))
                },
                |_, config, write| {
                    write()?;
                    meanwhile();
                    self.saves.set(config);
                    Ok(())
                },
            )
            .map(drop)
    }

    /// Starts the pass an earlier edit asked for, in the middle of a save, and lets it finish there
    /// if nothing holds it up.
    fn pass_amid_save(&self) -> JoinHandle<Vec<String>> {
        let (running, finished) = std::sync::mpsc::channel::<()>();
        let computer = self.clone();
        let pass = std::thread::spawn(move || {
            let _running = running;
            computer.pass(Pass::Write)
        });
        let _ = finished.recv_timeout(Duration::from_millis(500));
        pass
    }

    fn book(&self) -> Option<Book> {
        self.saves.store.words()
    }

    fn set_words(&self, words: &[&str]) {
        self.save(|form| form["stt"]["phrases"] = json!(words));
    }

    fn words(&self) -> Vec<String> {
        self.saves.config().stt.phrases.phrases().to_vec()
    }

    /// What it says about the files after a pass, when it had nothing to say before.
    fn pass(&self, wanted: Pass) -> Vec<String> {
        pass(&self.folder().unwrap(), wanted, Unusable::new(), self)
            .unwrap()
            .into_values()
            .collect()
    }

    fn read(&self) -> Vec<String> {
        self.pass(Pass::Read)
    }

    /// Its file in the shared folder.
    fn file(&self, place: &Place) -> PathBuf {
        place.shared().join(self.book().unwrap().file_name())
    }
}

impl Local for Computer {
    fn folder(&self) -> Option<PathBuf> {
        let folder = self.saves.config().stt.words_folder;
        folder.map(|folder| folder.path().to_owned())
    }

    fn copy(&self, folder: &Path) -> Option<Book> {
        self.saves.words_for(folder)
    }

    fn merge(&self, folder: &Path, copies: Vec<Book>) -> Result<(), String> {
        self.saves
            .merge_words(folder, copies, |_, config| self.saves.set(config))
    }

    fn show(&self, notes: Vec<String>) {
        let _ = self.shown.send(notes);
    }
}

#[test]
fn two_computers_that_share_a_folder_use_and_drop_each_others_entries() {
    let place = Place::new("two");
    let (one, _shown) = Computer::start(&place, "one");
    let (two, _shown) = Computer::start(&place, "two");
    one.save(|form| {
        form["stt"]["phrases"] = json!(["Thalvi", "Cybrex2"]);
        form["apps"] = json!({"T3 Code": {"classes": ["t3-code"]}});
        form["stt"]["replacements"] =
            json!([{"heard": "neon", "written": "Gemini", "app": "T3 Code"}]);
    });
    one.pass(Pass::Write);
    assert_eq!(
        two.words(),
        Vec::<String>::new(),
        "nothing arrives without reading"
    );
    assert_eq!(two.read(), Vec::<String>::new());
    assert_eq!(two.words(), ["Thalvi", "Cybrex2"]);
    assert!(two.saves.config().known_apps().contains_key("T3 Code"));

    two.set_words(&["Cybrex2", "Kubernetes"]);
    one.set_words(&["Thalvi", "Cybrex2", "Neon"]);
    two.pass(Pass::Write);
    // The other computer starts again instead of only reading.
    let (one, _shown) = Computer::start(&place, "one");
    one.read();
    two.read();
    for computer in [&one, &two] {
        assert_eq!(computer.words().len(), 3, "{:?}", computer.words());
        for word in ["Cybrex2", "Kubernetes", "Neon"] {
            assert!(computer.words().contains(&word.to_owned()));
        }
        assert_eq!(
            settings_json(&computer.saves.config()).unwrap()["stt"]["replacements"],
            json!([{"heard": "neon", "written": "Gemini", "app": "T3 Code"}])
        );
    }
    let (two, _shown) = Computer::start(&place, "two");
    assert_eq!(
        two.words(),
        one.words(),
        "without the folder, a start uses its own copy"
    );

    let mut files: Vec<_> = std::fs::read_dir(place.shared())
        .unwrap()
        .map(|file| file.unwrap().path())
        .collect();
    files.sort();
    let mut own = [one.file(&place), two.file(&place)];
    own.sort();
    assert_eq!(files, own, "each computer writes one file");
}

#[test]
fn configs_in_one_folder_keep_their_own_words_and_only_the_one_that_syncs_writes_a_file() {
    let place = Place::new("siblings");
    let home = place.0.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let lists = json!({"stt": {"phrases": ["Private"]}}).to_string();
    let private = ["desktop.json", "desktop.pr-12.json", "work.bak", "work"];
    for name in private {
        std::fs::write(home.join(name), &lists).unwrap();
    }
    let start = |name: &str| Computer::start_on(&place, &home.join(name)).0;
    let work = start("work.json");
    work.set_words(&["Thalvi"]);
    let mut own = BTreeSet::from([work.book().unwrap().file_name()]);
    for name in private {
        let config = start(name);
        assert_eq!(config.words(), ["Private"], "{name}");
        assert_eq!(config.folder(), None, "{name}");
        assert!(own.insert(config.book().unwrap().file_name()), "{name}");
    }
    work.read();
    assert_eq!(work.words(), ["Thalvi"]);
    let shared: Vec<_> = std::fs::read_dir(place.shared())
        .unwrap()
        .map(|file| file.unwrap().path())
        .collect();
    assert_eq!(shared, [work.file(&place)]);
    let mut files: Vec<_> = std::fs::read_dir(&home)
        .unwrap()
        .map(|file| file.unwrap().file_name().into_string().unwrap())
        .collect();
    files.sort();
    assert_eq!(
        files,
        [
            "desktop.json",
            "desktop.pr-12.json",
            "desktop.pr-12.words.json",
            "words.json",
            "work",
            "work.bak",
            "work.bak.words",
            "work.json",
            "work.words",
            "work.words.json"
        ]
    );
    for (name, words) in [("desktop.json", "Private"), ("work.json", "Thalvi")] {
        assert_eq!(start(name).words(), [words], "after a restart");
    }

    // The same file on Windows, another one where names differ by case.
    let same = home.join("Desktop.json").exists();
    if !same {
        std::fs::write(home.join("Desktop.json"), "{}").unwrap();
    }
    let (desktop, other) = (start("desktop.json"), start("Desktop.json"));
    assert_eq!(desktop.book() == other.book(), same);
    assert_eq!(same, cfg!(windows));
}

#[test]
fn a_computer_restored_from_a_backup_keeps_what_only_its_file_in_the_folder_has() {
    let place = Place::new("restored");
    let (one, _shown) = Computer::start(&place, "one");
    one.set_words(&["Baseline"]);
    let words = place.0.join("one").join("words.json");
    let backup = std::fs::read(&words).unwrap();
    one.set_words(&["Baseline", "Recent"]);
    one.pass(Pass::Write);
    std::fs::write(&words, backup).unwrap();

    let (one, _shown) = Computer::start(&place, "one");
    one.set_words(&["Baseline", "Local"]);
    assert_eq!(one.pass(Pass::Write), Vec::<String>::new());
    let mut words = one.words();
    words.sort();
    assert_eq!(words, ["Baseline", "Local", "Recent"]);
    let file = Book::parse(&std::fs::read(one.file(&place)).unwrap()).unwrap();
    assert_eq!(Some(file), one.book());
}

/// A keyring that refuses to delete a key, and runs a pass of `computer` before it says so.
#[derive(Clone, Default)]
struct Refusing {
    keys: FakeKeyring,
    computer: Arc<OnceLock<Computer>>,
    pass: Arc<Mutex<Option<JoinHandle<Vec<String>>>>>,
}

impl Items for Refusing {
    fn get(&self, account: &str) -> Result<Option<String>, KeyringError> {
        self.keys.get(account)
    }

    fn set(&self, account: &str, key: &str) -> Result<(), KeyringError> {
        self.keys.set(account, key)
    }

    fn delete(&self, _: &str) -> Result<(), KeyringError> {
        *self.pass.lock().unwrap() = Some(self.computer.get().unwrap().pass_amid_save());
        Err(KeyringError::Refused("the item is in use".to_owned()))
    }
}

#[test]
fn a_pass_amid_a_save_shares_neither_words_added_while_turning_sync_off_nor_a_refused_edit() {
    let place = Place::new("amid-save");
    let (off, _shown) = Computer::start(&place, "off");
    off.set_words(&["Public"]);
    let mut pass = None;
    off.save_while(
        |form| {
            let stt = form["stt"].as_object_mut().unwrap();
            stt.remove("words_folder");
            stt.insert("phrases".to_owned(), json!(["Public", "Private"]));
        },
        || pass = Some(off.pass_amid_save()),
    )
    .unwrap();
    assert_eq!(pass.unwrap().join().unwrap(), Vec::<String>::new());
    assert_eq!(off.words(), ["Public", "Private"]);
    assert!(!off.file(&place).exists(), "sync was off before it wrote");

    let keyring = Refusing::default();
    let path = place.0.join("refused.json");
    let entry = json!({"kind": "realtime", "id": "home", "name": "Home", "active": true,
        "address": "ws://127.0.0.1:8012", "model": "m", "api_key": "old"});
    let config = json!({"stt": {"words_folder": place.shared(), "entries": [entry]}});
    std::fs::write(&path, config.to_string()).unwrap();
    let items = keyring.clone();
    let store = Store::new(
        Some(path),
        Keyring::new(move || Ok(Box::new(items.clone()))),
    );
    let (one, _shown) = Computer::start_with(store.unwrap());
    let _ = keyring.computer.set(one.clone());
    one.set_words(&["Public"]);
    let refused = one.save_while(
        |form| {
            form["stt"]["entries"][0]["api_key"] = json!("");
            form["stt"]["phrases"] = json!(["Public", "Refused"]);
        },
        || (),
    );
    assert!(refused.unwrap_err().contains("the item is in use"));
    let pass = keyring.pass.lock().unwrap().take().unwrap();
    assert_eq!(pass.join().unwrap(), Vec::<String>::new());
    let (two, _shown) = Computer::start(&place, "two");
    for computer in [&two, &one] {
        computer.read();
        assert_eq!(computer.words(), ["Public"]);
    }
}

#[test]
fn a_file_that_cannot_be_used_is_named_and_its_last_good_copy_stays() {
    let place = Place::new("skipped");
    let (one, _shown) = Computer::start(&place, "one");
    let (two, _shown) = Computer::start(&place, "two");
    one.set_words(&["Thalvi"]);
    one.read();
    two.read();
    let good = std::fs::read_to_string(one.file(&place)).unwrap();
    let copy = place.shared().join("thalvi-words-conflict copy.json");
    std::fs::write(copy, "not ours").unwrap();
    for (text, reason) in [
        (&good[..good.len() / 2], "incomplete or damaged"),
        ("", "incomplete or damaged"),
        (r#"{"version": 9, "words": []}"#, "format version 9"),
    ] {
        std::fs::write(one.file(&place), text).unwrap();
        let skipped = two.read();
        assert_eq!(skipped.len(), 1, "{skipped:?}");
        let name = one.book().unwrap().file_name();
        assert!(
            skipped[0].contains(&name) && skipped[0].contains(reason),
            "{skipped:?}"
        );
        assert_eq!(two.words(), ["Thalvi"]);
        // Nor does the computer it belongs to replace it: a newer Thalvi there may have written it.
        for wanted in [Pass::Read, Pass::Write] {
            let own = one.pass(wanted);
            assert_eq!(own.len(), 1, "{own:?}");
            assert!(
                own[0].contains("This computer's file")
                    && own[0].contains(&name)
                    && own[0].contains(reason),
                "{own:?}"
            );
        }
        assert_eq!(std::fs::read_to_string(one.file(&place)).unwrap(), text);
    }
    std::fs::remove_file(one.file(&place)).unwrap();
    assert_eq!(one.pass(Pass::Write), Vec::<String>::new());
    assert_eq!(std::fs::read_to_string(one.file(&place)).unwrap(), good);
}

#[tokio::test]
async fn a_missing_folder_is_named_and_the_next_read_catches_up_both_ways() {
    let place = Place::new("missing");
    let (one, _shown) = Computer::start(&place, "one");
    let (two, mut shown) = Computer::start(&place, "two");
    let (ask, asked) = mpsc::unbounded_channel();
    let running = tokio::spawn(drive(asked, two.clone()));
    let broken = Book::new().unwrap().file_name();
    std::fs::write(place.shared().join(&broken), "{").unwrap();
    ask.send(Pass::Read).unwrap();
    assert!(shown.recv().await.unwrap()[0].contains(&broken));

    std::fs::remove_file(place.shared().join(&broken)).unwrap();
    one.set_words(&["Thalvi"]);
    one.read();
    let away = place.0.join("away");
    std::fs::rename(place.shared(), &away).unwrap();
    two.set_words(&["Kubernetes"]);
    for wanted in [Pass::Write, Pass::Read] {
        ask.send(wanted).unwrap();
        let notes = shown.recv().await.unwrap();
        let folder = place.shared().display().to_string();
        assert_eq!(
            notes.len(),
            1,
            "nothing about files not seen now: {notes:?}"
        );
        assert!(
            notes[0].contains(&folder) && notes[0].contains("can't be used"),
            "{notes:?}"
        );
        assert!(!place.shared().exists(), "a missing folder is not made");
    }
    std::fs::rename(&away, place.shared()).unwrap();
    ask.send(Pass::Read).unwrap();
    assert_eq!(shown.recv().await.unwrap(), Vec::<String>::new());
    one.read();
    for computer in [&one, &two] {
        let mut words = computer.words();
        words.sort();
        assert_eq!(words, ["Kubernetes", "Thalvi"]);
    }

    // Off: the lists stay, and so do the files in the folder.
    two.save(|form| {
        form["stt"].as_object_mut().unwrap().remove("words_folder");
    });
    let kept = std::fs::read_to_string(two.file(&place)).unwrap();
    two.set_words(&["Thalvi"]);
    ask.send(Pass::Read).unwrap();
    assert_eq!(shown.recv().await.unwrap(), Vec::<String>::new());
    assert_eq!(two.words(), ["Thalvi"]);
    assert_eq!(std::fs::read_to_string(two.file(&place)).unwrap(), kept);
    drop(ask);
    running.await.unwrap();
}

/// A computer whose folder holds every pass until the other end of the gate is gone.
#[derive(Clone)]
struct Stuck {
    folder: Arc<Mutex<Option<PathBuf>>>,
    gate: Arc<Mutex<Receiver<()>>>,
    shown: mpsc::UnboundedSender<Vec<String>>,
}

impl Local for Stuck {
    fn folder(&self) -> Option<PathBuf> {
        self.folder.lock().unwrap().clone()
    }

    fn copy(&self, _: &Path) -> Option<Book> {
        let _ = self.gate.lock().unwrap().recv();
        None
    }

    fn merge(&self, _: &Path, _: Vec<Book>) -> Result<(), String> {
        Ok(())
    }

    fn show(&self, notes: Vec<String>) {
        let _ = self.shown.send(notes);
    }
}

#[tokio::test(start_paused = true)]
async fn a_folder_that_does_not_answer_is_named_and_another_choice_does_not_wait_for_it() {
    let (open, gate) = std::sync::mpsc::channel();
    let (shown, mut notes) = mpsc::unbounded_channel();
    let folder = Arc::new(Mutex::new(Some(PathBuf::from("/asleep"))));
    let local = Stuck {
        folder: Arc::clone(&folder),
        gate: Arc::new(Mutex::new(gate)),
        shown,
    };
    let (ask, asked) = mpsc::unbounded_channel();
    let running = tokio::spawn(drive(asked, local));
    ask.send(Pass::Read).unwrap();
    let said = notes.recv().await.unwrap();
    assert!(
        said[0].contains("/asleep") && said[0].contains("does not answer"),
        "{said:?}"
    );

    // Turned off while the folder still holds the pass.
    *folder.lock().unwrap() = None;
    ask.send(Pass::Read).unwrap();
    assert_eq!(notes.recv().await.unwrap(), Vec::<String>::new());
    drop(open);
    drop(ask);
    running.await.unwrap();
}
