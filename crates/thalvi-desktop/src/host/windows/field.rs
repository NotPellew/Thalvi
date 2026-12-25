//! Windows UI Automation reads: the text field that received a paste, and an open menu's selection.

#![expect(
    unsafe_code,
    reason = "platform: UI Automation and Win32 window calls need FFI; each block states its safety conditions"
)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ::windows::Win32::Foundation::HWND;
use ::windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use ::windows::Win32::System::Variant::VARIANT;
use ::windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationElement,
    IUIAutomationSelectionItemPattern, IUIAutomationTextPattern, IUIAutomationValuePattern,
    TreeScope_Descendants, UIA_ListControlTypeId, UIA_ListItemControlTypeId, UIA_NamePropertyId,
    UIA_SelectionItemPatternId, UIA_TextPatternId, UIA_ValuePatternId,
};
use ::windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, IsWindow};
use ::windows::core::{BOOL, IUnknown, Interface};

use super::{Hwnd, Win32};
use crate::host::plain_breaks;
use crate::learn::{Field, FieldEnd, FieldLimit, FieldProbe};

/// The wait for a focused element after the paste, kept off the paste path.
const WAIT: Duration = Duration::from_secs(1);
/// The same cap the Hyprland probe uses.
const MAX_CHARS: u16 = 20_000;
/// No UI Automation call may hang the watch past this many milliseconds.
const TIMEOUT_MS: u32 = 1_000;
/// How often a probe looks for a focused element before its wait ends.
const POLL: Duration = Duration::from_millis(20);
/// A reply that does not come back within this long ends the read as unreadable.
const REPLY: Duration = Duration::from_millis(1_250);
/// Both reasons a Windows app shares no text, without the Linux-only advice.
const HINT: &str =
    "Some apps don't share their text, and Windows blocks reading apps that run as administrator.";

/// One probed element, held for the whole watch; no text is read until asked.
trait Element: Send + Sync + 'static {
    fn text(&self, until: Instant) -> Result<String, FieldEnd>;
}

/// The element's text with the line breaks pasted text has: fields answer with CRLF or CR.
fn plain_text(element: &dyn Element, until: Instant) -> Result<String, FieldEnd> {
    element.text(until).map(|text| plain_breaks(&text))
}

/// The focused element, checked before any of its text is requested.
struct Focused {
    root: Option<Hwnd>,
    protected: bool,
    element: Box<dyn Element>,
}

/// The UI Automation seam. Arming a probe touches none of it.
trait Automation: Send + Sync + 'static {
    /// The focused element by `until`; never reads its text.
    fn focused(&self, until: Instant) -> Result<Option<Focused>, NoClient>;
    /// Whether `window` still exists.
    fn alive(&self, window: Hwnd) -> bool;
}

struct NoClient;

/// Whether the bound window still has the keyboard, checked without UI Automation.
trait Focus: Send + Sync + 'static {
    fn foreground(&self) -> Option<Hwnd>;
}

type Reply<T> = SyncSender<T>;

/// What a watch asks the UI Automation thread for. No text crosses into a log or an error.
enum Request {
    Focused {
        until: Instant,
        reply: Reply<Option<Found>>,
    },
    Text {
        id: usize,
        until: Instant,
        reply: Reply<Result<String, FieldEnd>>,
    },
    Release(usize),
    Stop,
}

/// What the probe needs to know about the held element, and its key in the thread's map.
struct Found {
    root: Option<Hwnd>,
    protected: bool,
    id: usize,
}

#[derive(Clone)]
struct Client(Sender<Request>);

impl Client {
    /// Asks the UI Automation thread and gives up rather than waiting forever on a hung app.
    fn ask<T>(
        &self,
        until: Instant,
        make: impl FnOnce(Reply<T>) -> Request,
    ) -> Result<T, RecvTimeoutError> {
        let (reply, received) = mpsc::sync_channel(0);
        self.0
            .send(make(reply))
            .map_err(|_| RecvTimeoutError::Disconnected)?;
        received.recv_timeout(until.saturating_duration_since(Instant::now()))
    }
}

