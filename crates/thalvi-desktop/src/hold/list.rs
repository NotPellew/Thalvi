//! The keys of the open list of recent dictations, and when they are the list's and not the program's.

use serde::{Deserialize, Serialize};

use super::{HoldHook, KeyEvent, Verdict};

/// A key that works the open list of recent dictations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ListKey {
    Up,
    Down,
    Enter,
    Escape,
}

impl ListKey {
    pub const ALL: [Self; 4] = [Self::Up, Self::Down, Self::Enter, Self::Escape];

    /// The name the `list-key` command takes.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
            Self::Enter => "enter",
            Self::Escape => "escape",
        }
    }

    /// The Windows virtual key.
    const fn vk(self) -> u16 {
        match self {
            Self::Up => 0x26,
            Self::Down => 0x28,
            Self::Enter => 0x0D,
            Self::Escape => 0x1B,
        }
    }
}

/// Decides, event by event, which keys go to the open list instead of the focused program. Pure.
#[derive(Default)]
pub struct ListHook {
    /// The keys whose press was kept from the program, so their repeats and release are too, even
    /// after the list closed.
    kept: Vec<u16>,
}

impl ListHook {
    /// What becomes of `event` while the list is `open` or closed, and the key it presses in it.
    /// `physically_down` is [`HoldHook::on_event`]'s: a key the program already has down stays its.
    #[must_use]
    pub fn on_event(
        &mut self,
        event: KeyEvent,
        open: bool,
        physically_down: impl Fn(u16) -> bool,
    ) -> (Verdict, Option<ListKey>) {
        if event.injected {
            return (Verdict::Pass, None);
        }
        if let Some(at) = self.kept.iter().position(|vk| *vk == event.vk) {
            if !event.down {
                self.kept.remove(at);
            }
            return (Verdict::Swallow, None);
        }
        let key = ListKey::ALL
            .into_iter()
            .find(|key| key.vk() == event.vk)
            .filter(|_| {
                open && event.down
                    && !physically_down(event.vk)
                    && !HoldHook::SIDES
                        .iter()
                        .any(|(vk, _, _)| physically_down(*vk))
            });
        if key.is_none() {
            return (Verdict::Pass, None);
        }
        self.kept.push(event.vk);
        (Verdict::Swallow, key)
    }

    /// Takes every key as up, as [`HoldHooks::let_go`](super::HoldHooks::let_go) does.
    pub fn let_go(&mut self) {
        self.kept.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(vk: u16, down: bool) -> KeyEvent {
        KeyEvent {
            vk,
            scan_code: 0,
            extended: false,
            down,
            injected: false,
            time: 0,
        }
    }

    #[test]
    fn the_open_list_takes_only_its_four_keys_and_gives_them_back_once_closed() {
        const UP: u16 = 0x26;
        const DOWN: u16 = 0x28;
        const ENTER: u16 = 0x0D;
        const ESCAPE: u16 = 0x1B;
        const PASS: (Verdict, Option<ListKey>) = (Verdict::Pass, None);
        const KEPT: (Verdict, Option<ListKey>) = (Verdict::Swallow, None);
        let mut hook = ListHook::default();
        for (vk, key) in [
            (UP, ListKey::Up),
            (DOWN, ListKey::Down),
            (ENTER, ListKey::Enter),
            (ESCAPE, ListKey::Escape),
        ] {
            let mut step = |down, open, held: Option<u16>| {
                hook.on_event(event(vk, down), open, |vk| Some(vk) == held)
            };
            assert_eq!(step(true, false, None), PASS, "{key:?} before the list");
            assert_eq!(step(false, false, None), PASS);
            assert_eq!(step(true, true, None), (Verdict::Swallow, Some(key)));
            assert_eq!(step(true, true, None), KEPT, "{key:?} repeats");
            assert_eq!(step(true, false, None), KEPT, "{key:?} still down");
            assert_eq!(
                step(false, false, None),
                KEPT,
                "the program never saw {key:?} go down"
            );
            assert_eq!(step(true, false, None), PASS, "{key:?} after the list");
            assert_eq!(step(false, false, None), PASS);

            assert_eq!(step(true, true, None), (Verdict::Swallow, Some(key)));
            hook.let_go();
            assert_eq!(
                hook.on_event(event(vk, true), false, |_| false),
                PASS,
                "{key:?} came up on another desktop"
            );
            let mut step = |down, open, held: Option<u16>| {
                hook.on_event(event(vk, down), open, |vk| Some(vk) == held)
            };
            assert_eq!(step(false, false, None), PASS);

            assert_eq!(
                step(true, true, Some(vk)),
                PASS,
                "{key:?} was down before the list opened"
            );
            assert_eq!(step(false, true, None), PASS);
            assert_eq!(step(true, true, Some(0xA4)), PASS, "Alt and {key:?}");
            assert_eq!(step(false, true, Some(0xA4)), PASS);
            let injected = KeyEvent {
                injected: true,
                ..event(vk, true)
            };
            assert_eq!(hook.on_event(injected, true, |_| false), PASS);
        }
        assert_eq!(hook.on_event(event(0x5A, true), true, |_| false), PASS);
    }
}
