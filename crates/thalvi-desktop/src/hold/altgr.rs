//! `AltGr` in the keyboard hook: a key of its own, and a modifier that types.

use super::{Decision, HoldChange, HoldHook, KeyEvent, Verdict};
use crate::host::Modifier;

impl KeyEvent {
    /// Whether `previous`, the event before this one, is the press of `vk` in the same keystroke.
    fn follows_press(self, previous: Option<Self>, vk: u16) -> bool {
        previous.is_some_and(|before| before.down && before.vk == vk && before.time == self.time)
    }
}

/// Whose the left Ctrl is while it is down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LeftCtrl {
    Users,
    /// It just went down: Windows' if the right Alt follows in the same keystroke.
    Fresh,
    /// Windows added it to `AltGr`.
    Added,
}

/// Where an `AltGr` hold key is, as the hook sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AltGrPhase {
    Up,
    /// Down with no other key down: a hold unless another key joins; whether one did.
    Alone {
        chorded: bool,
    },
    /// Down with another key already down: a chord from the start.
    Chord,
}

impl HoldHook {
    const LEFT_CTRL: u16 = 0xA2;
    const RIGHT_ALT_KEY: u16 = 0xA5;

    /// A key that is `AltGr` alone: unlike every other hold key it is down while the user may still
    /// be typing a chord with it, so it passes every event, tells the app apart from a chord by
    /// the next key, and ignores the left Ctrl that Windows adds to `AltGr`.
    pub(super) fn on_altgr_key(
        &mut self,
        event: KeyEvent,
        physically_down: &impl Fn(u16) -> bool,
    ) -> Decision {
        let previous = self.previous.replace(event);
        let follows = |vk| event.follows_press(previous, vk);
        let is_ctrl = |vk: u16| vk == Self::LEFT_CTRL;
        let is_altgr = |vk: u16| vk == Self::RIGHT_ALT_KEY;
        let mut decision = Decision::PASS;
        if is_altgr(event.vk) {
            match (event.down, self.altgr) {
                (true, AltGrPhase::Up) => {
                    self.left_ctrl = if follows(Self::LEFT_CTRL) {
                        LeftCtrl::Added
                    } else {
                        LeftCtrl::Users
                    };
                    let others = Self::SIDES.iter().any(|(vk, _, _)| {
                        *vk != Self::RIGHT_ALT_KEY
                            && !(self.left_ctrl == LeftCtrl::Added && is_ctrl(*vk))
                            && physically_down(*vk)
                    });
                    if others {
                        self.altgr = AltGrPhase::Chord;
                    } else {
                        self.altgr = AltGrPhase::Alone { chorded: false };
                        decision.change = Some(HoldChange::Maybe);
                    }
                }
                (true, _) => {}
                (false, phase) => {
                    self.altgr = AltGrPhase::Up;
                    self.left_ctrl = LeftCtrl::Users;
                    if let AltGrPhase::Alone { chorded } = phase {
                        decision.change = Some(HoldChange::Up);
                        // A lone Alt press and release opens the app's menu bar; a chord does not.
                        if !chorded {
                            decision.verdict = Verdict::Mask;
                        }
                    }
                }
            }
        } else if event.down
            && let AltGrPhase::Alone { chorded: false } = self.altgr
        {
            let added = is_ctrl(event.vk)
                && (self.left_ctrl == LeftCtrl::Added || follows(Self::RIGHT_ALT_KEY));
            if added {
                self.left_ctrl = LeftCtrl::Added;
            } else {
                self.altgr = AltGrPhase::Alone { chorded: true };
                decision.change = Some(HoldChange::Chord);
            }
        }
        decision
    }

    /// Tells the left Ctrl that Windows adds to `AltGr` from the user's, for a key beside an `AltGr`
    /// key. Windows sends it with the right Alt, also when the user holds the left Ctrl already.
    pub(super) fn track_altgr_ctrl(
        &mut self,
        event: KeyEvent,
        physically_down: &impl Fn(u16) -> bool,
    ) {
        let previous = self.previous.replace(event);
        let down = physically_down(Self::LEFT_CTRL);
        if self.left_ctrl == LeftCtrl::Added && !down {
            self.left_ctrl = LeftCtrl::Users;
        }
        if !event.down {
            return;
        }
        if event.vk == Self::LEFT_CTRL {
            self.left_ctrl = if down && self.down[Modifier::Ctrl as usize] & 1 != 0 {
                LeftCtrl::Users
            } else if event.follows_press(previous, Self::RIGHT_ALT_KEY) {
                LeftCtrl::Added
            } else {
                LeftCtrl::Fresh
            };
        } else if event.vk == Self::RIGHT_ALT_KEY
            && self.left_ctrl == LeftCtrl::Fresh
            && event.follows_press(previous, Self::LEFT_CTRL)
        {
            self.left_ctrl = LeftCtrl::Added;
        }
    }

