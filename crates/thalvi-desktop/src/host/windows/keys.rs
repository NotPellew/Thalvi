//! The key events the Windows host sends: paste, Enter, shortcuts and the key-ups that end them.

use crate::host::{HostError, Modifier};

/// One keyboard event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEvent {
    /// A virtual-key code.
    pub(super) key: u16,
    pub(super) release: bool,
}

pub(super) const VK_TAB: u16 = 0x09;
pub(super) const VK_RETURN: u16 = 0x0D;
pub(super) const VK_CONTROL: u16 = 0x11;
pub(super) const VK_V: u16 = 0x56;

pub(super) fn tap(key: u16) -> [KeyEvent; 2] {
    [false, true].map(|release| KeyEvent { key, release })
}

/// Ctrl+V when `paste`, then Enter when `enter`.
pub(super) fn paste_events(paste: bool, enter: bool) -> Vec<KeyEvent> {
    let ctrl = |release| KeyEvent {
        key: VK_CONTROL,
        release,
    };
    let mut events = Vec::new();
    if paste {
        events.push(ctrl(false));
        events.extend(tap(VK_V));
        events.push(ctrl(true));
    }
    if enter {
        events.extend(tap(VK_RETURN));
    }
    events
}

/// Key-ups for every key that `sent` pressed and did not release, the last pressed first.
pub(super) fn releases(sent: &[KeyEvent]) -> Vec<KeyEvent> {
    let mut held: Vec<u16> = Vec::new();
    for event in sent {
        if event.release {
            held.retain(|key| *key != event.key);
        } else {
            held.push(event.key);
        }
    }
    held.into_iter()
        .rev()
        .map(|key| KeyEvent { key, release: true })
        .collect()
}

pub(super) fn shortcut_events(
    modifiers: &[Modifier],
    key: &str,
) -> Result<Vec<KeyEvent>, HostError> {
    let code = virtual_key(key).ok_or_else(|| {
        HostError::Unsupported(format!(
            "Windows has no key called {key}, so the shortcut was not pressed."
        ))
    })?;
    let held = modifiers.iter().map(|modifier| match modifier {
        Modifier::Shift => 0x10,
        Modifier::Ctrl => VK_CONTROL,
        Modifier::Alt => 0x12,
        Modifier::Logo => 0x5B,
    });
    let down = |key| KeyEvent {
        key,
        release: false,
    };
    let up = |key| KeyEvent { key, release: true };
    Ok(held
        .clone()
        .map(down)
        .chain(tap(code))
        .chain(held.rev().map(up))
        .collect())
}

/// Letters, digits, function keys and the common named keys; `None` for any other name.
pub(super) fn virtual_key(name: &str) -> Option<u16> {
    let lower = name.to_ascii_lowercase();
    match lower.as_bytes() {
        [letter @ b'a'..=b'z'] => Some(u16::from(letter.to_ascii_uppercase())),
        [digit @ b'0'..=b'9'] => Some(u16::from(*digit)),
        _ => match lower.as_str() {
            "return" | "enter" => Some(VK_RETURN),
            "tab" => Some(0x09),
            "escape" => Some(0x1B),
            "space" => Some(0x20),
            "backspace" => Some(0x08),
            function => {
                let number: u16 = function.strip_prefix('f')?.parse().ok()?;
                (1..=24).contains(&number).then_some(0x6F + number)
            }
        },
    }
}
