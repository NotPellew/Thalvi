//! Console proof, shortcut ownership and takeover as seen by a Control worker.

use super::*;

const LOCAL: Console = Console {
    session: Some(3),
    active: 3,
    protocol: Some(0),
    unlocked: Some(true),
    input_desktop: true,
    own: Some(0x2000),
    target: Some(0x2000),
};

#[test]
fn only_an_unlocked_local_desktop_can_act_at_or_below_its_integrity() {
    use Refusal::{Desktop, Integrity, Locked, Session};
    for (foreground, expected) in [
        (Some(7), Ok(())),
        (Some(8), Err(Refusal::Focus)),
        (None, Err(Refusal::Focus)),
    ] {
        assert_eq!(key_target(7, foreground), expected);
    }
    for (facts, expected) in [
        (LOCAL, Ok(())),
        (
            Console {
                target: Some(0x1000),
                ..LOCAL
            },
            Ok(()),
        ),
        (
            Console {
                session: None,
                ..LOCAL
            },
            Err(Session),
        ),
        (
            Console {
                active: u32::MAX,
                ..LOCAL
            },
            Err(Session),
        ),
        (Console { active: 4, ..LOCAL }, Err(Session)),
        (
            Console {
                protocol: Some(2),
                ..LOCAL
            },
            Err(Session),
        ),
        (
            Console {
                protocol: None,
                ..LOCAL
            },
            Err(Session),
        ),
        (
            Console {
                unlocked: None,
                ..LOCAL
            },
            Err(Session),
        ),
        (
            Console {
                unlocked: Some(false),
                ..LOCAL
            },
            Err(Locked),
        ),
        (
            Console {
                input_desktop: false,
                ..LOCAL
            },
            Err(Desktop),
        ),
        (Console { own: None, ..LOCAL }, Err(Integrity)),
        (
            Console {
                target: None,
                ..LOCAL
            },
            Err(Integrity),
        ),
        (
            Console {
                target: Some(0x3000),
                ..LOCAL
            },
            Err(Integrity),
        ),
        (
            Console {
                own: Some(0x3000),
                ..LOCAL
            },
            Err(Integrity),
        ),
    ] {
        assert_eq!(facts.check(), expected);
    }
}

const ALT: u16 = 0x12;
const C: u16 = 0x43;
const KEY: Input = Input::Key(0x41, false);

#[test]
fn only_a_matching_outstanding_echo_is_ignored_once() {
    for input in [KEY, Input::Mouse(1, 0, 0, 0)] {
        for (tag, received) in [(0, input), (TAG, Input::Key(0x41, true)), (TAG, input)] {
            let mut watch = Watch::new(C, vec![ALT], vec![]);
            watch.expect_echo(input);
            watch.receive(tag, received);
            if tag == TAG && received == input {
                assert_eq!(watch.ready(), Ok(()));
                watch.receive(tag, received);
            }
            assert_eq!(watch.ready(), Err(Refusal::Paused));
        }
    }
}

#[test]
fn toggle_release_and_stop_in_either_release_order_belong_to_control() {
    for (side, generic) in [(0xa1, 0x10), (0xa2, 0x11), (0xa5, ALT), (0x5c, 0x5b)] {
        let mut watch = Watch::new(C, vec![generic], vec![generic, C]);
        watch.receive(0, Input::Key(C, true));
        watch.receive(0, Input::Key(generic_key(side), true));
        assert_eq!(watch.ready(), Ok(()));
    }
    for order in [[ALT, C], [C, ALT]] {
        let mut watch = Watch::new(C, vec![ALT], vec![ALT, C]);
        for _ in 0..2 {
            assert_eq!(watch.ready(), Err(Refusal::Shortcut));
            for vk in order {
                watch.receive(0, Input::Key(vk, true));
            }
            assert_eq!(watch.ready(), Ok(()));
            watch.receive(0, Input::Key(ALT, false));
            assert_eq!(watch.ready(), Err(Refusal::Shortcut));
            watch.receive(0, Input::Key(C, false));
        }
    }
}

#[test]
fn physical_input_interrupts_work_until_explicit_resume() {
    for input in [
        KEY,
        Input::Key(C, false),
        Input::Mouse(1, 0, 0, 0),
        Input::Mouse(0x400, 120, 0, 0),
        Input::Mouse(0, 0, 4, 0),
    ] {
        let mut watch = Watch::new(C, vec![ALT], vec![]);
        watch.receive(0, Input::Mouse(0, 0, 1, 0));
        assert_eq!(watch.ready(), Ok(()));
        watch.receive(0, input);
        watch.receive(0, Input::Key(C, true));
        watch.receive(0, Input::Key(ALT, false));
        assert_eq!(watch.released(), Err(Refusal::Shortcut));
        watch.receive(0, Input::Key(ALT, true));
        assert_eq!(watch.released(), Ok(()));
        assert_eq!(watch.ready(), Err(Refusal::Paused));
    }
}