static CLIENT: Mutex<Option<Client>> = Mutex::new(None);

fn client() -> Option<Client> {
    CLIENT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Starts or stops the UI Automation thread when learning switches. Only the spawn or the message
/// happens here; COM and every UI Automation call belong to the thread.
pub(super) fn listen(on: bool) {
    let mut slot = CLIENT.lock().unwrap_or_else(PoisonError::into_inner);
    if on {
        if slot.is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        if std::thread::Builder::new()
            .name("thalvi-uia".to_owned())
            .spawn(move || serve(receiver))
            .is_err()
        {
            return;
        }
        *slot = Some(Client(sender));
    } else if let Some(client) = slot.take() {
        let _ = client.0.send(Request::Stop);
    }
}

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

/// The top-level window of `element`, by its native handle or the control-view parent chain.
fn root_of(
    automation: &IUIAutomation,
    element: &IUIAutomationElement,
    until: Instant,
) -> Option<Hwnd> {
    let mut current = element.clone();
    let mut walker = None;
    for _ in 0..16 {
        if Instant::now() >= until {
            break;
        }
        // SAFETY: `current` is a live element from this client; the property only reads its state.
        if let Ok(handle) = unsafe { current.CurrentNativeWindowHandle() }
            && !handle.is_invalid()
        {
            // SAFETY: UIA reported this window handle; GetAncestor only reads window state.
            let root = unsafe { GetAncestor(handle, GA_ROOT) };
            return (!root.is_invalid()).then_some(root.0 as isize);
        }
        let walker = match &walker {
            Some(walker) => walker,
            // SAFETY: the walker belongs to the client made on this thread.
            None => walker.insert(unsafe { automation.ControlViewWalker() }.ok()?),
        };
        // SAFETY: both interfaces are live on this thread for the whole call.
        current = unsafe { walker.GetParentElement(&current) }.ok()?;
    }
    None
}

fn protected(element: &IUIAutomationElement) -> Result<bool, FieldEnd> {
    // SAFETY: a live element from this client; the property only reads its state.
    unsafe { element.CurrentIsPassword() }
        .map(BOOL::as_bool)
        .map_err(|_| FieldEnd::Unreadable)
}

/// The held element's whole text: the document range when there is one, else the value.
fn read_text(element: &IUIAutomationElement, until: Instant) -> Result<String, FieldEnd> {
    if Instant::now() >= until {
        return Err(FieldEnd::Unreadable);
    }
    if protected(element)? {
        return Err(FieldEnd::Protected);
    }
    if Instant::now() >= until {
        return Err(FieldEnd::Unreadable);
    }
    // SAFETY: the element is live; a missing pattern is an error, never a text request.
    let range =
        unsafe { element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) }
            .ok()
            .and_then(|pattern| {
                // SAFETY: the pattern came from the element above and is live for this call.
                unsafe { pattern.DocumentRange() }.ok()
            });
    let text = if let Some(range) = range {
        // SAFETY: the range came from the live pattern; the cap leaves room for UTF-16 pairs.
        unsafe { range.GetText(i32::from(MAX_CHARS) * 2 + 1) }.map_err(|_| FieldEnd::Unreadable)?
    } else {
        if Instant::now() >= until {
            return Err(FieldEnd::Unreadable);
        }
        // SAFETY: the element is live; the Value pattern answers controls without a document.
        let value =
            unsafe { element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }
                .map_err(|_| FieldEnd::Unreadable)?;
        // SAFETY: the pattern came from the element above and is live for this call.
        unsafe { value.CurrentValue() }.map_err(|_| FieldEnd::Unreadable)?
    };
    Ok(text.to_string())
}

/// The field a watch reads. A control with its own window is found again from that window on each
/// read, because an element held across edits can keep returning the text it had when found.
enum Held {
    Window(HWND),
    Element(IUIAutomationElement),
}

impl Held {
    fn of(element: IUIAutomationElement) -> Self {
        // SAFETY: a live element from this client; the property only reads its state.
        match unsafe { element.CurrentNativeWindowHandle() } {
            Ok(window) if !window.is_invalid() => Self::Window(window),
            _ => Self::Element(element),
        }
    }

