//! Releases that went to another Windows desktop are missing from the keyboard hook.

use super::{AltGrPhase, HoldChange, HoldHook, HoldHooks, Main};

impl HoldHook {
    /// Takes the key as up; true when that ended a hold.
    fn let_go(&mut self) -> bool {
        self.main = Main::Up;
        self.masks.clear();
        let altgr = std::mem::replace(&mut self.altgr, AltGrPhase::Up);
        std::mem::take(&mut self.holding) || matches!(altgr, AltGrPhase::Alone { .. })
    }
}

impl HoldHooks {
    /// Takes every key as up, since the desktop was switched and the hook may have missed a
    /// release, and says which rows that let go.
    #[must_use]
    pub fn let_go(&mut self) -> Vec<(usize, HoldChange)> {
        self.0
            .iter_mut()
            .filter_map(|(row, hook)| hook.let_go().then_some((*row, HoldChange::Up)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Action, KeyBind, KeyEvent, KeyMode, KeyName};
    use super::*;

    const F9: (u16, u16, bool) = (0x78, 0x43, false);
    const ALTGR: (u16, u16, bool) = (0xA5, 0x38, true);

    #[test]
    fn a_key_whose_release_went_to_another_desktop_works_at_its_next_press() {
        for (name, (vk, scan_code, extended)) in [("F9", F9), ("AltRight", ALTGR)] {
            for mode in [KeyMode::Hold, KeyMode::Toggle] {
                let label = format!("{name}, {mode:?}");
                let key = KeyBind::new(Action::Dictate, mode, KeyName::parse(name).unwrap());
                let mut hooks = HoldHooks::new(&[key]);
                let press = |hooks: &mut HoldHooks| {
                    let event = KeyEvent {
                        vk,
                        scan_code,
                        extended,
                        down: true,
                        injected: false,
                        time: 0,
                    };
                    hooks.on_event(event, |_| false).1
                };
                let pressed = press(&mut hooks);
                assert_eq!(pressed.len(), 1, "{label}: a press");
                assert_eq!(press(&mut hooks), [], "{label}: a repeat is no press");

                let ended = hooks.let_go();
                if mode == KeyMode::Hold {
                    assert_eq!(ended, [(0, HoldChange::Up)], "{label}: the hold is over");
                } else if name == "F9" {
                    assert!(ended.is_empty(), "{label}: no hold to end");
                }
                assert_eq!(hooks.let_go(), [], "{label}: it is up already");
                assert_eq!(press(&mut hooks), pressed, "{label}: the next press");
            }
        }
    }
}
