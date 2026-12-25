//! Real UI Automation against this test's own edit controls.

use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;

use ::windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use ::windows::Win32::System::LibraryLoader::GetModuleHandleW;
use ::windows::Win32::System::Threading::GetCurrentThreadId;
use ::windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use ::windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, ES_MULTILINE, ES_PASSWORD,
    GetForegroundWindow, GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW,
    RegisterClassW, SW_SHOW, SetForegroundWindow, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_APP, WM_QUIT, WNDCLASSW, WS_CHILD, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use ::windows::core::{HSTRING, w};

use super::*;

const WM_FOCUS: u32 = WM_APP + 7;

struct Parts {
    thread: u32,
    top: Hwnd,
    plain: Hwnd,
    password: Hwnd,
}

/// Owns the window thread and stops it before the test ends.
struct Window {
    parts: Parts,
    focused: Receiver<bool>,
    handle: Option<JoinHandle<()>>,
}

impl Window {
    fn start() -> Self {
        let (ready_tx, ready_rx) = mpsc::channel();
        let (focus_tx, focused) = mpsc::channel();
        let handle = std::thread::Builder::new()
            .name("thalvi-field-test".to_owned())
            .spawn(move || serve(&ready_tx, &focus_tx))
            .expect("the window thread starts");
        let parts = ready_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the window thread answered")
            .expect("the window was made");
        Self {
            parts,
            focused,
            handle: Some(handle),
        }
    }

