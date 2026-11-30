//! Says Thalvi's status to a Windows screen reader as a UI Automation notification from an empty window.

#![expect(
    unsafe_code,
    reason = "platform: UI Automation notifications need Win32 and COM FFI; each block states its safety conditions"
)]

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};

use ::windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use ::windows::Win32::System::LibraryLoader::GetModuleHandleW;
use ::windows::Win32::System::Threading::GetCurrentThreadId;
use ::windows::Win32::UI::Accessibility::{
    IRawElementProviderSimple, NotificationKind_Other, NotificationProcessing_ImportantMostRecent,
    UiaClientsAreListening, UiaDisconnectProvider, UiaRaiseNotificationEvent,
    UiaReturnRawElementProvider, UiaRootObjectId,
};
use ::windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, MSG,
    PostThreadMessageW, RegisterClassW, SW_SHOWNOACTIVATE, ShowWindow, WM_APP, WM_GETOBJECT,
    WM_QUIT, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};
use ::windows::core::{BSTR, Result, w};

use crate::host::StatusAnnouncer;

/// Posted to the announcement thread when a text waits in its inbox.
const WM_ANNOUNCE: u32 = WM_APP + 1;
/// Every announcement shares one activity, so a newer one replaces an unspoken older one.
const ACTIVITY: &str = "Thalvi.Status";

/// Starts the window that carries Thalvi's status to a screen reader; `None`, logged, when
/// Windows refuses it.
pub fn status_announcer() -> Option<Arc<dyn StatusAnnouncer>> {
    match Uia::start() {
        Ok(uia) => Some(Arc::new(Announcer(uia))),
        Err(reason) => {
            tracing::warn!("Thalvi cannot announce its status to screen readers: {reason}");
            None
        }
    }
}

/// The two UI Automation calls an announcement needs.
trait Automation: Send + Sync + 'static {
    /// Whether any UI Automation client, such as a screen reader, listens for events.
    fn listening(&self) -> bool;
    fn notify(&self, text: &str);
}

/// Raises each announcement as a notification, and does nothing while no client listens.
struct Announcer<A: Automation>(A);

impl<A: Automation> StatusAnnouncer for Announcer<A> {
    fn announce(&self, announcement: &str) {
        if self.0.listening() {
            self.0.notify(announcement);
        }
    }
}

/// The announcement thread: it owns the empty window and its provider, and raises each text it
/// is sent. It ends when this is dropped.
struct Uia {
    thread: u32,
    inbox: Sender<String>,
}

impl Uia {
    fn start() -> std::result::Result<Self, String> {
        let (inbox, texts) = mpsc::channel();
        let (ready_tx, ready) = mpsc::channel();
        std::thread::Builder::new()
            .name("thalvi-announce".to_owned())
            .spawn(move || serve(&texts, &ready_tx))
            .map_err(|error| error.to_string())?;
        let thread = ready
            .recv()
            .map_err(|_| "the announcement thread stopped".to_owned())??;
        Ok(Self { thread, inbox })
    }
}

impl Automation for Uia {
    fn listening(&self) -> bool {
        // SAFETY: takes no arguments.
        unsafe { UiaClientsAreListening() }.as_bool()
    }

    fn notify(&self, text: &str) {
        if self.inbox.send(text.to_owned()).is_err() {
            tracing::warn!("A status announcement was lost: the announcement thread stopped");
            return;
        }
        // SAFETY: plain values; the thread's queue exists since it reported ready.
        let posted = unsafe { PostThreadMessageW(self.thread, WM_ANNOUNCE, WPARAM(0), LPARAM(0)) };
        if let Err(error) = posted {
            tracing::warn!("A status announcement was lost: {error}");
        }
    }
}

impl Drop for Uia {
    fn drop(&mut self) {
        // SAFETY: plain values; the thread's message loop ends on WM_QUIT.
        let _ = unsafe { PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0)) };
    }
}

thread_local! {
    /// The provider the window hands UI Automation; set on the announcement thread.
    static PROVIDER: RefCell<Option<IRawElementProviderSimple>> = const { RefCell::new(None) };
}

/// Runs the announcement thread until [`Uia`] is dropped; reports its ID, or why it can't run.
fn serve(texts: &Receiver<String>, ready: &Sender<std::result::Result<u32, String>>) {
    let window = match empty_window() {
        Ok(window) => window,
        Err(error) => {
            let _ = ready.send(Err(error.to_string()));
            return;
        }
    };
    let provider: IRawElementProviderSimple = provider::Status { window }.into();
    PROVIDER.with(|cell| *cell.borrow_mut() = Some(provider.clone()));
    // SAFETY: takes no arguments.
    let _ = ready.send(Ok(unsafe { GetCurrentThreadId() }));
    let mut message = MSG::default();
    // The window's messages are pumped here, since UI Automation asks it about itself.
    // SAFETY: `message` is a valid MSG. GetMessageW returns 0 on WM_QUIT.
    while unsafe { GetMessageW(&raw mut message, None, 0, 0) }.0 > 0 {
        if message.hwnd.is_invalid() && message.message == WM_ANNOUNCE {
            for text in texts.try_iter() {
                raise(&provider, &text);
            }
        } else {
            // SAFETY: a message this thread's queue just returned.
            unsafe { DispatchMessageW(&raw const message) };
        }
    }
    PROVIDER.with(|cell| cell.borrow_mut().take());
    // SAFETY: the provider and window are this thread's; clients are told the element is gone
    // before the window is destroyed, once.
    unsafe {
        let _ = UiaDisconnectProvider(&provider);
        let _ = DestroyWindow(window);
    }
}

