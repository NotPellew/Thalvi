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
    /// Record while held, then copy the WAV and paste it where [`AudioConfig`](crate::delivery::AudioConfig) allows.
    Audio,
    /// Paste the last dictation again into the window in front on the key's release, or pick one of
    /// the recent ones first by holding it.
    #[serde(rename = "paste_last")]
    PasteLast,
}

impl Action {
    /// Actions offered in Settings.
    pub const ALL: [Self; 4] = [Self::Dictate, Self::Write, Self::Audio, Self::PasteLast];

    /// The name the config file and the metrics use.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Dictate => "dictate",
            Self::Write => "write",
            Self::Audio => "audio",
            Self::PasteLast => "paste_last",
        }
    }

    /// The name Settings shows.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Dictate => "Dictate",
            Self::Write => "Write",
            Self::Audio => "Record audio",
            Self::PasteLast => "Paste last dictation",
        }
    }
}

/// Why key rows cannot be used, in the words Settings shows: each key only once, and each capturing
/// action with a row that can start it and one that can end it.
pub(crate) fn validate_keys(keys: &[KeyBind]) -> Result<(), String> {
    let mut known: Vec<&KeyName> = Vec::new();
    for bind in keys {
        if known.contains(&&bind.key) {
            return Err(format!(
                "The key {} is bound more than once. Give each keybind its own key.",
                bind.key
            ));
        }
        if bind.action == Action::Audio && bind.mode != KeyMode::Hold {
            return Err(format!(
                "{} requires Hold mode. Release the key to paste the recording.",
                bind.action.label()
            ));
        }
        if bind.action == Action::PasteLast && bind.mode != KeyMode::Start {
            return Err(format!(
                "{} requires Start mode. A tap pastes; holding the key lists recent dictations.",
                bind.action.label()
            ));
        }
        // Enter pastes from the list while the key is still down, so a held modifier would join Ctrl+V.
        if bind.action == Action::PasteLast
            && (!bind.key.modifiers().is_empty() || bind.key.is_altgr())
        {
            return Err(format!(
                "{} needs a key without a modifier, such as F8: a held modifier would reach the paste.",
                bind.action.label()
            ));
        }
        known.push(&bind.key);
    }
    for action in [Action::Dictate, Action::Write, Action::Audio] {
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
