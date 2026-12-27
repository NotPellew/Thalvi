//! The word list, replacements and app names as records that several computers can edit and merge.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{ConfigError, DesktopConfig, RawDesktopConfig, build, desktop_defaults};
use crate::host::App;
use crate::phrases::{MAX_PHRASES, WordList, WordListError};
use crate::replacements::{
    FileReplacement, MAX_REPLACEMENTS, Replacement, ReplacementError, Replacements, same_app,
};

/// The format version this Thalvi reads and writes.
const VERSION: u64 = 1;

/// Why a copy of the records, or an edit of them, was refused. Messages are shown to the user as written.
#[derive(Debug, thiserror::Error)]
pub enum BookError {
    #[error("it is incomplete or damaged ({0})")]
    Invalid(#[from] serde_json::Error),
    #[error("it has format version {0}, and this Thalvi reads version {VERSION}; update Thalvi")]
    Version(u64),
    #[error("this system gave no random number for a new entry ({0})")]
    Random(#[from] getrandom::Error),
    /// The app of the two may be spelled in different case.
    #[error("{}", ReplacementError::Duplicate)]
    Duplicate,
}

/// Why one record was refused.
#[derive(Debug, thiserror::Error)]
enum RecordError {
    #[error("an ID must be 32 lowercase hex digits")]
    Id,
    #[error("a record misses a field of its kind or has one of another kind")]
    Fields,
    #[error("an app name must not be blank")]
    BlankApp,
    #[error(transparent)]
    Word(#[from] WordListError),
    #[error(transparent)]
    Replacement(#[from] ReplacementError),
}

/// A random ID that never changes, of a record or of a computer's copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
struct Id(u128);

impl Id {
    fn random() -> Result<Self, BookError> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes)?;
        Ok(Self(u128::from_ne_bytes(bytes)))
    }
}

impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:032x}", self.0)
    }
}

impl From<Id> for String {
    fn from(id: Id) -> Self {
        id.to_string()
    }
}

impl TryFrom<String> for Id {
    type Error = RecordError;

    fn try_from(text: String) -> Result<Self, RecordError> {
        let digits = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
        if text.len() != 32 || !text.bytes().all(digits) {
            return Err(RecordError::Id);
        }
        u128::from_str_radix(&text, 16)
            .map(Self)
            .map_err(|_| RecordError::Id)
    }
}

/// What a record holds.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry {
    Word(String),
    Replacement(Replacement),
    AppName { app: String, name: AppName },
}

/// How one desktop names an app's windows.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum AppName {
    Class(String),
    Executable(String),
}

/// What an entry is about. Of two live records about the same thing, only the newest is used.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Thing {
    Word(String),
    Replacement { heard: String, app: Option<String> },
    AppName { app: String, name: AppName },
}

impl Entry {
    fn thing(&self) -> Thing {
        match self {
            Self::Word(word) => Thing::Word(word.clone()),
            Self::Replacement(rule) => Thing::Replacement {
                heard: rule.folded.clone(),
                app: rule.app.as_deref().map(str::to_lowercase),
            },
            Self::AppName { app, name } => Thing::AppName {
                app: app.to_lowercase(),
                name: match name {
                    AppName::Class(class) => AppName::Class(class.to_lowercase()),
                    AppName::Executable(file) => AppName::Executable(file.to_lowercase()),
                },
            },
        }
    }

    /// The names `apps` gives its apps, one entry each.
    fn names_of(apps: &BTreeMap<String, App>) -> impl Iterator<Item = Self> {
        apps.iter().flat_map(|(app, names)| {
            let classes = names.classes.iter().cloned().map(AppName::Class);
            let executables = names.executables.iter().cloned().map(AppName::Executable);
            classes.chain(executables).map(|name| Self::AppName {
                app: app.clone(),
                name,
            })
        })
    }
}

/// One entry with its history: when it was made and last changed, and whether it was deleted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "FileRecord", into = "FileRecord")]
struct Record {
    id: Id,
    created: u64,
    changed: u64,
    deleted: bool,
    entry: Entry,
}

impl Record {
    /// Stamps a change made at `now`, later than the one before even when the clock is behind.
    fn touch(&mut self, now: u64) {
        self.changed = now.max(self.changed.saturating_add(1));
    }