    fn text(&self, automation: &IUIAutomation, until: Instant) -> Result<String, FieldEnd> {
        match self {
            Self::Window(window) => {
                // SAFETY: a plain handle; a window that is gone fails the call instead of reading.
                let element = unsafe { automation.ElementFromHandle(*window) }
                    .map_err(|_| FieldEnd::Unreadable)?;
                read_text(&element, until)
            }
            Self::Element(element) => read_text(element, until),
        }
    }
}

/// A UI Automation client on this thread's apartment whose calls give up after `timeout_ms`.
fn bounded_automation(timeout_ms: u32) -> Option<IUIAutomation> {
    // SAFETY: CUIAutomation8 is the documented local client that implements IUIAutomation2; no outer
    // object is aggregated.
    let automation: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation8, None::<&IUnknown>, CLSCTX_ALL) }.ok()?;
    let bounded = automation.cast::<IUIAutomation2>().ok()?;
    // SAFETY: plain timeouts on the client made above; they stop a hung app blocking a read.
    unsafe {
        bounded
            .SetConnectionTimeout(timeout_ms)
            .and_then(|()| bounded.SetTransactionTimeout(timeout_ms))
    }
    .ok()?;
    Some(automation)
}

/// No menu read may hang a poll past this many milliseconds.
const MENU_TIMEOUT_MS: u32 = 250;

/// Runs `read` on a fresh thread in its own multithreaded apartment: a pool thread may already be
/// single-threaded, as cpal leaves every thread that plays a cue.
fn in_apartment<T: Send>(read: impl FnOnce() -> Option<T> + Send) -> Option<T> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let _apartment = Apartment::enter()?;
                read()
            })
            .join()
            .ok()
            .flatten()
    })
}

/// The name of the selected list item in `window`'s list named `list`.
pub(super) fn selected(window: Hwnd, list: &str) -> Option<String> {
    in_apartment(|| selected_here(window, list))
}

fn selected_here(window: Hwnd, list: &str) -> Option<String> {
    let automation = bounded_automation(MENU_TIMEOUT_MS)?;
    // SAFETY: the handle is only read; UI Automation fails cleanly for a window that is gone.
    let root = unsafe { automation.ElementFromHandle(HWND(window as *mut c_void)) }.ok()?;
    // SAFETY: the client is live; the VARIANT outlives the call.
    let named =
        unsafe { automation.CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from(list)) }
            .ok()?;
    // SAFETY: the root and condition are live elements of this client.
    let named = unsafe { root.FindAll(TreeScope_Descendants, &named) }.ok()?;
    // SAFETY: `named` is a live array of this client.
    let count = unsafe { named.Length() }.ok()?;
    // Other controls, such as a sidebar button, can share the menu's name.
    let menu = (0..count).find_map(|index| {
        // SAFETY: `index` is below the array's length; the element is only read.
        let element = unsafe { named.GetElement(index) }.ok()?;
        // SAFETY: as above.
        (unsafe { element.CurrentControlType() }.ok()? == UIA_ListControlTypeId).then_some(element)
    })?;
    // SAFETY: the client is live.
    let all = unsafe { automation.CreateTrueCondition() }.ok()?;
    // SAFETY: the menu and condition are live elements of this client; items sit inside groups.
    let items = unsafe { menu.FindAll(TreeScope_Descendants, &all) }.ok()?;
    // SAFETY: `items` is a live array of this client.
    let count = unsafe { items.Length() }.ok()?;
    (0..count).find_map(|index| {
        // SAFETY: `index` is below the array's length.
        let item = unsafe { items.GetElement(index) }.ok()?;
        is_selected_item(&item).then(|| {
            // SAFETY: `item` is a live element of this client.
            unsafe { item.CurrentName() }
                .ok()
                .map(|name| name.to_string())
        })?
    })
}