    /// Whether `vk` is down for an `AltGr` hold key, so it is no modifier of this key.
    pub(super) fn is_altgrs(&self, vk: u16) -> bool {
        self.without_right_alt
            && (vk == Self::RIGHT_ALT_KEY
                || (self.left_ctrl == LeftCtrl::Added && vk == Self::LEFT_CTRL))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Action, HoldHooks, KeyBind, KeyMode, KeyName};
    use super::*;

    const LEFT_CTRL: u16 = 0xA2;
    const Q: u16 = 0x51;
    const ALT: u16 = 0xA4;
    const RIGHT_ALT: u16 = 0xA5;
    const SHIFT: u16 = 0xA0;
    const RIGHT_SHIFT: u16 = 0xA1;
    const RIGHT_CTRL: u16 = 0xA3;
    const Z: u16 = 0x5A;
    const X: u16 = 0x58;

    /// What the hooks for `keys` make of each event, `(key, down, time)`, with a keyboard that holds
    /// down what the events pressed, the current one included unless `windows_lags`.
    fn run_altgr(
        keys: &[(Action, KeyMode, &str)],
        events: &[(u16, bool, u32)],
        windows_lags: bool,
    ) -> Vec<(Verdict, Vec<(usize, HoldChange)>)> {
        let binds: Vec<KeyBind> = keys
            .iter()
            .map(|(action, mode, key)| KeyBind::new(*action, *mode, KeyName::parse(key).unwrap()))
            .collect();
        let mut hooks = HoldHooks::new(&binds);
        let mut keyboard = std::collections::HashSet::new();
        events
            .iter()
            .map(|&(vk, down, time)| {
                let before = keyboard.clone();
                if down {
                    keyboard.insert(vk);
                } else {
                    keyboard.remove(&vk);
                }
                let event = KeyEvent {
                    vk,
                    scan_code: match vk {
                        Z => 0x2C,
                        X => 0x2D,
                        Q => 0x10,
                        _ => 0x38,
                    },
                    extended: matches!(vk, RIGHT_ALT | RIGHT_CTRL),
                    down,
                    injected: false,
                    time,
                };
                let seen = if windows_lags { &before } else { &keyboard };
                hooks.on_event(event, |vk| seen.contains(&vk))
            })
            .collect()
    }