    /// Whether this version of a record replaces `other`. Without the time to tell, the greater
    /// compact JSON with sorted keys wins, on every computer.
    fn replaces(&self, other: &Self) -> bool {
        // A JSON object keeps its keys sorted here.
        let json = |record: &Self| {
            serde_json::to_value(record)
                .map(|json| json.to_string())
                .ok()
        };
        match self.changed.cmp(&other.changed) {
            std::cmp::Ordering::Equal => json(self) > json(other),
            order => order.is_gt(),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Kind {
    Word,
    Replacement,
    AppName,
}

/// A record as its file spells it: each kind has its own fields.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileRecord {
    id: Id,
    created: u64,
    changed: u64,
    deleted: bool,
    kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    word: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    heard: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    written: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    executable: Option<String>,
}

impl From<Record> for FileRecord {
    fn from(record: Record) -> Self {
        let mut file = Self {
            id: record.id,
            created: record.created,
            changed: record.changed,
            deleted: record.deleted,
            kind: Kind::Word,
            word: None,
            heard: None,
            written: None,
            app: None,
            class: None,
            executable: None,
        };
        match record.entry {
            Entry::Word(word) => file.word = Some(word),
            Entry::Replacement(rule) => {
                file.kind = Kind::Replacement;
                file.heard = Some(rule.heard);
                file.written = Some(rule.written);
                file.app = rule.app;
            }
            Entry::AppName { app, name } => {
                file.kind = Kind::AppName;
                file.app = Some(app);
                match name {
                    AppName::Class(class) => file.class = Some(class),
                    AppName::Executable(executable) => file.executable = Some(executable),
                }
            }
        }
        file
    }
}

impl TryFrom<FileRecord> for Record {
    type Error = RecordError;

    fn try_from(file: FileRecord) -> Result<Self, RecordError> {
        let app = file.app;
        if app.as_deref().is_some_and(|app| app.trim().is_empty()) {
            return Err(RecordError::BlankApp);
        }
        let name = match (file.class, file.executable) {
            (Some(class), None) => Some(AppName::Class(class)),
            (None, Some(executable)) => Some(AppName::Executable(executable)),
            (None, None) => None,
            (Some(_), Some(_)) => return Err(RecordError::Fields),
        };
        let entry = match (file.kind, file.word, file.heard, file.written, app, name) {
            (Kind::Word, Some(word), None, None, None, None) => {
                if WordList::new(vec![word.clone()])?.phrases() != [word.as_str()] {
                    return Err(WordListError::Length.into());
                }
                Entry::Word(word)
            }
            (Kind::Replacement, None, Some(heard), Some(written), app, None) => {
                Entry::Replacement(Replacement::try_from(FileReplacement {
                    heard,
                    written,
                    app,
                })?)
            }
            (Kind::AppName, None, None, None, Some(app), Some(name)) => {
                let (AppName::Class(text) | AppName::Executable(text)) = &name;
                if text.trim().is_empty() {
                    return Err(RecordError::BlankApp);
                }
                Entry::AppName { app, name }
            }
            _ => return Err(RecordError::Fields),
        };
        Ok(Self {
            id: file.id,
            created: file.created,
            changed: file.changed,
            deleted: file.deleted,
            entry,
        })
    }
}

/// One computer's full copy of the records. `words.json` and its file in the sync folder hold it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Book {
    device: Id,
    records: BTreeMap<Id, Record>,
}

/// A copy as its file spells it.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileBook {
    version: u64,
    device: Id,
    records: Vec<Record>,
}

impl Book {
    /// An empty copy for a computer that has none.
    ///
    /// # Errors
    /// Fails when the system gives no random number for its ID.
    pub fn new() -> Result<Self, BookError> {
        Ok(Self {
            device: Id::random()?,
            records: BTreeMap::new(),
        })
    }

    /// Reads a copy, whole or not at all.
    ///
    /// # Errors
    /// Fails for an unknown format version, and for a file that is cut off or invalid anywhere.
    pub fn parse(json: &[u8]) -> Result<Self, BookError> {
        /// A later version may hold fields this one does not know, so its number is read first.
        #[derive(Deserialize)]
        struct Head {
            version: u64,
        }
        let Head { version } = serde_json::from_slice(json)?;
        if version != VERSION {
            return Err(BookError::Version(version));
        }
        let file: FileBook = serde_json::from_slice(json)?;
        let mut book = Self {
            device: file.device,
            records: BTreeMap::new(),
        };
        for record in file.records {
            book.take(record);
        }
        Ok(book)
    }

