//! Windows field probe: finds the text field that received a paste through UI Automation.

#![expect(
    unsafe_code,
    reason = "platform: UI Automation and Win32 window calls need FFI; each block states its safety conditions"
)]

use std::ffi::c_void;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ::windows::Win32::Foundation::HWND;
use ::windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use ::windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomation2, IUIAutomationElement, IUIAutomationTextPattern,
    IUIAutomationValuePattern, UIA_TextPatternId, UIA_ValuePatternId,
};
use ::windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, IsWindow};
use ::windows::core::{IUnknown, Interface};

use super::{Hwnd, Win32};
use crate::learn::{Field, FieldEnd, FieldLimit, FieldProbe};

/// The wait for a focused element after the paste, kept off the paste path.
const WAIT: Duration = Duration::from_secs(1);
/// The same cap the Hyprland probe uses.
const MAX_CHARS: usize = 20_000;
/// No UI Automation call may hang the watch past this many milliseconds.
const TIMEOUT_MS: u32 = 1_000;
/// How often a probe looks for a focused element before its wait ends.
const POLL: Duration = Duration::from_millis(20);
/// Advice for Windows users; unlike Linux, no renderer flags help here.
const HINT: &str = "Windows will not share text from an app running with more permissions than \
                    Thalvi, such as an administrator window.";

/// The focused element, read without asking for any of its text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Focused {
    root: Option<Hwnd>,
    protected: bool,
}

/// What a watch asks Windows for. Arming a probe touches none of it.
trait Automation: Send + Sync + 'static {
    /// Whether a UI Automation client can be made at all.
    fn available(&self) -> bool;
    /// The focused element, waited for until `until`; never reads text.
    fn focused(&self, since: Instant, until: Instant) -> Option<Focused>;
    /// Whether `window` still exists.
    fn alive(&self, window: Hwnd) -> bool;
    /// The focused element's text in `window`, asking for at most `max` characters.
    fn text(&self, window: Hwnd, max: usize) -> Result<String, FieldEnd>;
}

/// Whether the bound window still has the keyboard, checked without UI Automation.
trait Focus: Send + Sync + 'static {
    fn foreground(&self) -> Option<Hwnd>;
}

/// One UI Automation client, made on the calling thread and bounded by its timeouts.
fn session<T>(work: impl FnOnce(&IUIAutomation) -> Result<T, FieldEnd>) -> Result<T, FieldEnd> {
    struct Apartment;

    impl Apartment {
        fn enter() -> Option<Self> {
            // SAFETY: nothing is reserved, and this thread uses COM outside a window's message loop.
            unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
                .ok()
                .ok()?;
            Some(Self)
        }
    }

    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: this undoes the one successful initialisation on this thread, exactly once.
            unsafe { CoUninitialize() };
        }
    }

    let _apartment = Apartment::enter().ok_or(FieldEnd::Unreadable)?;
    // SAFETY: CUIAutomation is the documented local client, and no outer object is aggregated.
    let automation: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation, None::<&IUnknown>, CLSCTX_ALL) }
            .map_err(|_| FieldEnd::Unreadable)?;
    let bounded: IUIAutomation2 = automation.cast().map_err(|_| FieldEnd::Unreadable)?;
    // SAFETY: plain timeouts on the client made above; they stop a hung app blocking a read.
    unsafe {
        bounded
            .SetConnectionTimeout(TIMEOUT_MS)
            .map_err(|_| FieldEnd::Unreadable)?;
        bounded
            .SetTransactionTimeout(TIMEOUT_MS)
            .map_err(|_| FieldEnd::Unreadable)?;
    }
    work(&automation)
}

/// The top-level window of `element`, by its native handle or the control-view parent chain.
fn root_of(automation: &IUIAutomation, element: &IUIAutomationElement) -> Option<Hwnd> {
    // SAFETY: the walker belongs to the client made on this thread and outlives the walk.
    let walker = unsafe { automation.ControlViewWalker() }.ok()?;
    let mut current = element.clone();
    for _ in 0..16 {
        // SAFETY: `current` is a live element from this client; the property only reads its state.
        if let Ok(handle) = unsafe { current.CurrentNativeWindowHandle() }
            && !handle.is_invalid()
        {
            // SAFETY: UIA reported this window handle; GetAncestor only reads window state.
            let root = unsafe { GetAncestor(handle, GA_ROOT) };
            return Some(root.0 as isize);
        }
        // SAFETY: both interfaces are live on this thread for the whole call.
        let Ok(parent) = (unsafe { walker.GetParentElement(&current) }) else {
            return None;
        };
        current = parent;
    }
    None
}