    type Said = (Verdict, Vec<(usize, HoldChange)>);
    type AltGrCase<'a> = (
        &'a str,
        &'a [(Action, KeyMode, &'a str)],
        &'a [(u16, bool, u32)],
        Vec<Said>,
    );

    #[test]
    #[expect(clippy::too_many_lines, reason = "one row per case")]
    fn altgr_alone_starts_a_wait_and_a_key_joining_it_makes_a_chord_that_types() {
        use Action::{Dictate, Write};
        let nothing: Said = (Verdict::Pass, vec![]);
        let said = |kind: usize, change| (Verdict::Pass, vec![(kind, change)]);
        // The hook never swallows an event, so the chord still types: only the release of a lone
        // press is masked, and every release of a press that waited tells the input.
        let lone_release = |kind: usize| (Verdict::Mask, vec![(kind, HoldChange::Up)]);
        let chord_release = |kind| said(kind, HoldChange::Up);
        let maybe = |kind| said(kind, HoldChange::Maybe);
        let chord = |kind| said(kind, HoldChange::Chord);
        let altgr: &[(Action, KeyMode, &str)] = &[(Dictate, KeyMode::Hold, "AltRight")];
        // AltGr and the other key, each as the dictate key or the write key.
        let with_write: &[(Action, KeyMode, &str)] = &[
            (Dictate, KeyMode::Hold, "AltRight"),
            (Write, KeyMode::Hold, "Alt+KeyX"),
        ];
        let with_dictate: &[(Action, KeyMode, &str)] = &[
            (Dictate, KeyMode::Hold, "Alt+KeyZ"),
            (Write, KeyMode::Hold, "AltRight"),
        ];
        let with_ctrl: &[(Action, KeyMode, &str)] = &[
            (Dictate, KeyMode::Hold, "AltRight"),
            (Write, KeyMode::Hold, "Ctrl+KeyQ"),
        ];
        let with_shift: &[(Action, KeyMode, &str)] = &[
            (Dictate, KeyMode::Hold, "AltRight"),
            (Write, KeyMode::Hold, "Shift+KeyQ"),
        ];
        let write_down: Said = (Verdict::Swallow, vec![(1, HoldChange::Down)]);
        // (what happens, the keys set, events as (key, down, time), what each gets)
        let cases: [AltGrCase; 21] = [
            (
                "US layout: right Alt alone",
                altgr,
                &[(RIGHT_ALT, true, 100), (RIGHT_ALT, false, 900)],
                vec![maybe(0), lone_release(0)],
            ),
            (
                "German layout: the Ctrl Windows adds is not a modifier, and its repeats are not keys",
                altgr,
                &[
                    (LEFT_CTRL, true, 100),
                    (RIGHT_ALT, true, 100),
                    (LEFT_CTRL, true, 700),
                    (RIGHT_ALT, true, 700),
                    (LEFT_CTRL, false, 900),
                    (RIGHT_ALT, false, 900),
                ],
                vec![
                    nothing.clone(),
                    maybe(0),
                    nothing.clone(),
                    nothing.clone(),
                    nothing.clone(),
                    lone_release(0),
                ],
            ),
            (
                "AltGr+Q types @",
                altgr,
                &[
                    (LEFT_CTRL, true, 100),
                    (RIGHT_ALT, true, 100),
                    (Q, true, 160),
                    (Q, false, 220),
                    (RIGHT_ALT, false, 300),
                ],
                vec![
                    nothing.clone(),
                    maybe(0),
                    chord(0),
                    nothing.clone(),
                    chord_release(0),
                ],
            ),
            (
                "another key before AltGr is a chord from the start",
                altgr,
                &[
                    (SHIFT, true, 50),
                    (RIGHT_ALT, true, 100),
                    (RIGHT_ALT, false, 300),
                ],
                vec![nothing.clone(), nothing.clone(), nothing.clone()],
            ),
            (
                "a real Ctrl held before AltGr is not the Ctrl Windows adds",
                altgr,
                &[
                    (LEFT_CTRL, true, 50),
                    (RIGHT_ALT, true, 100),
                    (RIGHT_ALT, false, 300),
                ],
                vec![nothing.clone(), nothing.clone(), nothing.clone()],
            ),
            (
                "left Alt with right Alt is a chord from the start",
                altgr,
                &[
                    (ALT, true, 50),
                    (RIGHT_ALT, true, 100),
                    (RIGHT_ALT, false, 300),
                ],
                vec![nothing.clone(), nothing.clone(), nothing.clone()],
            ),
            (
                "a modifier pressed after AltGr joins it",
                altgr,
                &[
                    (RIGHT_ALT, true, 100),
                    (RIGHT_SHIFT, true, 160),
                    (RIGHT_ALT, false, 300),
                ],
                vec![maybe(0), chord(0), chord_release(0)],
            ),
            (
                "the key before the Ctrl and the right Alt does not pair them",
                altgr,
                &[
                    (Z, true, 90),
                    (LEFT_CTRL, true, 100),
                    (RIGHT_ALT, true, 150),
                ],
                vec![nothing.clone(), nothing.clone(), nothing.clone()],
            ),
            (
                "AltGr+X types, and the default write key does not start",
                with_write,
                &[
                    (RIGHT_ALT, true, 100),
                    (X, true, 160),
                    (X, false, 220),
                    (RIGHT_ALT, false, 300),
                ],
                vec![maybe(0), chord(0), nothing.clone(), chord_release(0)],
            ),
            (
                "AltGr+Z types, and a write key of AltGr leaves the dictate key's Alt alone",
                with_dictate,
                &[
                    (RIGHT_ALT, true, 100),
                    (Z, true, 160),
                    (Z, false, 220),
                    (RIGHT_ALT, false, 300),
                ],
                vec![maybe(1), chord(1), nothing.clone(), chord_release(1)],
            ),
            (
                "left Alt still starts the other key beside an AltGr key",
                with_dictate,
                &[(ALT, true, 100), (Z, true, 160)],
                vec![
                    nothing.clone(),
                    (Verdict::Swallow, vec![(0, HoldChange::Down)]),
                ],
            ),
            (
                "German layout, the Ctrl in the same millisecond as the right Alt, after it, is the one Windows adds",
                altgr,
                &[
                    (RIGHT_ALT, true, 100),
                    (LEFT_CTRL, true, 100),
                    (RIGHT_ALT, false, 300),
                ],
                vec![maybe(0), nothing.clone(), lone_release(0)],
            ),
            (
                "a Ctrl that comes after the right Alt in another millisecond is a chord",
                altgr,
                &[
                    (RIGHT_ALT, true, 100),
                    (LEFT_CTRL, true, 160),
                    (RIGHT_ALT, false, 300),
                ],
                vec![maybe(0), chord(0), chord_release(0)],
            ),
            (
                "the release of the left Alt ends the other key's hold and is masked beside an AltGr key",
                with_dictate,
                &[
                    (ALT, true, 100),
                    (Z, true, 160),
                    (Z, false, 220),
                    (ALT, false, 300),
                ],
                vec![
                    nothing.clone(),
                    (Verdict::Swallow, vec![(0, HoldChange::Down)]),
                    (Verdict::Swallow, vec![]),
                    (Verdict::Mask, vec![(0, HoldChange::Up)]),
                ],
            ),
            (
                "German layout: AltGr+X types, and the default write key does not start",
                with_write,
                &[
                    (LEFT_CTRL, true, 100),
                    (RIGHT_ALT, true, 100),
                    (X, true, 160),
                ],
                vec![nothing.clone(), maybe(0), chord(0)],
            ),
            (
                "German layout: AltGr+Q types @ beside a Ctrl+Q key, also when it repeats, and Ctrl+Q alone starts that key",
                with_ctrl,
                &[
                    (LEFT_CTRL, true, 100),
                    (RIGHT_ALT, true, 100),
                    (LEFT_CTRL, true, 700),
                    (RIGHT_ALT, true, 700),
                    (Q, true, 760),
                    (Q, false, 800),
                    (LEFT_CTRL, false, 900),
                    (RIGHT_ALT, false, 900),
                    (LEFT_CTRL, true, 1000),
                    (Q, true, 1100),
                ],
                vec![
                    nothing.clone(),
                    maybe(0),
                    nothing.clone(),
                    nothing.clone(),
                    chord(0),
                    nothing.clone(),
                    nothing.clone(),
                    chord_release(0),
                    nothing.clone(),
                    write_down.clone(),
                ],
            ),
            (
                "German layout, the Ctrl after the right Alt: AltGr+Q types @ beside a Ctrl+Q key",
                with_ctrl,
                &[
                    (RIGHT_ALT, true, 100),
                    (LEFT_CTRL, true, 100),
                    (Q, true, 160),
                ],
                vec![maybe(0), nothing.clone(), chord(0)],
            ),
            (
                "German layout: AltGr+Shift+Q types beside a Shift+Q key",
                with_shift,
                &[
                    (LEFT_CTRL, true, 100),
                    (RIGHT_ALT, true, 100),
                    (SHIFT, true, 130),
                    (Q, true, 160),
                ],
                vec![nothing.clone(), maybe(0), chord(0), nothing.clone()],
            ),
            (
                "German layout: a right Ctrl held with AltGr is the user's",
                with_ctrl,
                &[
                    (RIGHT_CTRL, true, 50),
                    (LEFT_CTRL, true, 100),
                    (RIGHT_ALT, true, 100),
                    (Q, true, 160),
                ],
                vec![
                    nothing.clone(),
                    nothing.clone(),
                    nothing.clone(),
                    write_down,
                ],
            ),
            (
                "German layout: a left Ctrl held before AltGr stays the user's",
                with_ctrl,
                &[
                    (LEFT_CTRL, true, 50),
                    (LEFT_CTRL, true, 100),
                    (RIGHT_ALT, true, 100),
                    (Q, true, 160),
                ],
                vec![
                    nothing.clone(),
                    nothing.clone(),
                    maybe(0),
                    (
                        Verdict::Swallow,
                        vec![(0, HoldChange::Chord), (1, HoldChange::Down)],
                    ),
                ],
            ),
            (
                "German layout: a left Ctrl pressed after AltGr is the user's",
                with_ctrl,
                &[
                    (LEFT_CTRL, true, 100),
                    (RIGHT_ALT, true, 100),
                    (LEFT_CTRL, true, 160),
                    (Q, true, 220),
                ],
                vec![
                    nothing.clone(),
                    maybe(0),
                    nothing,
                    (
                        Verdict::Swallow,
                        vec![(0, HoldChange::Chord), (1, HoldChange::Down)],
                    ),
                ],
            ),
        ];
        for (name, keys, events, expected) in cases {
            for windows_lags in [false, true] {
                assert_eq!(
                    run_altgr(keys, events, windows_lags),
                    expected,
                    "{name}, Windows lags: {windows_lags}"
                );
            }
        }
    }
}
