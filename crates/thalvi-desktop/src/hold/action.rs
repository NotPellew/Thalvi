//! Actions a key can start and the combinations that can finish them.

use serde::{Deserialize, Serialize};

use super::{KeyBind, KeyMode, KeyName};

/// What a key starts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    /// The dictation action: the words are pasted as dictated.
    #[default]
    Dictate,
    /// The writing action: the words are written out as proper text, then pasted.
    Write,
    /// Copy the held recording as a WAV file for manual paste.
    Audio,
    /// Copy the WAV and request a paste into the same focused T3 window.
    #[serde(rename = "t3_audio")]
    T3Audio,
}

impl Action {
    /// Actions offered in Settings.
    pub const ALL: [Self; 4] = [Self::Dictate, Self::Write, Self::Audio, Self::T3Audio];

    /// The name the config file and the metrics use.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Dictate => "dictate",
            Self::Write => "write",
            Self::Audio => "audio",
            Self::T3Audio => "t3_audio",
        }
    }

    /// The name Settings shows.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Dictate => "Dictate",
            Self::Write => "Write",
            Self::Audio => "Copy audio",
            Self::T3Audio => "Paste audio in T3",
        }
    }
}

/// Why key rows cannot be used, in the words Settings shows: each key only once, and each action
/// with a row that can start it and one that can end it.
pub(crate) fn validate_keys(keys: &[KeyBind]) -> Result<(), String> {
    let mut known: Vec<&KeyName> = Vec::new();
    for bind in keys {
        if known.contains(&&bind.key) {
            return Err(format!(
                "The key {} is bound more than once. Give each keybind its own key.",
                bind.key
            ));
        }
        if matches!(bind.action, Action::Audio | Action::T3Audio) && bind.mode != KeyMode::Hold {
            return Err(format!(
                "{} requires Hold mode. Release the key to copy the recording.",
                bind.action.label()
            ));
        }
        known.push(&bind.key);
    }
    for action in Action::ALL {
        let rows: Vec<&KeyBind> = keys.iter().filter(|bind| bind.action == action).collect();
        if rows.is_empty() {
            continue;
        }
        if !rows.iter().any(|bind| bind.mode.starts()) {
            return Err(format!(
                "The {} keys can end a capture but none can start one. Give a row Hold or Toggle mode, or add a Start key.",
                action.label()
            ));
        }
        if !rows.iter().any(|bind| bind.mode.ends()) {
            return Err(format!(
                "The {} keys can start a capture but none can end it. Give a row Hold or Toggle mode, or add a Stop key.",
                action.label()
            ));
        }
    }
    Ok(())
}