    /// The copy as its file holds it.
    ///
    /// # Errors
    /// Fails when the records cannot be written as JSON.
    pub fn to_json(&self) -> Result<String, BookError> {
        let mut records: Vec<Record> = self.records.values().cloned().collect();
        records.sort_by_key(|record| (record.created, record.id));
        Ok(serde_json::to_string_pretty(&FileBook {
            version: VERSION,
            device: self.device,
            records,
        })?)
    }

    /// The name of this computer's file in the sync folder.
    #[must_use]
    pub fn file_name(&self) -> String {
        format!("{FILE_START}{}{FILE_END}", self.device)
    }

    /// Whether `name` is that of a computer's file in the sync folder. The copies a sync tool
    /// makes of a file are not.
    #[must_use]
    pub fn is_file_name(name: &str) -> bool {
        name.strip_prefix(FILE_START)
            .and_then(|rest| rest.strip_suffix(FILE_END))
            .is_some_and(|device| Id::try_from(device.to_owned()).is_ok())
    }

    /// Keeps the newest version of every record in `copies`. Which copies are read together, and in
    /// what order, makes no difference.
    pub fn merge(&mut self, copies: impl IntoIterator<Item = Self>) {
        for record in copies
            .into_iter()
            .flat_map(|copy| copy.records.into_values())
        {
            self.take(record);
        }
    }

    fn take(&mut self, record: Record) {
        match self.records.get_mut(&record.id) {
            Some(known) if record.replaces(known) => *known = record,
            Some(_) => {}
            None => {
                self.records.insert(record.id, record);
            }
        }
    }

    /// Adds the lists `config` holds, and the names of the apps they use, and removes nothing.
    ///
    /// # Errors
    /// Fails when the system gives no random number for a new record.
    pub fn import(&mut self, config: &DesktopConfig, now: u64) -> Result<(), BookError> {
        self.put(listed(config), now)?;
        self.add_app_names(&config.apps, now)
    }

    /// Whether every entry of the lists in `config` is in use, which one of two for the same thing
    /// is not.
    #[must_use]
    pub fn holds(&self, config: &DesktopConfig) -> bool {
        let live: BTreeMap<Thing, &Entry> = self
            .live()
            .into_iter()
            .map(|record| (record.entry.thing(), &record.entry))
            .collect();
        listed(config).all(|entry| live.get(&entry.thing()) == Some(&&entry))
    }

    /// Takes over what a save changed from `before` to `after`: only entries that differ get a new
    /// time, and entries over a list's limit, which `before` could not show, stay.
    ///
    /// # Errors
    /// Fails when two replacements in `after` are for the same phrase and app, and when the system
    /// gives no random number for a new record.
    pub fn edit(
        &mut self,
        before: &DesktopConfig,
        after: &DesktopConfig,
        now: u64,
    ) -> Result<(), BookError> {
        let wanted: BTreeSet<Thing> = listed(after).map(|entry| entry.thing()).collect();
        let shown: Vec<Thing> = listed(before).map(|entry| entry.thing()).collect();
        let named = |config: &DesktopConfig| -> BTreeMap<Thing, Entry> {
            Entry::names_of(&config.apps)
                .map(|name| (name.thing(), name))
                .collect()
        };
        let (old_names, mut new_names) = (named(before), named(after));
        let gone = shown.iter().filter(|thing| !wanted.contains(thing));
        let dropped = old_names
            .keys()
            .filter(|name| !new_names.contains_key(name));
        self.delete(&gone.chain(dropped).cloned().collect(), now);

        self.put(listed(after), now)?;
        if !self.holds(after) {
            return Err(BookError::Duplicate);
        }
        // The user just gave the app these names, or just chose the app for a replacement.
        let chosen: BTreeSet<String> = listed(after)
            .filter(|entry| !shown.contains(&entry.thing()))
            .filter_map(|entry| match entry.thing() {
                Thing::Replacement { app, .. } => app,
                Thing::Word(_) | Thing::AppName { .. } => None,
            })
            .collect();
        let used = self.used_apps();
        new_names.retain(|thing, _| {
            matches!(thing, Thing::AppName { app, .. } if used.contains(app)
                && (chosen.contains(app) || !old_names.contains_key(thing)))
        });
        self.put(new_names.into_values(), now)?;
        self.add_app_names(&after.apps, now)
    }

