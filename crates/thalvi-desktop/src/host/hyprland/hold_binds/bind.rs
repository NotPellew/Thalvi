//! One bind as Thalvi writes it to Hyprland, and the ways to spell its key.

use super::Row;
use crate::hold::{KeyName, ListKey};

/// What the binds on Enter announce.
pub(super) const ENTER: &str = "thalvi-enter";

/// A key as Hyprland knows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Key {
    /// The XKB keycode: 8 above the evdev code, which for F1 to F12 is the scan code.
    pub(super) code: i64,
    pub(super) name: String,
}

impl From<&KeyName> for Key {
    fn from(key: &KeyName) -> Self {
        Self {
            code: i64::from(key.scan_code()) + 8,
            name: key.to_string(),
        }
    }
}

impl From<ListKey> for Key {
    fn from(key: ListKey) -> Self {
        let (code, name) = match key {
            ListKey::Up => (111, "Up"),
            ListKey::Down => (116, "Down"),
            ListKey::Enter => (36, "Return"),
            ListKey::Escape => (9, "Escape"),
        };
        Self {
            code,
            name: name.to_owned(),
        }
    }
}

/// Every way a bind can name `key`, in the order Thalvi prefers them. `unbind` removes all binds
/// with one spelling, so Thalvi takes one the user's binds do not use.
pub(super) fn spellings(key: &Key) -> [String; 3] {
    let lower = key.name.to_ascii_lowercase();
    [format!("code:{}", key.code), key.name.clone(), lower]
}

/// One bind Thalvi asks of Hyprland: a key that runs `arg` in `dispatcher`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Bind {
    pub(super) key: Key,
    /// Fires when the key goes up instead of down.
    pub(super) release: bool,
    /// Leaves the key to the focused app and fires whichever modifiers are held; any other bind
    /// takes the key and fires only without one.
    pub(super) passes: bool,
    /// The submap it works in; empty for the default one.
    pub(super) submap: &'static str,
    pub(super) dispatcher: &'static str,
    pub(super) arg: String,
}

impl Bind {
    /// A bind of the default submap that runs `command`.
    pub(super) fn exec(key: Key, release: bool, command: String) -> Self {
        Self {
            key,
            release,
            passes: false,
            submap: "",
            dispatcher: "exec",
            arg: command,
        }
    }

    /// The binds that report Enter, on the main keys and on the keypad.
    pub(super) fn enters() -> [Self; 2] {
        [
            ListKey::Enter.into(),
            Key {
                code: 104,
                name: "KP_Enter".to_owned(),
            },
        ]
        .map(|key| Self {
            key,
            release: false,
            passes: true,
            submap: "",
            dispatcher: "event",
            arg: ENTER.to_owned(),
        })
    }

    /// The commands that add this bind with its key spelled as `name`.
    pub(super) fn keywords(&self, name: &str) -> Vec<String> {
        let bind = match (self.release, self.passes) {
            (true, _) => "bindrti",
            (false, true) => "bindni",
            (false, false) => "bind",
        };
        let add = format!("keyword {bind} , {name}, {}, {}", self.dispatcher, self.arg);
        if self.submap.is_empty() {
            return vec![add];
        }
        vec![
            format!("keyword submap {}", self.submap),
            add,
            "keyword submap reset".to_owned(),
        ]
    }

    /// Whether `row` is this very bind.
    pub(super) fn is(&self, row: &Row) -> bool {
        row.on(&self.key)
            && row.release == self.release
            && row.submap == self.submap
            && row.dispatcher == self.dispatcher
            && row.arg.trim() == self.arg
    }
}