    fn focus(&self, child: Hwnd) {
        // SAFETY: plain values; the window thread reads this posted message in its own loop.
        unsafe {
            PostThreadMessageW(
                self.parts.thread,
                WM_FOCUS,
                WPARAM(child.cast_unsigned()),
                LPARAM(0),
            )
        }
        .expect("the focus message was posted");
        assert!(
            self.focused
                .recv_timeout(Duration::from_secs(5))
                .expect("the window thread answered the focus request"),
            "the requested edit must have keyboard focus"
        );
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: plain values; the window thread's loop ends on WM_QUIT.
        let _ = unsafe { PostThreadMessageW(self.parts.thread, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve(ready: &Sender<Result<Parts, String>>, focus_tx: &Sender<bool>) {
    // SAFETY: the handle of this test's own module.
    let instance = match unsafe { GetModuleHandleW(None) } {
        Ok(instance) => instance,
        Err(error) => {
            let _ = ready.send(Err(error.to_string()));
            return;
        }
    };
    let class = w!("ThalviFieldProbe");
    let description = WNDCLASSW {
        lpfnWndProc: Some(procedure),
        hInstance: instance.into(),
        lpszClassName: class,
        ..Default::default()
    };
    // SAFETY: `description` outlives the call and names a static class. A second registration
    // fails harmlessly and leaves the first class in place.
    unsafe { RegisterClassW(&raw const description) };
    // SAFETY: a top-level window of the class registered above, owned by this thread.
    let top = match unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("field probe"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            320,
            200,
            None,
            None,
            Some(instance.into()),
            None,
        )
    } {
        Ok(top) => top,
        Err(error) => {
            let _ = ready.send(Err(error.to_string()));
            return;
        }
    };
    let edit = |style, parent| {
        // SAFETY: a child edit of this thread's live top-level window.
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("Edit"),
                w!(""),
                WS_CHILD | WS_VISIBLE | style,
                10,
                10,
                200,
                24,
                Some(parent),
                None,
                Some(instance.into()),
                None,
            )
        }
    };
    let (plain, password) = match (
        edit(WINDOW_STYLE(ES_MULTILINE as u32), top),
        edit(WINDOW_STYLE(ES_PASSWORD as u32), top),
    ) {
        (Ok(plain), Ok(password)) => (plain, password),
        (Err(error), _) | (_, Err(error)) => {
            let _ = ready.send(Err(error.to_string()));
            return;
        }
    };
    // SAFETY: a window this thread just made.
    let _ = unsafe { ShowWindow(top, SW_SHOW) };
    // SAFETY: takes no arguments.
    let thread = unsafe { GetCurrentThreadId() };
    let mut message = MSG::default();
    // SAFETY: `message` is a valid MSG; PeekMessageW creates the thread's queue.
    let _ = unsafe { PeekMessageW(&raw mut message, None, 0, 0, PM_NOREMOVE) };
    let _ = ready.send(Ok(Parts {
        thread,
        top: top.0 as isize,
        plain: plain.0 as isize,
        password: password.0 as isize,
    }));
    // SAFETY: `message` is a valid MSG; GetMessageW returns 0 on WM_QUIT.
    while unsafe { GetMessageW(&raw mut message, None, 0, 0) }.0 > 0 {
        if message.message == WM_FOCUS && message.hwnd.is_invalid() {
            let child = HWND(message.wParam.0 as *mut c_void);
            // SAFETY: both handles are windows this thread owns and has just read.
            let focused = unsafe {
                let _ = SetForegroundWindow(top);
                let _ = SetFocus(Some(child));
                GetForegroundWindow() == top && GetFocus() == child
            };
            let _ = focus_tx.send(focused);
        } else {
            // SAFETY: a message this thread's queue just returned.
            unsafe { DispatchMessageW(&raw const message) };
        }
    }
    // SAFETY: the windows belong to this thread and its loop has ended.
    let _ = unsafe { DestroyWindow(top) };
}

// SAFETY: answers only the default handling of messages sent to this test's windows.
unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: the arguments Windows passed to this procedure, for a live window.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

struct BoundFocus(Hwnd);

impl Focus for BoundFocus {
    fn foreground(&self) -> Option<Hwnd> {
        Some(self.0)
    }
}

#[test]
fn real_ui_automation_reads_an_edit_and_refuses_a_password_edit() {
    struct Stop;
    impl Drop for Stop {
        fn drop(&mut self) {
            listen(false);
        }
    }
    listen(true);
    let _stop = Stop;
    let window = Window::start();
    // SAFETY: both edits are alive on the running window thread for the whole test.
    unsafe {
        SetWindowTextW(
            HWND(window.parts.plain as *mut c_void),
            &HSTRING::from("before\r\ncyber x2 after"),
        )
        .expect("the plain edit took its text");
        SetWindowTextW(
            HWND(window.parts.password as *mut c_void),
            &HSTRING::from("hunter2-do-not-read"),
        )
        .expect("the password edit took its text");
    }
    window.focus(window.parts.plain);
    // A cold UI Automation client needs its own setup budget before the probe starts.
    let Ok(Some(focused)) = Uia.focused(Instant::now() + Duration::from_secs(5)) else {
        panic!("UI Automation did not report fixture focus within the setup deadline");
    };
    assert_eq!(
        focused.root,
        Some(window.parts.top),
        "UI Automation should report focus in the fixture window"
    );
    assert!(
        !focused.protected,
        "the fixture's plain edit should be unprotected"
    );
    drop(focused);
    let focus: Arc<dyn Focus> = Arc::new(BoundFocus(window.parts.top));
    let probe = arm_with(
        Arc::new(Uia),
        Arc::clone(&focus),
        window.parts.top,
        "notepad.exe".to_owned(),
    );
    let mut field = probe
        .field("before\ncyber x2")
        .expect("the plain edit was found");
    assert_eq!(
        field.text().expect("the plain edit's text was read"),
        "before\ncyber x2 after"
    );

    window.focus(window.parts.password);
    // SAFETY: the plain edit is alive on the running window thread.
    unsafe {
        SetWindowTextW(
            HWND(window.parts.plain as *mut c_void),
            &HSTRING::from("before Cybrex2 after"),
        )
        .expect("the plain edit took its changed text");
    }
    assert_eq!(
        field.text().expect("the held plain edit was read again"),
        "before Cybrex2 after",
        "focus moving to another control cannot change the held field"
    );
    let probe = arm_with(
        Arc::new(Uia),
        focus,
        window.parts.top,
        "notepad.exe".to_owned(),
    );
    let mut field = probe
        .field("cyber x2")
        .expect("the password edit was refused without a text read");
    assert_eq!(
        field.text(),
        Err(FieldEnd::Protected),
        "the password edit's text was never requested"
    );
}