/// Whether the element refuses text. An unreadable property is treated as a refusal.
fn protected(element: &IUIAutomationElement) -> bool {
    // SAFETY: a live element from this client; the property only reads its state.
    unsafe { element.CurrentIsPassword() }
        .map(|answer| answer.as_bool())
        .unwrap_or(true)
}

struct Uia;

impl Automation for Uia {
    fn available(&self) -> bool {
        session(|_| Ok(())).is_ok()
    }

    fn focused(&self, _since: Instant, until: Instant) -> Option<Focused> {
        loop {
            if let Ok(found) = session(|automation| {
                // SAFETY: the client is live on this thread for the whole call.
                let element =
                    unsafe { automation.GetFocusedElement() }.map_err(|_| FieldEnd::Unreadable)?;
                Ok(Focused {
                    root: root_of(automation, &element),
                    protected: protected(&element),
                })
            }) {
                return Some(found);
            }
            if Instant::now() >= until {
                return None;
            }
            std::thread::sleep(POLL);
        }
    }

    fn alive(&self, window: Hwnd) -> bool {
        // SAFETY: a plain handle; IsWindow only reads Windows' window state.
        unsafe { IsWindow(Some(HWND(window as *mut c_void))) }.as_bool()
    }

    fn text(&self, window: Hwnd, max: usize) -> Result<String, FieldEnd> {
        let limit = i32::try_from(max).map_err(|_| FieldEnd::Unreadable)?;
        session(|automation| {
            // SAFETY: the client is live on this thread for the whole call.
            let element =
                unsafe { automation.GetFocusedElement() }.map_err(|_| FieldEnd::Unreadable)?;
            if root_of(automation, &element) != Some(window) || protected(&element) {
                return Err(FieldEnd::Unreadable);
            }
            // SAFETY: the element is live; a missing pattern is an error, never a text request.
            if let Ok(text) = unsafe {
                element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
            }
            .and_then(|pattern| unsafe { pattern.DocumentRange() })
            .and_then(|range| unsafe { range.GetText(limit) })
            {
                return Ok(text.to_string());
            }
            // SAFETY: the element is live; the Value pattern answers controls without a document.
            let value = unsafe {
                element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            }
            .map_err(|_| FieldEnd::Unreadable)?;
            // SAFETY: the pattern came from the element above and is live for this call.
            let text = unsafe { value.CurrentValue() }.map_err(|_| FieldEnd::Unreadable)?;
            Ok(text.to_string())
        })
    }
}

/// The host's window focus, read through the Win32 seam it already uses.
pub(super) struct WindowFocus<A: Win32>(Arc<A>);

impl<A: Win32> WindowFocus<A> {
    pub(super) fn new(api: Arc<A>) -> Self {
        Self(api)
    }
}

impl<A: Win32 + 'static> Focus for WindowFocus<A> {
    fn foreground(&self) -> Option<Hwnd> {
        self.0.foreground()
    }
}

fn arm_with(
    automation: Arc<dyn Automation>,
    focus: Arc<dyn Focus>,
    window: Hwnd,
    app: String,
    since: Instant,
) -> Box<dyn FieldProbe> {
    Box::new(Armed {
        automation,
        focus,
        window,
        app,
        since,
    })
}

/// A probe armed just before a paste. It stores the window and the time; no UIA work happens here.
struct Armed {
    automation: Arc<dyn Automation>,
    focus: Arc<dyn Focus>,
    window: Hwnd,
    app: String,
    since: Instant,
}

