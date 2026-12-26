//! The desktop taken from the user: the session lock, and an administrator prompt over the hold
//! keys.

use std::cell::RefCell;
use std::rc::Rc;

use ::windows::Win32::Foundation::{E_ACCESSDENIED, HWND, LPARAM, LRESULT, WPARAM};
use ::windows::Win32::System::LibraryLoader::GetModuleHandleW;
use ::windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification,
};
use ::windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, OpenInputDesktop,
};
use ::windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use ::windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, EVENT_SYSTEM_DESKTOPSWITCH, GetMessageW,
    MSG, RegisterClassW, WINDOW_EX_STYLE, WINEVENT_OUTOFCONTEXT, WM_WTSSESSION_CHANGE, WNDCLASSW,
    WS_POPUP, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
};
use ::windows::core::{PCWSTR, w};

use super::RULES;
use crate::host::HostError;
use crate::host::windows::Windows;

/// The class of the hidden window that Windows tells of the lock.
const CLASS: PCWSTR = w!("ThalviScreenLock");

type OnLock = Rc<dyn Fn(bool)>;

thread_local! {
    /// Whom the hidden window of this thread tells.
    static ON_CHANGE: RefCell<Option<OnLock>> = const { RefCell::new(None) };
}

fn unreported(cause: impl std::fmt::Display) -> HostError {
    HostError::Unsupported(format!("Windows does not report the screen lock: {cause}."))
}

impl Windows {
    /// Calls `on_change` with whether the screen is locked at each lock and unlock. Blocks until
    /// Windows stops reporting it, or returns at once when it never does.
    pub fn watch_screen_lock(on_change: &OnLock) -> HostError {
        ON_CHANGE.with(|cell| *cell.borrow_mut() = Some(Rc::clone(on_change)));
        if let Err(error) = open_window() {
            return unreported(error);
        }
        let mut message = MSG::default();
        // SAFETY: `message` is a valid MSG, and this thread owns the window its messages are for.
        // GetMessageW returns 0 on WM_QUIT.
        while unsafe { GetMessageW(&raw mut message, None, 0, 0) }.0 > 0 {
            // SAFETY: a message this thread's queue just gave.
            unsafe { DispatchMessageW(&raw const message) };
        }
        unreported("its window closed")
    }
}

