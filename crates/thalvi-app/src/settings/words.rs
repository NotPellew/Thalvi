//! Keeps the word list and replacements in `words.json`, and moves them there from the config file.

use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use thalvi_desktop::config::words::Book;
use thalvi_desktop::config::{DesktopConfig, duplicate_field};
use thalvi_desktop::host::Desktop;
use thalvi_desktop::phrases::WordList;
use thalvi_desktop::replacements::Replacements;

use super::{Store, write_atomically};

/// The milliseconds since 1970, or 0 with a clock before that.
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| u64::try_from(since.as_millis()).ok())
        .unwrap_or_default()
}

/// Where the word list and replacements are kept.
#[derive(Clone, Debug)]
pub(super) enum Words {
    /// In the config file, because they could not move. The records its words file holds already,
    /// if it can be read, may lack them.
    InConfig(Option<Book>),
    /// In the words file.
    InFile(Book),
}

impl Default for Words {
    fn default() -> Self {
        Self::InConfig(None)
    }
}

impl Words {
    fn book(&self) -> Option<&Book> {
        match self {
            Self::InConfig(book) => book.as_ref(),
            Self::InFile(book) => Some(book),
        }
    }
}

impl Store {
    /// This computer's own copy of the records: `words.json` for `desktop.json`, `X.words.json` for
    /// any other `X.json`, and `X.words` for any other `X`, so that configs in one folder share
    /// neither words nor a device ID.
    fn words_path(&self) -> PathBuf {
        let is = |name: Option<&OsStr>, wanted: &str| {
            name.is_some_and(|name| {
                name == wanted
                    || Desktop::FILE_NAMES_IGNORE_CASE && name.eq_ignore_ascii_case(wanted)
            })
        };
        if is(self.path.file_name(), "desktop.json") {
            self.path.with_file_name("words.json")
        } else if is(self.path.extension(), "json") {
            self.path.with_extension("words.json")
        } else {
            let mut path = self.path.clone().into_os_string();
            path.push(".words");
            path.into()
        }
    }

    pub(super) fn held(&self) -> MutexGuard<'_, Words> {
        self.words.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// This computer's records; `None` while the config file still holds the lists.
    pub fn words(&self) -> Option<Book> {
        match &*self.held() {
            Words::InConfig(_) => None,
            Words::InFile(book) => Some(book.clone()),
        }
    }

    /// Reads `words.json` into `config`, after moving there the lists the config file still holds.
    /// `write` is `write_atomically` outside tests.
    ///
    /// # Errors
    /// Why the records can't be used. Lists in the config file then stay there, unchanged.
    pub(super) fn open_words(
        &self,
        config: &mut DesktopConfig,
        write: impl Fn(&Path, &str) -> io::Result<()>,
    ) -> Result<(), String> {
        let path = self.words_path();
        let mut moved = Vec::new();
        if !config.stt.phrases.is_empty() {
            moved.push("phrases");
        }
        if !config.stt.replacements.is_empty() {
            moved.push("replacements");
        }
        let in_config = !moved.is_empty();
        let unusable = |reason: String| {
            let lists = if in_config {
                format!(
                    "The word list and replacements stay in {}",
                    self.path.display()
                )
            } else {
                "The words and replacements in that file are not in use".to_owned()
            };
            format!(
                "Thalvi can't use {}: {reason}. {lists} and are not synced.",
                path.display()
            )
        };
        let saved = match std::fs::read(&path) {
            Ok(json) => Some(Book::parse(&json).map_err(|error| unusable(error.to_string()))?),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(unusable(error.to_string())),
        };
        *self.held() = Words::InConfig(saved.clone());
        let mut book = match &saved {
            Some(book) => book.clone(),
            None => Book::new().map_err(|error| unusable(error.to_string()))?,
        };
        book.import(config, now())
            .map_err(|error| unusable(error.to_string()))?;
        if !book.holds(config) {
            return Err(unusable(
                "two replacements for one phrase name the same app in different case".to_owned(),
            ));
        }
        if saved.as_ref() != Some(&book) {
            self.write_words(&book, &write).map_err(unusable)?;
        }
        // Lists that stayed there would come back at the next start, also entries deleted since.
        if in_config && let Err(reason) = self.drop_lists(&moved) {
            match &saved {
                Some(before) => self.write_words(before, &write),
                None => std::fs::remove_file(&path).map_err(|error| error.to_string()),
            }
            .map_err(unusable)?;
            return Err(unusable(format!(
                "{} could not be changed: {reason}",
                self.path.display()
            )));
        }
        book.show_in(config);
        *self.held() = Words::InFile(book);
        Ok(())
    }

    /// Takes the `moved` lists out of the config file and leaves everything else in it as it is.
    fn drop_lists(&self, moved: &[&str]) -> Result<(), String> {
        let text = std::fs::read_to_string(&self.path).map_err(|error| error.to_string())?;
        // Writing the JSON back would drop one of the two values, which the loader did not use.
        if let Some(field) = duplicate_field(&text) {
            return Err(format!("it has the field “{field}” twice"));
        }
        let mut file: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
        if let Some(stt) = file.get_mut("stt").and_then(Value::as_object_mut) {
            for list in moved {
                stt.remove(*list);
            }
        }
        let json = serde_json::to_string_pretty(&file).map_err(|error| error.to_string())?;
        write_atomically(&self.path, &json).map_err(|error| error.to_string())
    }