impl FieldProbe for Armed {
    fn field(self: Box<Self>, pasted: &str) -> Result<Box<dyn Field>, FieldLimit> {
        let not_shared = || FieldLimit::NotSharedWithHint {
            app: self.app.clone(),
            hint: HINT,
        };
        if !self.automation.available() {
            return Err(FieldLimit::NoAccessibility);
        }
        let Some(focused) = self.automation.focused(self.since, self.since + WAIT) else {
            return Err(not_shared());
        };
        if focused.root != Some(self.window) {
            return Err(not_shared());
        }
        let protected = focused.protected;
        if !protected
            && !matches!(
                self.automation.text(self.window, MAX_CHARS + 1),
                Ok(text) if text.contains(pasted)
            )
        {
            return Err(not_shared());
        }
        Ok(Box::new(FieldAt {
            automation: Arc::clone(&self.automation),
            focus: Arc::clone(&self.focus),
            window: self.window,
            protected,
            left: false,
        }))
    }
}

/// The field that received the paste, read on demand off the paste path.
/// Once focus leaves the bound window, one more read returns the field as the user left it, then
/// [`FieldEnd::FocusLeft`].
struct FieldAt {
    automation: Arc<dyn Automation>,
    focus: Arc<dyn Focus>,
    window: Hwnd,
    protected: bool,
    left: bool,
}

impl Field for FieldAt {
    fn text(&mut self) -> Result<String, FieldEnd> {
        if self.focus.foreground() != Some(self.window) {
            if self.left {
                return Err(FieldEnd::FocusLeft);
            }
            self.left = true;
        }
        if !self.automation.alive(self.window) {
            return Err(FieldEnd::Closed);
        }
        if self.protected {
            return Err(FieldEnd::Protected);
        }
        let text = self.automation.text(self.window, MAX_CHARS + 1)?;
        if text.chars().count() > MAX_CHARS {
            return Err(FieldEnd::Unreadable);
        }
        Ok(text)
    }
}

