//! Windows session lock notifications.

use std::cell::RefCell;
use std::rc::Rc;

use ::windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use ::windows::Win32::System::LibraryLoader::GetModuleHandleW;
use ::windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification,
};
use ::windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, RegisterClassW,
    WINDOW_EX_STYLE, WM_WTSSESSION_CHANGE, WNDCLASSW, WS_POPUP, WTS_SESSION_LOCK,
    WTS_SESSION_UNLOCK,
};
use ::windows::core::{PCWSTR, w};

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

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use ::windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetWindowThreadProcessId, PostMessageW, SendMessageW, WM_NULL, WM_QUIT,
        WTS_CONSOLE_CONNECT,
    };

    use super::*;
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

    #[test]
    #[ignore = "locks the session for good; the desktop-windows gate runs it last, in CI only"]
    fn a_real_lock_is_reported() {
        assert!(
            std::env::var("GITHUB_ACTIONS").as_deref() == Ok("true")
                && std::env::var("RUNNER_ENVIRONMENT").as_deref() == Ok("github-hosted"),
            "this locks the screen, so it runs in CI only"
        );
        let (told, locks) = mpsc::channel();
        std::thread::spawn(move || {
            let on_change: OnLock = Rc::new(move |locked| told.send(locked).unwrap());
            Windows::watch_screen_lock(&on_change)
        });
        // SAFETY: plain values; the listener answers once it is registered and reads messages.
        unsafe { SendMessageW(listener(), WM_NULL, None, None) };
        std::process::Command::new("rundll32.exe")
            .arg("user32.dll,LockWorkStation")
            .status()
            .unwrap();
        assert_eq!(locks.recv_timeout(LIMIT), Ok(true));
    }
}