    /// Replaces `words.json` with `book` once the new file is on disk and reads back equal.
    pub(super) fn write_words(
        &self,
        book: &Book,
        write: impl Fn(&Path, &str) -> io::Result<()>,
    ) -> Result<(), String> {
        let json = book.to_json().map_err(|error| error.to_string())?;
        let path = self.words_path();
        let mut new = path.clone().into_os_string();
        new.push(".new");
        let new = PathBuf::from(new);
        let written = write(&new, &json)
            .and_then(|()| OpenOptions::new().write(true).open(&new)?.sync_all())
            .and_then(|()| std::fs::read(&new))
            .map_err(|error| error.to_string())
            .and_then(|json| match Book::parse(&json) {
                Ok(kept) if kept == *book => Ok(()),
                Ok(_) => Err("the new file did not read back as it was written".to_owned()),
                Err(error) => Err(format!("the new file did not read back: {error}")),
            })
            .and_then(|()| std::fs::rename(&new, path).map_err(|error| error.to_string()));
        if written.is_err() {
            let _ = std::fs::remove_file(&new);
        }
        written
    }

    /// The words after a save that changes `current` to `config`, whose lists become what the
    /// records show. A save that changes lists still in the config file also moves them: the next
    /// start would add an entry deleted from them again, out of the records found beside them.
    pub(super) fn edit_words(
        &self,
        current: &DesktopConfig,
        config: &mut DesktopConfig,
    ) -> Result<Words, String> {
        let held = self.held().clone();
        let same = current.stt.phrases == config.stt.phrases
            && current.stt.replacements == config.stt.replacements;
        let mut book = match held {
            Words::InFile(book) => book,
            Words::InConfig(Some(book)) if !same => book,
            Words::InConfig(_) => return Ok(held),
        };
        book.edit(current, config, now())
            .map_err(|error| error.to_string())?;
        book.show_in(config);
        Ok(Words::InFile(book))
    }

    /// Replaces the config file with `config` and `words.json` with the records of `words`, or
    /// neither.
    ///
    /// # Errors
    /// Why a file could not be written.
    pub(super) fn write_with(&self, config: &DesktopConfig, words: &Words) -> Result<(), String> {
        let mut held = self.held();
        let changed = words.book().filter(|book| held.book() != Some(book));
        if let Some(book) = changed {
            self.save_words(book)?;
        }
        let mut file = config.clone();
        if matches!(words, Words::InFile(_)) {
            file.stt.phrases = WordList::default();
            file.stt.replacements = Replacements::default();
        }
        if let Err(reason) = self.write(&file) {
            if let Some(before) = held.book().filter(|_| changed.is_some()) {
                self.save_words(before)?;
            }
            return Err(reason);
        }
        *held = words.clone();
        Ok(())
    }

    fn save_words(&self, book: &Book) -> Result<(), String> {
        self.write_words(book, write_atomically).map_err(|reason| {
            format!(
                "The word list and replacements could not be saved to {}: {reason}",
                self.words_path().display()
            )
        })
    }

    /// Merges other computers' `copies` into the records and adds this computer's names for the
    /// apps they use. Returns `current` with the lists that came out of it.
    ///
    /// # Errors
    /// Why `words.json` could not be written, in which case nothing changed.
    pub(crate) fn merge_words(
        &self,
        copies: Vec<Book>,
        current: &DesktopConfig,
    ) -> Result<DesktopConfig, String> {
        let mut config = current.clone();
        let mut held = self.held();
        let Words::InFile(known) = &mut *held else {
            return Ok(config);
        };
        let mut book = known.clone();
        book.merge(copies);
        book.add_app_names(&current.apps, now())
            .map_err(|error| error.to_string())?;
        if book != *known {
            self.save_words(&book)?;
            book.show_in(&mut config);
            *known = book;
        }
        Ok(config)
    }
}

/// `patch` with its lists rebuilt on those of `current`. The window sends a whole list, made from
/// the one it had `seen`, and entries merged in since then are not its to remove.
pub fn over_merged(mut patch: Value, seen: &Value, current: &DesktopConfig) -> Value {
    let stt = serde_json::to_value(&current.stt).unwrap_or_default();
    let items = |list: Option<&Value>| -> Vec<Value> {
        list.and_then(Value::as_array).cloned().unwrap_or_default()
    };
    for name in ["phrases", "replacements"] {
        let Some(list) = patch.get_mut("stt").and_then(|stt| stt.get_mut(name)) else {
            continue;
        };
        let (wanted, seen) = (items(Some(list)), items(seen.get(name)));
        let mut kept = items(stt.get(name));
        kept.retain(|entry| wanted.contains(entry) || !seen.contains(entry));
        for entry in wanted {
            if !seen.contains(&entry) && !kept.contains(&entry) {
                kept.push(entry);
            }
        }
        *list = Value::Array(kept);
    }
    patch
}

#[cfg(test)]
mod tests;