/// Arms a watch of the focused field in `window`, without touching UI Automation on the caller.
pub(super) fn probe<A: Win32 + 'static>(
    api: Arc<A>,
    window: Hwnd,
    app: String,
) -> Box<dyn FieldProbe> {
    arm_with(
        Arc::new(Uia),
        Arc::new(WindowFocus::new(api)),
        window,
        app,
        Instant::now(),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    const TARGET: Hwnd = 42;
    const OTHER: Hwnd = 43;

    fn found() -> Focused {
        Focused {
            root: Some(TARGET),
            protected: false,
        }
    }

    struct Fake {
        state: Mutex<FakeState>,
        reads: Arc<AtomicUsize>,
    }

    #[derive(Default)]
    struct FakeState {
        available: bool,
        focused: Vec<Focused>,
        alive: bool,
        texts: Vec<Result<String, FieldEnd>>,
    }

    impl Fake {
        fn new(texts: Vec<Result<String, FieldEnd>>) -> Self {
            Self {
                state: Mutex::new(FakeState {
                    available: true,
                    focused: vec![found()],
                    alive: true,
                    texts,
                }),
                reads: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    impl Automation for Fake {
        fn available(&self) -> bool {
            self.state.lock().expect("no poison").available
        }

        fn focused(&self, since: Instant, until: Instant) -> Option<Focused> {
            assert_eq!(until - since, WAIT, "the probe waits at most one second");
            let mut state = self.state.lock().expect("no poison");
            if state.focused.is_empty() {
                None
            } else {
                Some(state.focused.remove(0))
            }
        }

        fn alive(&self, window: Hwnd) -> bool {
            assert_eq!(window, TARGET, "the field watches its bound window");
            self.state.lock().expect("no poison").alive
        }

        fn text(&self, window: Hwnd, max: usize) -> Result<String, FieldEnd> {
            assert_eq!(window, TARGET, "the field reads its bound window");
            assert_eq!(max, MAX_CHARS + 1, "reads are capped before logging");
            self.reads.fetch_add(1, Ordering::Relaxed);
            let mut state = self.state.lock().expect("no poison");
            assert!(
                !state.texts.is_empty(),
                "the fake was asked for more text than this row allows"
            );
            state.texts.remove(0)
        }
    }

    #[derive(Default)]
    struct FakeFocus(Mutex<Option<Hwnd>>);

    impl FakeFocus {
        fn set(&self, foreground: Option<Hwnd>) {
            *self.0.lock().expect("no poison") = foreground;
        }
    }

    impl Focus for FakeFocus {
        fn foreground(&self) -> Option<Hwnd> {
            *self.0.lock().expect("no poison")
        }
    }

    struct Row {
        name: &'static str,
        available: bool,
        focused: Vec<Focused>,
        foreground: Option<Hwnd>,
        alive: bool,
        texts: Vec<Result<String, FieldEnd>>,
        limit: Option<FieldLimit>,
        reads: Vec<Result<String, FieldEnd>>,
    }

    fn ordinary() -> Row {
        Row {
            name: "",
            available: true,
            focused: vec![found()],
            foreground: Some(TARGET),
            alive: true,
            texts: Vec::new(),
            limit: None,
            reads: Vec::new(),
        }
    }

    #[test]
    fn the_probe_selects_the_pasted_field_and_every_refusal_has_its_own_outcome() {
        let pasted = "cyber x2";
        let shared = format!("before {pasted} after");
        let edited = "before Cybrex2 after".to_owned();
        let not_shared = || FieldLimit::NotSharedWithHint {
            app: "notepad.exe".to_owned(),
            hint: HINT,
        };
        let cases = vec![
            Row {
                name: "the field with the paste is found",
                texts: vec![Ok(shared.clone())],
                reads: vec![Ok(shared.clone())],
                ..ordinary()
            },
            Row {
                name: "focus in another window shares no text",
                focused: vec![Focused {
                    root: Some(OTHER),
                    protected: false,
                }],
                limit: Some(not_shared()),
                ..ordinary()
            },
            Row {
                name: "an element without text shares nothing",
                texts: vec![Err(FieldEnd::Unreadable)],
                limit: Some(not_shared()),
                ..ordinary()
            },
            Row {
                name: "text without the paste is not the field",
                texts: vec![Ok("nothing pasted here".to_owned())],
                limit: Some(not_shared()),
                ..ordinary()
            },
            Row {
                name: "no UI Automation client is available",
                available: false,
                limit: Some(FieldLimit::NoAccessibility),
                ..ordinary()
            },
            // High risk: #875 - a password field must be refused before any text request.
            Row {
                name: "a password field is protected without a text request",
                focused: vec![Focused {
                    root: Some(TARGET),
                    protected: true,
                }],
                reads: vec![Err(FieldEnd::Protected)],
                ..ordinary()
            },
            Row {
                name: "focus leaving is read once more, then ends",
                foreground: Some(OTHER),
                texts: vec![Ok(shared.clone()), Ok(edited.clone())],
                reads: vec![Ok(edited), Err(FieldEnd::FocusLeft)],
                ..ordinary()
            },
            Row {
                name: "a window that is gone is closed",
                alive: false,
                texts: vec![Ok(shared.clone())],
                reads: vec![Err(FieldEnd::Closed)],
                ..ordinary()
            },
            Row {
                name: "a failed read is unreadable",
                texts: vec![Ok(shared.clone()), Err(FieldEnd::Unreadable)],
                reads: vec![Err(FieldEnd::Unreadable)],
                ..ordinary()
            },
            Row {
                name: "text over the cap is unreadable",
                texts: vec![
                    Ok(format!("{} {pasted}", "x".repeat(MAX_CHARS))),
                    Ok(format!("{} {pasted}", "x".repeat(MAX_CHARS))),
                ],
                reads: vec![Err(FieldEnd::Unreadable)],
                ..ordinary()
            },
        ];
        for row in cases {
            let fake = Fake::new(row.texts.clone());
            let reads = Arc::clone(&fake.reads);
            let focus = Arc::new(FakeFocus::default());
            focus.set(row.foreground);
            fake.state.lock().expect("no poison").available = row.available;
            fake.state.lock().expect("no poison").focused = row.focused.clone();
            fake.state.lock().expect("no poison").alive = row.alive;
            let probe = arm_with(
                Arc::new(fake),
                focus,
                TARGET,
                "notepad.exe".to_owned(),
                Instant::now(),
            );
            let resolved = match (probe.field(pasted), row.limit) {
                (Ok(field), None) => Some(field),
                (Err(actual), Some(want)) => {
                    assert_eq!(actual, want, "{}", row.name);
                    None
                }
                (Ok(_), Some(want)) => {
                    panic!("{}: a field was found instead of {want:?}", row.name)
                }
                (Err(actual), None) => panic!("{}: {actual:?}", row.name),
            };
            if let Some(mut field) = resolved {
                let actual: Vec<_> = row.reads.iter().map(|_| field.text()).collect();
                assert_eq!(actual, row.reads, "{}", row.name);
            }
            assert_eq!(
                reads.load(Ordering::Relaxed),
                row.texts.len(),
                "{}: text requests",
                row.name
            );
        }
    }
}

#[cfg(test)]
mod live {
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::thread::JoinHandle;

    use ::windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use ::windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use ::windows::Win32::System::Threading::GetCurrentThreadId;
    use ::windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    use ::windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, ES_PASSWORD, GetMessageW,
        MSG, PostThreadMessageW, RegisterClassW, SW_SHOW, SetForegroundWindow, SetWindowTextW,
        ShowWindow, WINDOW_STYLE, WM_APP, WM_QUIT, WNDCLASSW, WS_CHILD, WS_OVERLAPPEDWINDOW,
        WS_VISIBLE,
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
        focused: Receiver<()>,
        handle: Option<JoinHandle<()>>,
    }

    impl Window {
        fn start() -> Self {
            let (ready_tx, ready_rx) = mpsc::channel();
            let (focus_tx, focused) = mpsc::channel();
            let handle = std::thread::Builder::new()
                .name("thalvi-field-test".to_owned())
                .spawn(move || serve(ready_tx, focus_tx))
                .expect("the window thread starts");
            let parts = ready_rx
                .recv()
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
                    WPARAM(child as usize),
                    LPARAM(0),
                )
            }
            .expect("the focus message was posted");
            self.focused
                .recv()
                .expect("the window thread focused the child");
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

    fn serve(ready: Sender<Result<Parts, String>>, focus_tx: Sender<()>) {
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
                Default::default(),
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
                    Default::default(),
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
            edit(WINDOW_STYLE(0), top),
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
        let _ = ready.send(Ok(Parts {
            thread,
            top: top.0 as isize,
            plain: plain.0 as isize,
            password: password.0 as isize,
        }));
        let mut message = MSG::default();
        // SAFETY: `message` is a valid MSG; GetMessageW returns 0 on WM_QUIT.
        while unsafe { GetMessageW(&raw mut message, None, 0, 0) }.0 > 0 {
            if message.message == WM_FOCUS && message.hwnd.is_invalid() {
                // SAFETY: the posted handle names one of this thread's live windows.
                let child = HWND(message.wParam.0 as *mut c_void);
                // SAFETY: both handles are windows this thread owns and has just read.
                unsafe {
                    let _ = SetForegroundWindow(top);
                    let _ = SetFocus(Some(child));
                }
                let _ = focus_tx.send(());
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
        let window = Window::start();
        // SAFETY: both edits are alive on the running window thread for the whole test.
        unsafe {
            SetWindowTextW(
                HWND(window.parts.plain as *mut c_void),
                &HSTRING::from("before cyber x2 after"),
            )
            .expect("the plain edit took its text");
            SetWindowTextW(
                HWND(window.parts.password as *mut c_void),
                &HSTRING::from("hunter2-do-not-read"),
            )
            .expect("the password edit took its text");
        }
        window.focus(window.parts.plain);
        let focus: Arc<dyn Focus> = Arc::new(BoundFocus(window.parts.top));
        let probe = arm_with(
            Arc::new(Uia),
            Arc::clone(&focus),
            window.parts.top,
            "notepad.exe".to_owned(),
            Instant::now(),
        );
        let mut field = probe.field("cyber x2").expect("the plain edit was found");
        assert_eq!(
            field.text().expect("the plain edit's text was read"),
            "before cyber x2 after"
        );

        window.focus(window.parts.password);
        let probe = arm_with(
            Arc::new(Uia),
            focus,
            window.parts.top,
            "notepad.exe".to_owned(),
            Instant::now(),
        );
        let mut field = probe
            .field("cyber x2")
            .expect("the password edit was refused without a text read");
        assert_eq!(field.text(), Err(FieldEnd::Protected));
    }
}
