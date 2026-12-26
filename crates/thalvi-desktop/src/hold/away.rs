//! What becomes of the keys while the keyboard belongs to the lock screen or an administrator
//! prompt, where Thalvi sees no key come up.

use super::{AltGrPhase, HoldChange, HoldHook, HoldHooks, HoldInput, Main};

impl HoldInput {
    /// While the screen is locked no press counts. The unlock ends a hold still open, whose
    /// release may have been lost.
    pub fn set_locked(&self, locked: bool) {
        self.0.send_if_modified(|state| {
            state.locked = locked;
            !locked && state.end_hold()
        });
    }
}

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
    use super::super::{Action, KeyBind, KeyEvent, KeyMode, KeyName, Presses};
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
                }
                assert_eq!(hooks.let_go(), [], "{label}: it is up already");
                assert_eq!(press(&mut hooks), pressed, "{label}: the next press");
            }
        }
    }

    #[test]
    fn a_locked_screen_takes_no_press_and_its_unlock_ends_a_hold_that_lost_its_release() {
        let (input, state) = HoldInput::new();
        let mut presses = Presses::new(state);
        input.set(true);
        let held = presses.take().expect("the hold").number;
        input.set_locked(true);
        assert!(!presses.is_over(held), "the lock itself is no release");
        input.set_action(Action::Write, true);
        input.set_action(Action::Write, false);
        input.set_locked(false);
        assert!(presses.is_over(held));
        assert!(presses.take().is_none());
        assert_eq!(presses.take_lost(), 0, "a press behind the lock never was");

        input.set(true);
        let next = presses.take().expect("the first press after the unlock");
        assert!(!presses.is_over(next.number));
    }
}