fn raise(provider: &IRawElementProviderSimple, text: &str) {
    // SAFETY: `provider` belongs to this thread's live window and both strings outlive the call.
    let raised = unsafe {
        UiaRaiseNotificationEvent(
            provider,
            NotificationKind_Other,
            NotificationProcessing_ImportantMostRecent,
            &BSTR::from(text),
            &BSTR::from(ACTIVITY),
        )
    };
    if let Err(error) = raised {
        tracing::warn!("Windows refused a status announcement: {error}");
    }
}

/// A shown window of no size, which takes neither focus nor clicks, so the notifications have a
/// place in the UI Automation tree; UI Automation drops notifications from a hidden window.
fn empty_window() -> Result<HWND> {
    // SAFETY: the handle of this program's own module.
    let instance = unsafe { GetModuleHandleW(None) }?;
    let class = w!("ThalviStatus");
    let description = WNDCLASSW {
        lpfnWndProc: Some(procedure),
        hInstance: instance.into(),
        lpszClassName: class,
        ..Default::default()
    };
    // SAFETY: `description` outlives the call and names a static class name. A second
    // registration fails harmlessly and the first stays.
    unsafe { RegisterClassW(&raw const description) };
    // SAFETY: a popup of the class registered above, owned by this thread.
    let window = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            w!("Thalvi status"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }?;
    // SAFETY: a window this thread just made.
    let _ = unsafe { ShowWindow(window, SW_SHOWNOACTIVATE) };
    Ok(window)
}

/// Hands UI Automation the window's provider; .NET's client hears notifications only then.
unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // The object ID is the low 32 bits of LPARAM.
    let object = u32::try_from(lparam.0 & 0xFFFF_FFFF).ok();
    if message == WM_GETOBJECT
        && object == Some(UiaRootObjectId.cast_unsigned())
        && let Some(provider) = PROVIDER.with(|cell| cell.borrow().clone())
    {
        // SAFETY: answers this window's own WM_GETOBJECT with its live provider.
        return unsafe { UiaReturnRawElementProvider(window, wparam, lparam, &provider) };
    }
    // SAFETY: the arguments are the ones this procedure was called with.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// The empty window's UI Automation provider, apart so the lints its generated COM code trips stay here.
mod provider {
    #![expect(
        clippy::ref_as_ptr,
        clippy::inline_always,
        reason = "platform: the COM glue that windows' #[implement] generates"
    )]

    use ::windows::Win32::Foundation::HWND;
    use ::windows::Win32::System::Variant::VARIANT;
    use ::windows::Win32::UI::Accessibility::{
        IRawElementProviderSimple, IRawElementProviderSimple_Impl, ProviderOptions,
        ProviderOptions_ServerSideProvider, UIA_NamePropertyId, UIA_PATTERN_ID, UIA_PROPERTY_ID,
        UiaHostProviderFromHwnd,
    };
    use ::windows::core::{Error, IUnknown, Result, implement};

    /// The element notifications are raised on: named Thalvi, with no patterns.
    #[implement(IRawElementProviderSimple)]
    pub(super) struct Status {
        pub(super) window: HWND,
    }

    impl IRawElementProviderSimple_Impl for Status_Impl {
        fn ProviderOptions(&self) -> Result<ProviderOptions> {
            Ok(ProviderOptions_ServerSideProvider)
        }

        fn GetPatternProvider(&self, _pattern: UIA_PATTERN_ID) -> Result<IUnknown> {
            // An empty error is S_OK with no provider: the element supports no pattern.
            Err(Error::empty())
        }

        fn GetPropertyValue(&self, property: UIA_PROPERTY_ID) -> Result<VARIANT> {
            Ok(if property == UIA_NamePropertyId {
                VARIANT::from("Thalvi")
            } else {
                VARIANT::default()
            })
        }

        fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
            // SAFETY: a plain window handle; a destroyed window makes this fail.
            unsafe { UiaHostProviderFromHwnd(self.window) }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, PoisonError};

    use super::*;

    /// UI Automation with or without a client listening, recording what it was asked to raise.
    struct Fake {
        listening: bool,
        raised: Mutex<Vec<String>>,
    }

    impl Automation for Fake {
        fn listening(&self) -> bool {
            self.listening
        }

        fn notify(&self, text: &str) {
            self.raised
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(text.to_owned());
        }
    }

    #[test]
    fn an_announcement_is_raised_once_and_only_while_a_client_listens() {
        let said = ["Finishing", "Sent to Notepad", "Finishing"];
        for (listening, raised) in [(true, said.as_slice()), (false, [].as_slice())] {
            let announcer = Announcer(Fake {
                listening,
                raised: Mutex::new(Vec::new()),
            });
            for announcement in said {
                announcer.announce(announcement);
            }
            assert_eq!(
                *announcer.0.raised.lock().unwrap(),
                raised,
                "listening: {listening}"
            );
        }
    }
}