fn is_selected_item(item: &IUIAutomationElement) -> bool {
    // SAFETY: `item` is a live element; the pattern is only read.
    unsafe {
        item.CurrentControlType()
            .is_ok_and(|kind| kind == UIA_ListItemControlTypeId)
            && item
                .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                    UIA_SelectionItemPatternId,
                )
                .and_then(|pattern| pattern.CurrentIsSelected())
                .is_ok_and(BOOL::as_bool)
    }
}

/// Owns the one COM apartment, client and held elements. It ends when the switch turns off or the
/// request channel closes, and never answers a request from another thread's apartment.
fn serve(requests: Receiver<Request>) {
    let Some(_apartment) = Apartment::enter() else {
        return;
    };
    let Some(automation) = bounded_automation(TIMEOUT_MS) else {
        return;
    };
    let mut held: HashMap<usize, Held> = HashMap::new();
    let mut next = 0;
    for request in requests {
        match request {
            Request::Focused { until, reply } => {
                let found = loop {
                    if Instant::now() >= until {
                        break None;
                    }
                    // SAFETY: the client is live on this thread for the whole call.
                    if let Ok(element) = unsafe { automation.GetFocusedElement() } {
                        let root = root_of(&automation, &element, until);
                        let Ok(protected) = protected(&element) else {
                            break None;
                        };
                        let id = next;
                        next += 1;
                        held.insert(id, Held::of(element));
                        break Some(Found {
                            root,
                            protected,
                            id,
                        });
                    }
                    std::thread::sleep(POLL);
                };
                if let Err(mpsc::SendError(Some(found))) = reply.send(found) {
                    held.remove(&found.id);
                }
            }
            Request::Text { id, until, reply } => {
                let text = held
                    .get(&id)
                    .ok_or(FieldEnd::Unreadable)
                    .and_then(|field| field.text(&automation, until));
                let _ = reply.send(text);
            }
            Request::Release(id) => {
                held.remove(&id);
            }
            Request::Stop => break,
        }
    }
}

/// The UI Automation seam, reached only over the client thread's channel.
struct Uia;

impl Automation for Uia {
    fn focused(&self, until: Instant) -> Result<Option<Focused>, NoClient> {
        let client = client().ok_or(NoClient)?;
        match client.ask(until, |reply| Request::Focused { until, reply }) {
            Ok(Some(found)) => Ok(Some(Focused {
                root: found.root,
                protected: found.protected,
                element: Box::new(UiaElement {
                    client,
                    id: found.id,
                }),
            })),
            Ok(None) | Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(NoClient),
        }
    }

    fn alive(&self, window: Hwnd) -> bool {
        // SAFETY: a plain handle; IsWindow only reads Windows' window state.
        unsafe { IsWindow(Some(HWND(window as *mut c_void))) }.as_bool()
    }
}

/// One element on the UI Automation thread, read there by its key for the whole watch.
struct UiaElement {
    client: Client,
    id: usize,
}

impl Element for UiaElement {
    fn text(&self, until: Instant) -> Result<String, FieldEnd> {
        self.client
            .ask(until, |reply| Request::Text {
                id: self.id,
                until,
                reply,
            })
            .unwrap_or(Err(FieldEnd::Unreadable))
    }
}