    /// Records the names this computer's `apps` give the apps that replacements use. A name that
    /// was deleted, here or elsewhere, does not come back.
    ///
    /// # Errors
    /// Fails when the system gives no random number for a new record.
    pub fn add_app_names(
        &mut self,
        apps: &BTreeMap<String, App>,
        now: u64,
    ) -> Result<(), BookError> {
        let used = self.used_apps();
        let known: BTreeSet<Thing> = self
            .records
            .values()
            .map(|record| record.entry.thing())
            .collect();
        let new = Entry::names_of(apps).filter(|name| {
            let thing = name.thing();
            matches!(&thing, Thing::AppName { app, .. } if used.contains(app))
                && !known.contains(&thing)
        });
        self.put(new, now)
    }

    /// The apps live replacements are limited to, in lower case.
    fn used_apps(&self) -> BTreeSet<String> {
        self.live()
            .iter()
            .filter_map(|record| match &record.entry {
                Entry::Replacement(rule) => rule.app.as_deref().map(str::to_lowercase),
                Entry::Word(_) | Entry::AppName { .. } => None,
            })
            .collect()
    }

    fn delete(&mut self, things: &BTreeSet<Thing>, now: u64) {
        for record in self.records.values_mut() {
            if !record.deleted && things.contains(&record.entry.thing()) {
                record.deleted = true;
                record.touch(now);
            }
        }
    }

    /// Makes each entry the live record for its thing. New ones are a millisecond apart, because
    /// the time they were made is what keeps them in order.
    fn put(&mut self, entries: impl Iterator<Item = Entry>, now: u64) -> Result<(), BookError> {
        let mut live: BTreeMap<Thing, Id> = self
            .live()
            .iter()
            .map(|record| (record.entry.thing(), record.id))
            .collect();
        let mut created = now;
        for entry in entries {
            let known = live
                .get(&entry.thing())
                .and_then(|id| self.records.get_mut(id));
            if let Some(record) = known {
                if record.entry != entry {
                    record.entry = entry;
                    record.touch(now);
                }
                continue;
            }
            let id = Id::random()?;
            live.insert(entry.thing(), id);
            self.records.insert(
                id,
                Record {
                    id,
                    created,
                    changed: created,
                    deleted: false,
                    entry,
                },
            );
            created = created.saturating_add(1);
        }
        Ok(())
    }

    /// The records in use, oldest first: the newest live one for each thing. The others stay as
    /// they are, because a deletion written for them would look like the user's.
    fn live(&self) -> Vec<&Record> {
        let mut newest: BTreeMap<Thing, &Record> = BTreeMap::new();
        for record in self.records.values().filter(|record| !record.deleted) {
            let known = newest.entry(record.entry.thing()).or_insert(record);
            *known = std::cmp::max_by_key(*known, record, |record| (record.changed, record.id));
        }
        let mut live: Vec<&Record> = newest.into_values().collect();
        live.sort_by_key(|record| (record.created, record.id));
        live
    }

    /// Puts the lists into `config`, each up to its limit, with the app names its own `apps` lack.
    pub fn show_in(&self, config: &mut DesktopConfig) {
        let live = self.live();
        config.stt.phrases =
            WordList::first(live.iter().filter_map(|record| match &record.entry {
                Entry::Word(word) => Some(word.clone()),
                Entry::Replacement(_) | Entry::AppName { .. } => None,
            }));
        config.stt.replacements =
            Replacements::first(live.iter().filter_map(|record| match &record.entry {
                Entry::Replacement(rule) => Some(rule.clone()),
                Entry::Word(_) | Entry::AppName { .. } => None,
            }));
        config.stt.app_names = app_names(&live, &config.apps);
    }

