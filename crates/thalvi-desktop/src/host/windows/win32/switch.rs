//! Recovers key releases the Windows keyboard hook missed on another desktop.

use ::windows::Win32::Foundation::{E_ACCESSDENIED, HWND};
use ::windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, OpenInputDesktop,
};
use ::windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use ::windows::Win32::UI::WindowsAndMessaging::{
    EVENT_SYSTEM_DESKTOPSWITCH, WINEVENT_OUTOFCONTEXT,
};

use super::RULES;

/// Lets this thread's hold keys go each time the user's desktop comes back: Windows gives the
/// keyboard hook no key that came up on the desktop of an administrator prompt or the lock screen.
pub(super) fn watch_desktop_switches() -> HWINEVENTHOOK {
    // SAFETY: `desktop_switched` has the signature the hook requires and, out of context, runs on
    // this thread and needs no module handle.
    unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_DESKTOPSWITCH,
            EVENT_SYSTEM_DESKTOPSWITCH,
            None,
            Some(desktop_switched),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    }
}

unsafe extern "system" fn desktop_switched(
    _: HWINEVENTHOOK,
    _: u32,
    _: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    // The accessible desktop must be back before ending a hold.
    if on_secure_desktop() {
        return;
    }
    RULES.with(|rules| {
        if let Ok(mut rules) = rules.try_borrow_mut()
            && let Some(rules) = rules.as_mut()
        {
            for (row, change) in rules.hooks.let_go() {
                (rules.on_change)(row, change);
            }
            rules.list.let_go();
        }
    });
}

/// Whether the keyboard is on the desktop of the lock screen or of an administrator prompt, which
/// Windows denies this program.
fn on_secure_desktop() -> bool {
    // SAFETY: plain values; an opened desktop is closed once, below.
    match unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) } {
        Ok(desktop) => {
            // SAFETY: the handle was just opened and nothing else holds it.
            let _ = unsafe { CloseDesktop(desktop) };
            false
        }
        Err(error) => error.code() == E_ACCESSDENIED,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use ::windows::Win32::UI::Accessibility::{NotifyWinEvent, UnhookWinEvent};
    use ::windows::Win32::UI::WindowsAndMessaging::{
        GetDesktopWindow, MSG, PM_REMOVE, PeekMessageW,
    };

    use super::super::Rules;
    use super::*;
    use crate::hold::{
        Action, HoldChange, HoldHooks, KeyBind, KeyEvent, KeyMode, KeyName, ListHook, Verdict,
    };

    const LIMIT: Duration = Duration::from_secs(10);

    /// Gives this thread's keyboard rules one Hold key, F9, and returns what they report.
    fn watch_f9() -> mpsc::Receiver<(usize, HoldChange)> {
        let (told, changes) = mpsc::channel();
        let key = KeyName::parse("F9").unwrap();
        let keys = [KeyBind::new(Action::Dictate, KeyMode::Hold, key)];
        RULES.with(|rules| {
            *rules.borrow_mut() = Some(Rules {
                hooks: HoldHooks::new(&keys),
                rows: 1,
                on_change: Box::new(move |row, change| told.send((row, change)).unwrap()),
                list: ListHook::default(),
                on_list_key: Box::new(|_| {}),
                on_enter: Box::new(|| {}),
            });
        });
        changes
    }

    fn press_f9() -> (Verdict, Vec<(usize, HoldChange)>) {
        let key = KeyEvent {
            vk: 0x78,
            scan_code: 0x43,
            extended: false,
            down: true,
            injected: false,
            time: 0,
        };
        RULES.with(|rules| {
            rules
                .borrow_mut()
                .as_mut()
                .unwrap()
                .hooks
                .on_event(key, |_| false)
        })
    }

    /// Runs this thread's hooks for the events that wait for them.
    fn run_hooks() {
        let mut message = MSG::default();
        // SAFETY: `message` is a valid MSG; the hooks run inside this call.
        let _ = unsafe { PeekMessageW(&raw mut message, None, 0, 0, PM_REMOVE) };
    }

    #[test]
    fn a_hold_whose_release_went_to_another_desktop_ends_when_the_users_desktop_is_back() {
        let changes = watch_f9();
        let down = (Verdict::Swallow, vec![(0, HoldChange::Down)]);
        assert_eq!(press_f9(), down);
        let switches = watch_desktop_switches();

        // SAFETY: plain values; the event is the one Windows sends at a switch of desktops.
        unsafe { NotifyWinEvent(EVENT_SYSTEM_DESKTOPSWITCH, GetDesktopWindow(), 0, 0) };
        let deadline = Instant::now() + LIMIT;
        let ended = loop {
            run_hooks();
            if let Ok(change) = changes.try_recv() {
                break change;
            }
            assert!(Instant::now() < deadline, "the switch reached no hook");
            std::thread::yield_now();
        };

        assert_eq!(ended, (0, HoldChange::Up));
        assert_eq!(press_f9(), down);
        // SAFETY: `switches` came from this thread's call above and is removed once.
        assert!(unsafe { UnhookWinEvent(switches) }.as_bool());
    }
}
