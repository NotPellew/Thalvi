//! The speech-to-text part of the desktop configuration.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize, Serializer};

use super::words::WordsFolder;
use crate::entries::Entries;
use crate::host::App;
use crate::phrases::WordList;
use crate::replacements::Replacements;

/// Speech-to-text settings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SttConfig {
    /// The speech servers: the live one dictation uses.
    pub entries: Entries,
    /// Spellings recognition favours, on this computer and on a recognizer that boosts phrases.
    pub phrases: WordList,
    /// Corrections to the final dictation text.
    pub replacements: Replacements,
    /// App names from the records in `words.json` that `apps` lacks; never part of this file.
    pub app_names: BTreeMap<String, App>,
    /// The folder the word list and replacements are synced through; `None` keeps them here.
    pub words_folder: Option<WordsFolder>,
    /// Whether Thalvi learns from a cleanup of the text it pasted. Off by default, so the file
    /// keeps the switch only when it is on.
    pub learn_from_corrections: bool,
    /// How long the models may stay unused before their memory is freed; `None` keeps them.
    pub unload_after: Option<UnloadAfter>,
}

/// The idle times after which Settings offers to free the models' memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "serde_json::Value", into = "u8")]
pub enum UnloadAfter {
    FiveMinutes,
    FifteenMinutes,
    ThirtyMinutes,
    SixtyMinutes,
}

impl UnloadAfter {
    #[must_use]
    pub fn duration(self) -> Duration {
        Duration::from_mins(u8::from(self).into())
    }
}

impl From<UnloadAfter> for u8 {
    fn from(after: UnloadAfter) -> Self {
        match after {
            UnloadAfter::FiveMinutes => 5,
            UnloadAfter::FifteenMinutes => 15,
            UnloadAfter::ThirtyMinutes => 30,
            UnloadAfter::SixtyMinutes => 60,
        }
    }
}

impl TryFrom<serde_json::Value> for UnloadAfter {
    type Error = &'static str;

    fn try_from(minutes: serde_json::Value) -> Result<Self, Self::Error> {
        match minutes.as_u64() {
            Some(5) => Ok(Self::FiveMinutes),
            Some(15) => Ok(Self::FifteenMinutes),
            Some(30) => Ok(Self::ThirtyMinutes),
            Some(60) => Ok(Self::SixtyMinutes),
            _ => Err("stt.unload_after_minutes must be 5, 15, 30 or 60."),
        }
    }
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
            #[serde(skip_serializing_if = "Option::is_none")]
            words_folder: Option<&'a WordsFolder>,
            #[serde(skip_serializing_if = "Option::is_none")]
            unload_after_minutes: Option<UnloadAfter>,
        }
        FileStt {
            entries: &self.entries,
            phrases: &self.phrases,
            replacements: &self.replacements,
            learn_from_corrections: self.learn_from_corrections.then_some(true),
            words_folder: self.words_folder.as_ref(),
            unload_after_minutes: self.unload_after,
        }
        .serialize(serializer)
    }
}