/// Opens the calling thread's hidden window and registers it for this session's changes.
fn open_window() -> ::windows::core::Result<()> {
    // SAFETY: the handle of this program's own module.
    let instance = unsafe { GetModuleHandleW(None) }?;
    let description = WNDCLASSW {
        lpfnWndProc: Some(procedure),
        hInstance: instance.into(),
        lpszClassName: CLASS,
        ..Default::default()
    };
    // SAFETY: `description` outlives the call and names a static class name.
    unsafe { RegisterClassW(&raw const description) };
    // SAFETY: a popup of the class registered above, never shown and owned by this thread, which
    // lives as long as its window does.
    unsafe {
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            None,
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        WTSRegisterSessionNotification(window, NOTIFY_FOR_THIS_SESSION)
    }
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message != WM_WTSSESSION_CHANGE {
        // SAFETY: the arguments are the ones this procedure was called with.
        return unsafe { DefWindowProcW(window, message, wparam, lparam) };
    }
    let locked = match u32::try_from(wparam.0) {
        Ok(WTS_SESSION_LOCK) => true,
        Ok(WTS_SESSION_UNLOCK) => false,
        _ => return LRESULT(0),
    };
    if let Some(on_change) = ON_CHANGE.with(|cell| cell.borrow().clone()) {
        on_change(locked);
    }
    LRESULT(0)
}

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
    // Letting go already when the desktop leaves would deliver a hold that the lock is stopping.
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
        FindWindowExW, GetDesktopWindow, GetWindowThreadProcessId, PM_REMOVE, PeekMessageW,
        PostMessageW, SendMessageW, WM_NULL, WM_QUIT, WTS_CONSOLE_CONNECT,
    };

    use super::super::Rules;
    use super::*;
    use crate::hold::{
        Action, HoldChange, HoldHooks, KeyBind, KeyEvent, KeyMode, KeyName, Verdict,
    };

    const LIMIT: Duration = Duration::from_secs(10);

    /// The hidden window this process listens with.
    fn listener() -> HWND {
        let deadline = Instant::now() + LIMIT;
        let mut last = None;
        loop {
            // SAFETY: a static class name; a stale `last` makes the search start over.
            last = unsafe { FindWindowExW(None, last, CLASS, None) }.ok();
            if let Some(window) = last {
                let mut process = 0;
                // SAFETY: `process` is a valid out pointer.
                unsafe { GetWindowThreadProcessId(window, Some(&raw mut process)) };
                if process == std::process::id() {
                    return window;
                }
            }
            assert!(Instant::now() < deadline, "the listener opened no window");
            std::thread::yield_now();
        }
    }

    #[test]
    fn the_listener_window_reports_each_lock_and_unlock_of_the_session() {
        let (told, changes) = mpsc::channel();
        let watching = std::thread::spawn(move || {
            let on_change: OnLock = Rc::new(move |locked| told.send(locked).unwrap());
            Windows::watch_screen_lock(&on_change)
        });
        let window = listener();
        let tell = |change: u32| WPARAM(usize::try_from(change).unwrap());

        // SAFETY: plain values for a window of this process.
        unsafe {
            SendMessageW(
                window,
                WM_WTSSESSION_CHANGE,
                Some(tell(WTS_CONSOLE_CONNECT)),
                None,
            );
            SendMessageW(
                window,
                WM_WTSSESSION_CHANGE,
                Some(tell(WTS_SESSION_LOCK)),
                None,
            );
            PostMessageW(
                Some(window),
                WM_WTSSESSION_CHANGE,
                tell(WTS_SESSION_UNLOCK),
                LPARAM(0),
            )
            .unwrap();
            PostMessageW(Some(window), WM_QUIT, WPARAM(0), LPARAM(0)).unwrap();
        }

        assert_eq!(changes.recv_timeout(LIMIT), Ok(true));
        assert_eq!(changes.recv_timeout(LIMIT), Ok(false));
        assert!(matches!(
            watching.join().unwrap(),
            HostError::Unsupported(_)
        ));
        assert!(changes.recv().is_err());
    }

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

    #[test]
    #[ignore = "locks the session for good; the desktop-windows gate runs it last, in CI only"]
    fn a_real_lock_is_reported_and_leaves_a_hold_open() {
        assert!(
            std::env::var_os("CI").is_some(),
            "this locks the screen, so it runs in CI only"
        );
        let (told, locks) = mpsc::channel();
        std::thread::spawn(move || {
            let on_change: OnLock = Rc::new(move |locked| told.send(locked).unwrap());
            Windows::watch_screen_lock(&on_change)
        });
        // SAFETY: plain values; the listener answers once it is registered and reads messages.
        unsafe { SendMessageW(listener(), WM_NULL, None, None) };
        let changes = watch_f9();
        assert_eq!(press_f9(), (Verdict::Swallow, vec![(0, HoldChange::Down)]));
        let switches = watch_desktop_switches();
        assert!(!on_secure_desktop());

        std::process::Command::new("rundll32.exe")
            .arg("user32.dll,LockWorkStation")
            .status()
            .unwrap();
        let deadline = Instant::now() + LIMIT;
        let mut locked = None;
        while locked.is_none() || !on_secure_desktop() {
            run_hooks();
            locked = locked.or(locks.try_recv().ok());
            assert!(
                Instant::now() < deadline,
                "reported {locked:?}, secure desktop {}",
                on_secure_desktop()
            );
            std::thread::yield_now();
        }
        assert_eq!(locked, Some(true));

        // Windows may tell of the switch a little later, and that must not end the hold.
        let settled = Instant::now() + Duration::from_secs(2);
        while Instant::now() < settled {
            run_hooks();
            assert_eq!(changes.try_recv(), Err(mpsc::TryRecvError::Empty));
            std::thread::yield_now();
        }
        // SAFETY: `switches` came from this thread's call above and is removed once.
        assert!(unsafe { UnhookWinEvent(switches) }.as_bool());
    }
}
