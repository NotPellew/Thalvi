//! Ignore presses during a screen lock and recover from a missed release.

use super::HoldInput;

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

#[cfg(test)]
mod tests {
    use super::super::{Action, Presses};
    use super::*;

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