    /// How many entries a list's limit keeps out of use, as Settings says it; `None` without any.
    #[must_use]
    pub fn over_limit(&self) -> Option<String> {
        let live = self.live();
        let over = |limit: usize, counts: fn(&Entry) -> bool| {
            let used = live.iter().filter(|record| counts(&record.entry));
            used.count().saturating_sub(limit)
        };
        let words = over(MAX_PHRASES, |entry| matches!(entry, Entry::Word(_)));
        let replacements = over(MAX_REPLACEMENTS, |entry| {
            matches!(entry, Entry::Replacement(_))
        });
        (words + replacements > 0).then(|| {
            format!(
                "Not in use: {words} from the word list, which uses its oldest {MAX_PHRASES}, and {replacements} from the replacements, which use their oldest {MAX_REPLACEMENTS}. Remove others to use them."
            )
        })
    }
}

/// The names in `live` that `apps` lack. An app only replacements know is there without names.
fn app_names(live: &[&Record], apps: &BTreeMap<String, App>) -> BTreeMap<String, App> {
    let own: BTreeSet<Thing> = Entry::names_of(apps).map(|name| name.thing()).collect();
    let mut names: BTreeMap<String, (String, App)> = BTreeMap::new();
    for record in live {
        let (app, name) = match &record.entry {
            Entry::AppName { app, name } if !own.contains(&record.entry.thing()) => {
                (app, Some(name))
            }
            Entry::Replacement(Replacement { app: Some(app), .. })
                if !apps.keys().any(|known| same_app(known, app)) =>
            {
                (app, None)
            }
            Entry::Word(_) | Entry::Replacement(_) | Entry::AppName { .. } => continue,
        };
        let (_, known) = names
            .entry(app.to_lowercase())
            .or_insert_with(|| (app.clone(), App::default()));
        match name {
            Some(AppName::Class(class)) => known.classes.push(class.clone()),
            Some(AppName::Executable(file)) => known.executables.push(file.clone()),
            None => {}
        }
    }
    names.into_values().collect()
}
const FILE_START: &str = "thalvi-words-";
const FILE_END: &str = ".json";

/// The entries of the word list and the replacements in `config`.
fn listed(config: &DesktopConfig) -> impl Iterator<Item = Entry> {
    let words = config.stt.phrases.phrases().iter().cloned();
    let replacements = config.stt.replacements.rules().iter().cloned();
    words
        .map(Entry::Word)
        .chain(replacements.map(Entry::Replacement))
}

/// The folder the records are synced through, as a full path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "PathBuf")]
pub struct WordsFolder(PathBuf);

impl WordsFolder {
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl TryFrom<PathBuf> for WordsFolder {
    type Error = &'static str;

    fn try_from(path: PathBuf) -> Result<Self, Self::Error> {
        if path.is_absolute() {
            Ok(Self(path))
        } else {
            Err("stt.words_folder must be a full path.")
        }
    }
}

impl DesktopConfig {
    /// Validates config `json` as `from_json_str` does, on a computer whose records hold
    /// `app_names` besides its own apps: replacements may use those too.
    ///
    /// # Errors
    /// Fails when a setting is unknown or out of range.
    pub fn from_form(json: &str, app_names: &BTreeMap<String, App>) -> Result<Self, ConfigError> {
        let raw: RawDesktopConfig = serde_json::from_str(json)?;
        let checked = build(raw, &desktop_defaults()).and_then(|mut config| {
            config.stt.app_names = app_names.clone();
            config
                .stt
                .replacements
                .validate_apps(&config.known_apps())?;
            Ok(config)
        });
        checked.map_err(|reason| ConfigError::Invalid(serde::de::Error::custom(reason)))
    }

    /// The apps replacements can be limited to: this computer's own, each with the names other
    /// computers have for it, and those only other computers have.
    #[must_use]
    pub fn known_apps(&self) -> BTreeMap<String, App> {
        let mut apps = self.apps.clone();
        for (name, names) in &self.stt.app_names {
            if !apps.keys().any(|known| same_app(known, name)) {
                apps.insert(name.clone(), names.clone());
                continue;
            }
            for (_, app) in apps.iter_mut().filter(|(known, _)| same_app(known, name)) {
                app.classes.extend_from_slice(&names.classes);
                app.executables.extend_from_slice(&names.executables);
            }
        }
        apps
    }
}

#[cfg(test)]
mod tests;