impl Drop for UiaElement {
    fn drop(&mut self) {
        let _ = self.client.0.send(Request::Release(self.id));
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
) -> Box<dyn FieldProbe> {
    Box::new(Armed {
        automation,
        focus,
        window,
        app,
    })
}

/// A probe armed just before a paste. UI Automation work starts when it is resolved.
struct Armed {
    automation: Arc<dyn Automation>,
    focus: Arc<dyn Focus>,
    window: Hwnd,
    app: String,
}

impl FieldProbe for Armed {
    fn field(self: Box<Self>, pasted: &str) -> Result<Box<dyn Field>, FieldLimit> {
        let not_shared = || FieldLimit::NotShared {
            app: self.app.clone(),
            hint: HINT,
        };
        let until = Instant::now() + WAIT;
        let focused = match self.automation.focused(until) {
            Ok(Some(focused)) => focused,
            Ok(None) => return Err(not_shared()),
            Err(NoClient) => return Err(FieldLimit::NoAccessibility),
        };
        if focused.root != Some(self.window) {
            return Err(not_shared());
        }
        if !focused.protected
            && !matches!(
                plain_text(focused.element.as_ref(), until),
                Ok(text) if text.contains(pasted)
            )
        {
            return Err(not_shared());
        }
        Ok(Box::new(FieldAt {
            automation: Arc::clone(&self.automation),
            element: focused.element,
            focus: Arc::clone(&self.focus),
            window: self.window,
            protected: focused.protected,
            left: false,
        }))
    }
}

/// The field that received the paste, read on demand off the paste path. It holds the element the
/// probe found, so a different control taking focus cannot change what is read.
/// Once focus leaves the bound window, one more read returns the field as the user left it, then
/// [`FieldEnd::FocusLeft`].
struct FieldAt {
    automation: Arc<dyn Automation>,
    element: Box<dyn Element>,
    focus: Arc<dyn Focus>,
    window: Hwnd,
    protected: bool,
    left: bool,
}

impl Field for FieldAt {
    fn text(&mut self) -> Result<String, FieldEnd> {
        if self.left {
            return Err(FieldEnd::FocusLeft);
        }
        self.left = self.focus.foreground() != Some(self.window);
        if !self.automation.alive(self.window) {
            return Err(FieldEnd::Closed);
        }
        if self.protected {
            return Err(FieldEnd::Protected);
        }
        let text = plain_text(self.element.as_ref(), Instant::now() + REPLY)?;
        if text.chars().count() > usize::from(MAX_CHARS) {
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
    arm_with(Arc::new(Uia), Arc::new(WindowFocus::new(api)), window, app)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::learn::{Spans, Suggestion, suggestions};

    #[test]
    fn a_menu_read_gets_its_own_apartment_on_a_thread_that_played_a_cue() {
        std::thread::spawn(|| {
            // SAFETY: a plain single-threaded initialisation of this test thread, as cpal does.
            unsafe {
                CoInitializeEx(
                    None,
                    ::windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
                )
            }
            .ok()
            .unwrap();
            assert!(
                Apartment::enter().is_none(),
                "the thread is single-threaded"
            );
            assert_eq!(in_apartment(|| Some(7)), Some(7));
        })
        .join()
        .unwrap();
    }

    const TARGET: Hwnd = 42;
    const OTHER: Hwnd = 43;

    #[derive(Default)]
    struct ElementState {
        root: Option<Hwnd>,
        protected: bool,
        texts: Vec<Result<String, FieldEnd>>,
        reads: usize,
    }

    /// An element the fake holds, shared with the field that keeps reading it.
    #[derive(Clone)]
    struct FakeElement(Arc<Mutex<ElementState>>);

    impl FakeElement {
        fn new(case: &ElementCase) -> Self {
            Self(Arc::new(Mutex::new(ElementState {
                root: case.root,
                protected: case.protected,
                texts: case.texts.clone(),
                reads: 0,
            })))
        }

        fn reads(&self) -> usize {
            self.0.lock().expect("no poison").reads
        }
    }

    impl Element for FakeElement {
        fn text(&self, _until: Instant) -> Result<String, FieldEnd> {
            let mut state = self.0.lock().expect("no poison");
            assert!(
                !state.texts.is_empty(),
                "the fake was asked for more text than this row allows"
            );
            state.reads += 1;
            state.texts.remove(0)
        }
    }

    struct ElementCase {
        root: Option<Hwnd>,
        protected: bool,
        texts: Vec<Result<String, FieldEnd>>,
    }

    impl ElementCase {
        fn editable(texts: Vec<Result<String, FieldEnd>>) -> Self {
            Self {
                root: Some(TARGET),
                protected: false,
                texts,
            }
        }
    }

    #[derive(Default)]
    struct FakeState {
        available: bool,
        alive: bool,
        focused: usize,
        elements: Vec<FakeElement>,
    }

    struct Fake(Mutex<FakeState>);

    impl Fake {
        fn new(cases: &[ElementCase]) -> Self {
            let elements: Vec<_> = cases.iter().map(FakeElement::new).collect();
            Self(Mutex::new(FakeState {
                available: true,
                alive: true,
                elements,
                ..FakeState::default()
            }))
        }

        /// Puts a different control in focus without telling the held field.
        fn shift_focus(&self, index: usize) {
            let mut state = self.0.lock().expect("no poison");
            state.focused = index;
        }

        fn reads(&self) -> Vec<usize> {
            self.0
                .lock()
                .expect("no poison")
                .elements
                .iter()
                .map(FakeElement::reads)
                .collect()
        }
    }

    impl Automation for Fake {
        fn focused(&self, _until: Instant) -> Result<Option<Focused>, NoClient> {
            let state = self.0.lock().expect("no poison");
            if !state.available {
                return Err(NoClient);
            }
            let element = state.elements[state.focused].clone();
            let (root, is_protected) = {
                let held = element.0.lock().expect("no poison");
                (held.root, held.protected)
            };
            Ok(Some(Focused {
                root,
                protected: is_protected,
                element: Box::new(element),
            }))
        }

        fn alive(&self, window: Hwnd) -> bool {
            assert_eq!(window, TARGET, "the field watches its bound window");
            self.0.lock().expect("no poison").alive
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
        alive: bool,
        foreground: Option<Hwnd>,
        elements: Vec<ElementCase>,
        shift: Option<usize>,
        limit: Option<FieldLimit>,
        reads: Vec<Result<String, FieldEnd>>,
    }

    fn ordinary() -> Row {
        Row {
            name: "",
            available: true,
            alive: true,
            foreground: Some(TARGET),
            elements: vec![],
            shift: None,
            limit: None,
            reads: Vec::new(),
        }
    }

    /// Runs one row and returns what the watched field read.
    fn check(row: Row, pasted: &str) -> Vec<Result<String, FieldEnd>> {
        let fake = Arc::new(Fake::new(&row.elements));
        {
            let mut state = fake.0.lock().expect("no poison");
            state.available = row.available;
            state.alive = row.alive;
        }
        let focus = Arc::new(FakeFocus::default());
        focus.set(row.foreground);
        let automation: Arc<dyn Automation> = fake.clone();
        let probe = arm_with(automation, focus.clone(), TARGET, "notepad.exe".to_owned());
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
        if let Some(index) = row.shift {
            fake.shift_focus(index);
        }
        let mut actual = Vec::new();
        if let Some(mut field) = resolved {
            actual = row
                .reads
                .iter()
                .map(|_| {
                    let read = field.text();
                    focus.set(Some(TARGET));
                    read
                })
                .collect::<Vec<_>>();
            assert_eq!(actual, row.reads, "{}", row.name);
        }
        let counts = fake.reads();
        assert_eq!(
            counts[0],
            row.elements[0].texts.len(),
            "{}: text requests to the held field",
            row.name
        );
        assert!(
            counts[1..].iter().all(|count| *count == 0),
            "{}: text was requested from a different control",
            row.name
        );
        actual
    }

    fn not_shared(name: &'static str, element: ElementCase) -> Row {
        Row {
            name,
            elements: vec![element],
            limit: Some(FieldLimit::NotShared {
                app: "notepad.exe".to_owned(),
                hint: HINT,
            }),
            ..ordinary()
        }
    }

    #[test]
    fn the_probe_holds_the_pasted_field_and_every_refusal_has_its_own_outcome() {
        let pasted = "cyber x2";
        let shared = format!("before {pasted} after");
        let edited = "before Cybrex2 after".to_owned();
        let at_cap = format!(
            "{} {pasted}",
            "x".repeat(usize::from(MAX_CHARS) - pasted.len() - 1)
        );
        let long = format!("x{at_cap}");
        let cases = vec![
            Row {
                name: "the field with the paste is found",
                elements: vec![ElementCase::editable(vec![
                    Ok(shared.clone()),
                    Ok(at_cap.clone()),
                ])],
                reads: vec![Ok(at_cap)],
                ..ordinary()
            },
            not_shared(
                "focus in another window shares no text",
                ElementCase {
                    root: Some(OTHER),
                    ..ElementCase::editable(vec![])
                },
            ),
            not_shared(
                "an element without text shares nothing",
                ElementCase::editable(vec![Err(FieldEnd::Unreadable)]),
            ),
            not_shared(
                "text without the paste is not the field",
                ElementCase::editable(vec![Ok("nothing pasted here".to_owned())]),
            ),
            Row {
                name: "no UI Automation client is available",
                available: false,
                elements: vec![ElementCase::editable(vec![])],
                limit: Some(FieldLimit::NoAccessibility),
                ..ordinary()
            },
            // High risk: #875 - a password field must be refused before any text request.
            Row {
                name: "a password field is protected without a text request",
                elements: vec![ElementCase {
                    protected: true,
                    ..ElementCase::editable(vec![])
                }],
                reads: vec![Err(FieldEnd::Protected)],
                ..ordinary()
            },
            Row {
                name: "focus leaving is read once more, then ends",
                foreground: Some(OTHER),
                elements: vec![
                    ElementCase::editable(vec![Ok(shared.clone()), Ok(edited.clone())]),
                    ElementCase {
                        root: Some(OTHER),
                        ..ElementCase::editable(vec![])
                    },
                ],
                shift: Some(1),
                reads: vec![Ok(edited.clone()), Err(FieldEnd::FocusLeft)],
                ..ordinary()
            },
            Row {
                name: "another control in the window does not replace the held field",
                elements: vec![
                    ElementCase::editable(vec![Ok(shared.clone()), Ok(edited.clone())]),
                    ElementCase::editable(vec![]),
                ],
                shift: Some(1),
                reads: vec![Ok(edited)],
                ..ordinary()
            },
            Row {
                name: "a window that is gone is closed",
                alive: false,
                elements: vec![ElementCase::editable(vec![Ok(shared.clone())])],
                reads: vec![Err(FieldEnd::Closed)],
                ..ordinary()
            },
            Row {
                name: "a failed read is unreadable",
                elements: vec![ElementCase::editable(vec![
                    Ok(shared.clone()),
                    Err(FieldEnd::Unreadable),
                ])],
                reads: vec![Err(FieldEnd::Unreadable)],
                ..ordinary()
            },
            Row {
                name: "text over the cap is unreadable",
                elements: vec![ElementCase::editable(vec![Ok(shared), Ok(long)])],
                reads: vec![Err(FieldEnd::Unreadable)],
                ..ordinary()
            },
        ];
        for row in cases {
            check(row, pasted);
        }
    }

    #[test]
    fn a_field_with_its_own_line_breaks_is_watched_and_its_correction_offered() {
        let pasted = "Hello team,\nask cyber x2";
        for (name, line_break) in [("CRLF breaks", "\r\n"), ("CR breaks", "\r")] {
            let shared = format!("Hello team,{line_break}ask cyber x2");
            let edited = format!("Hello team,{line_break}ask Cybrex2");
            let reads = vec![
                Ok(pasted.to_owned()),
                Ok("Hello team,\nask Cybrex2".to_owned()),
            ];
            let row = Row {
                name,
                elements: vec![ElementCase::editable(vec![
                    Ok(shared.clone()),
                    Ok(shared),
                    Ok(edited),
                ])],
                reads,
                ..ordinary()
            };
            let mut spans = Spans::new(pasted);
            for text in check(row, pasted).into_iter().flatten() {
                assert!(spans.observe(&text).is_continue(), "{name}");
            }
            assert_eq!(
                spans.kept().map(|kept| suggestions(pasted, kept, &[])),
                Some(vec![Suggestion {
                    word: "Cybrex2".to_owned(),
                    heard: "cyber x2".to_owned(),
                }]),
                "{name}"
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
    use ::windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
    use ::windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, ES_MULTILINE,
        ES_PASSWORD, GetForegroundWindow, GetMessageW, MSG, PM_NOREMOVE, PeekMessageW,
        PostThreadMessageW, RegisterClassW, SW_SHOW, SetForegroundWindow, SetWindowTextW,
        ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_QUIT, WNDCLASSW, WS_CHILD,
        WS_OVERLAPPEDWINDOW, WS_VISIBLE,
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
}
