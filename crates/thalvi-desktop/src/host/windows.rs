//! Windows host: window identity, the clipboard and `SendInput` key presses, over a small Win32 seam.

mod announce;
mod clipboard;
mod field;
mod menu;
mod overlay;
mod pipe;
#[cfg(test)]
mod tests;
mod win32;

use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use keyring_core::{CredentialStore, Entry};

use super::{
    App, AppMatchLimit, AudioDelivery, Delivered, HoldReport, HoldSource, Host, HostError, Linking,
    MAYBE_PASTED, Modifier, PasteText, Reference, RequestServer, Restored, ShellCheck, WebUrl,
    WindowApp,
};
use crate::hold::{HoldChange, KeyBind, KeyName};
use crate::learn::{FieldLimit, FieldProbe};
pub use announce::status_announcer;
use clipboard::dictation;
pub use overlay::{OverlayPlan, OverlaySurface, OverlayWaker};
pub use win32::Real;

/// A window handle as a plain number, so targets stay `Send`.
pub type Hwnd = isize;

/// Which process owns a window. A reused handle or process ID never matches the old one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pid: u32,
    /// Process creation time as a `FILETIME`.
    started: u64,
    executable: String,
}

/// What Windows says about a window's process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
    identity: Identity,
    /// The mandatory integrity level (RID); `None` when Windows refused to say.
    integrity: Option<u32>,
}

/// One keyboard event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEvent {
    /// A virtual-key code.
    key: u16,
    release: bool,
}

/// The Win32 calls the host rules depend on. The real and the test implementation are the only two.
pub trait Win32: Send + Sync + 'static {
    fn foreground(&self) -> Option<Hwnd>;
    /// The window's title, read once when it is bound. Empty when Windows will not say.
    fn title(&self, window: Hwnd) -> String;
    /// The window's class name; empty when the window no longer exists.
    fn class(&self, window: Hwnd) -> String;
    /// `None` when the window no longer exists or its process cannot be read.
    fn process(&self, window: Hwnd) -> Option<Process>;
    /// Visible top-level windows, most recently active first.
    fn app_windows(&self) -> Vec<Hwnd>;
    fn minimized(&self, window: Hwnd) -> bool;
    fn top_level_windows(&self) -> Vec<Hwnd> {
        self.app_windows()
            .into_iter()
            .filter(|w| !self.minimized(*w))
            .collect()
    }
    fn restore(&self, window: Hwnd);
    fn foreground_window(&self, window: Hwnd);
    /// Asks Windows once to bring `window` to the front; Windows may refuse.
    fn focus(&self, window: Hwnd) {
        if self.minimized(window) {
            self.restore(window);
        }
        self.foreground_window(window);
    }
    /// Waits between polls of the foreground window. The test seam does not block.
    fn sleep(&self, duration: Duration);
    fn own_integrity(&self) -> Option<u32>;
    /// How many events Windows accepted.
    fn send_input(&self, events: &[KeyEvent]) -> usize;
    /// The clipboard's sequence number, which Windows raises on every change.
    fn clipboard_sequence(&self) -> u32;
    /// Every format the clipboard holds, sorted by [`copied_as`], or why one can't be copied.
    fn snapshot_clipboard(&self) -> Result<Vec<Clip>, Unsnapshottable>;
    /// Replaces the clipboard with `clips`, in order; the sequence number after the last one.
    fn set_clipboard(&self, clips: &[Clip]) -> Result<u32, ClipboardRefusal>;
    /// Replaces the clipboard with `clips` only while its sequence number is still `written`,
    /// checked with the clipboard held; `false` when something newer was copied.
    fn restore_clipboard(&self, clips: &[Clip], written: u32) -> Result<bool, ClipboardRefusal>;
    fn open_url(&self, url: &str) -> bool;
    /// The name of the selected item in the list named `list` inside `window`, read through UI
    /// Automation; `None` when there is no such list or item, or the app shares none.
    fn selected_in_list(&self, window: Hwnd, list: &str) -> Option<String>;
}

/// A clipboard format: a standard or registered format's ID, or a marker registered by name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Format {
    Id(u32),
    Mark(&'static str),
}

/// One format's contents, copied out of the clipboard or to be put on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Data {
    /// The bytes of a global memory block.
    Bytes(Vec<u8>),
    /// An enhanced metafile's bits, which Windows hands over as a GDI handle.
    EnhancedMetafile(Vec<u8>),
}

impl Data {
    fn len(&self) -> usize {
        match self {
            Self::Bytes(bytes) | Self::EnhancedMetafile(bytes) => bytes.len(),
        }
    }
}

/// One clipboard format and its contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clip {
    format: Format,
    data: Data,
}

/// Why the clipboard a paste replaces can't be put back; the dictation stays on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unsnapshottable {
    #[error("another program was holding the clipboard")]
    Busy,
    #[error("format {0:#06x} is a handle only its program can copy")]
    Handle(u32),
    #[error("format {0:#06x} could not be read")]
    Unreadable(u32),
    #[error("the clipboard held more than {} MiB", SNAPSHOT_LIMIT >> 20)]
    TooLarge,
}

impl Unsnapshottable {
    /// The reason as a metrics tag.
    fn tag(self) -> &'static str {
        match self {
            Self::Busy => "busy",
            Self::Handle(_) => "handle",
            Self::Unreadable(_) => "unreadable",
            Self::TooLarge => "too_large",
        }
    }
}

/// Why Windows did not take a copy, in words that finish "Windows would not let Thalvi use the
/// clipboard: …".
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ClipboardRefusal {
    #[error("another program is holding it")]
    Busy,
    #[error("it could not be emptied")]
    NotEmptied,
    #[error("it would not keep the copy out of clipboard history and cloud sync")]
    Unmarked,
    #[error("it would not take the copy")]
    Refused,
}

/// The most a snapshot copies; a larger clipboard is not put back.
const SNAPSHOT_LIMIT: usize = 32 << 20;

const CF_TEXT: u32 = 1;
const CF_BITMAP: u32 = 2;
const CF_METAFILEPICT: u32 = 3;
const CF_OEMTEXT: u32 = 7;
const CF_DIB: u32 = 8;
const CF_PALETTE: u32 = 9;
const CF_UNICODETEXT: u32 = 13;
const CF_ENHMETAFILE: u32 = 14;
const CF_DIBV5: u32 = 17;

/// How a snapshot copies a clipboard format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopiedAs {
    Bytes,
    EnhancedMetafile,
    /// Windows makes it from another listed format, so putting that one back brings it too.
    Synthesized,
    /// A handle whose contents only its program knows how to copy.
    Handle,
}

/// How `format` is copied when the clipboard lists `listed`.
fn copied_as(format: u32, listed: &[u32]) -> CopiedAs {
    let has = |other| listed.contains(&other);
    match format {
        CF_TEXT | CF_OEMTEXT if has(CF_UNICODETEXT) => CopiedAs::Synthesized,
        CF_BITMAP | CF_PALETTE if has(CF_DIB) || has(CF_DIBV5) => CopiedAs::Synthesized,
        CF_METAFILEPICT if has(CF_ENHMETAFILE) => CopiedAs::Synthesized,
        CF_ENHMETAFILE => CopiedAs::EnhancedMetafile,
        // Bitmaps, palettes, metafile pictures, owner-display, the display formats that hold GDI
        // handles, and the private and GDI-object ranges.
        CF_BITMAP | CF_PALETTE | CF_METAFILEPICT | 0x80 | 0x82 | 0x83 | 0x8E | 0x200..=0x3FF => {
            CopiedAs::Handle
        }
        _ => CopiedAs::Bytes,
    }
}

/// What a paste replaced on the clipboard, waiting to be put back.
struct Pending {
    before: Result<Vec<Clip>, Unsnapshottable>,
    /// How long reading `before` took.
    snapshot: Duration,
    /// The sequence number right after the dictation went on the clipboard.
    written: u32,
}

/// A window as bound at wake, or the shell with nowhere to paste.
#[derive(Clone, Debug, Eq)]
pub enum Target {
    /// A real window that can receive keys.
    Window {
        window: Hwnd,
        identity: Identity,
        /// Read once, when the window was bound. Never part of [`Display`].
        title: String,
        terminal: bool,
    },
    /// The shell was in front and no other window could be bound; delivery only copies.
    Clipboard { shell: ShellCheck },
}

impl Target {
    fn window(&self) -> Option<Hwnd> {
        match self {
            Self::Window { window, .. } => Some(*window),
            Self::Clipboard { .. } => None,
        }
    }

    fn identity(&self) -> Option<&Identity> {
        match self {
            Self::Window { identity, .. } => Some(identity),
            Self::Clipboard { .. } => None,
        }
    }

    fn shell(&self) -> Option<&ShellCheck> {
        match self {
            Self::Window { .. } => None,
            Self::Clipboard { shell } => Some(shell),
        }
    }
}

/// Window classes of the terminals Ctrl+V pastes into: the console host and Windows Terminal.
const TERMINAL_CLASSES: [&str; 2] = ["ConsoleWindowClass", "CASCADIA_HOSTING_WINDOW_CLASS"];

/// Explorer's window classes that stand for the desktop, the taskbar or a taskbar flyout.
const SHELL_CLASSES: [&str; 5] = [
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "TopLevelWindowForOverflowXamlIsland",
];

/// One poll of the foreground window while waiting for the bound window to come back.
const SHELL_POLL: Duration = Duration::from_millis(10);
/// Two hundred milliseconds of polling, as the shell needs to bring back the previous window.
const SHELL_POLLS: usize = 20;

/// The shell only when one of its classes belongs to Explorer; a class alone never counts.
fn shell_check(api: &impl Win32, window: Hwnd) -> Option<ShellCheck> {
    let class = api.class(window);
    let owned_by_explorer = api.process(window).is_some_and(|process| {
        process
            .identity
            .executable
            .eq_ignore_ascii_case("explorer.exe")
    });
    (SHELL_CLASSES.contains(&class.as_str()) && owned_by_explorer).then_some(ShellCheck { class })
}

impl PartialEq for Target {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Window {
                    window: left,
                    identity: a,
                    ..
                },
                Self::Window {
                    window: right,
                    identity: b,
                    ..
                },
            ) => left == right && a == b,
            (Self::Clipboard { shell: a }, Self::Clipboard { shell: b }) => a == b,
            _ => false,
        }
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Window { identity, .. } => f.write_str(&identity.executable),
            Self::Clipboard { .. } => f.write_str("the desktop"),
        }
    }
}

/// The Windows desktop.
pub struct Windows<A = Real> {
    api: Arc<A>,
    own_integrity: u32,
    /// Held while the clipboard is replaced or put back, so a paste and a restore never interleave.
    pending: Mutex<Option<Pending>>,
}

/// The host for the desktop Thalvi runs on.
pub type Desktop = Windows;

impl Windows {
    /// # Errors
    /// Why Thalvi cannot drive this desktop.
    pub fn detect() -> Result<Self, HostError> {
        Self::new(Real)
    }

    /// Answers each request on a named pipe only the current user may open, and never over the
    /// network, with `handler(line)` until the guard is dropped.
    ///
    /// # Errors
    /// [`HostError::Unsupported`] when the pipe cannot be made or another app serves it.
    pub fn serve_requests(
        handler: impl Fn(&str) -> String + Send + Sync + 'static,
    ) -> Result<RequestServer, HostError> {
        pipe::serve(Arc::new(handler))
    }

    /// The keys a config without hold keys gets on this desktop: the dictate key, then the audio key.
    #[must_use]
    pub fn default_hold_keys() -> (KeyName, KeyName) {
        (KeyName::alt_z(), KeyName::alt_x())
    }
    /// The shortcut used when Desktop control is enabled without an override.
    #[must_use]
    pub fn default_control_key() -> KeyName {
        KeyName::alt_c()
    }

    /// Refuses the keys this desktop can never bind, without binding anything; Windows takes
    /// every key a hold key can be, and refuses one only when the hook is installed.
    ///
    /// # Errors
    /// Never.
    #[expect(
        clippy::unnecessary_wraps,
        reason = "the same signature as the other hosts, which refuse keys they can't bind"
    )]
    pub fn check_hold_keys(_keys: &[KeyBind]) -> Result<(), HostError> {
        Ok(())
    }

    /// Reports each press and release of `keys` to `on_change` until the guard is dropped, and
    /// keeps them from the focused app. `on_change` runs inside the keyboard hook: it must not block.
    ///
    /// # Errors
    /// [`HostError::Unsupported`] when Windows refuses the keyboard hook.
    pub fn watch_hold_keys(
        keys: &[KeyBind],
        on_change: impl Fn(usize, HoldChange) + Send + 'static,
        _on_problem: impl Fn(HoldReport) + Send + Sync + 'static,
    ) -> Result<HoldSource, HostError> {
        win32::watch_hold_keys(keys.to_vec(), Box::new(on_change)).map(HoldSource::Watching)
    }

    /// Reports each press of the Control key `key` to `on_press` until the returned watch is
    /// dropped, as a Windows hot key that no app sees while the watch is held. The hot key is
    /// registered on a thread of its own and never repeats while the key is held.
    ///
    /// # Errors
    /// [`HostError::Unsupported`] when Windows refuses the key, such as when another program holds it.
    pub fn watch_control_key(
        key: &KeyName,
        on_press: impl Fn() + Send + Sync + 'static,
        _on_problem: impl Fn(HoldReport) + Send + Sync + 'static,
    ) -> Result<HoldSource, HostError> {
        win32::watch_control_key(key, Box::new(on_press)).map(HoldSource::Watching)
    }

    /// What messages call the credential store.
    pub const KEYRING: &str = "Windows Credential Manager";

    /// Why a key is not in the credential store when there is none.
    pub const NO_KEYRING: &str = "the Windows Credential Manager is not available";

    /// The Credential Manager of this user.
    ///
    /// # Errors
    /// Why it cannot be used.
    pub fn open_keyring() -> keyring_core::Result<Arc<CredentialStore>> {
        let store = windows_native_keyring_store::Store::new()?;
        Ok(store)
    }

    /// Windows shows the account as the credential's user name without help.
    ///
    /// # Errors
    /// Never on Windows; the signature matches the Linux desktops'.
    #[expect(
        clippy::unnecessary_wraps,
        reason = "one signature for every desktop's host"
    )]
    pub fn name_account(_item: &Entry, _account: &str) -> keyring_core::Result<()> {
        Ok(())
    }

    /// The running app's reply to `request`, waiting up to `timeout`; `None` when no app answers.
    ///
    /// # Errors
    /// [`HostError::Unsupported`] when the answer could not be asked or read.
    pub fn send_request(request: &str, timeout: Duration) -> Result<Option<String>, HostError> {
        pipe::ask(request, timeout)
    }

    /// Shows `message` in an error box titled `title` and waits until it is closed. Needs no
    /// detected desktop, so a failure to detect one can be shown.
    pub fn show_error(title: &str, message: &str) {
        win32::message_box(title, message);
    }

    /// Where the status overlay's window goes.
    ///
    /// # Errors
    /// Never on Windows; the signature matches the Linux desktops'.
    #[expect(
        clippy::unused_self,
        clippy::unnecessary_wraps,
        reason = "one signature for every desktop's host"
    )]
    pub fn overlay_plan(&self) -> Result<OverlayPlan, HostError> {
        Ok(OverlayPlan)
    }

    /// Chooses the windowing backend the windows run on. Windows has no toolkit backend to choose.
    ///
    /// # Errors
    /// Never on Windows; the signature matches the Linux desktops'.
    #[expect(
        clippy::unnecessary_wraps,
        reason = "every host implements prepare_toolkit; only GNOME's can fail"
    )]
    pub fn prepare_toolkit() -> Result<(), HostError> {
        Ok(())
    }
}

/// Whether a process with `pid` is running now.
pub fn pid_running(pid: u32) -> bool {
    win32::process_by_pid(pid).is_some()
}

impl<A: Win32> Windows<A> {
    fn new(api: A) -> Result<Self, HostError> {
        let api = Arc::new(api);
        let own_integrity = api.own_integrity().ok_or_else(|| {
            HostError::Unsupported(
                "Thalvi could not read its own permission level from Windows.".to_owned(),
            )
        })?;
        Ok(Self {
            api,
            own_integrity,
            pending: Mutex::new(None),
        })
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, Option<Pending>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_copy(&self, clips: &[Clip]) -> Result<u32, HostError> {
        self.api.set_clipboard(clips).map_err(|refusal| {
            nothing_typed(&format!(
                "Windows would not let Thalvi use the clipboard: {refusal}."
            ))
        })
    }

    /// Reads what the clipboard holds, unless it still holds the dictation of an `earlier` paste
    /// whose restore is pending, which then carries over; then puts `text` on it.
    fn replace_clipboard(
        &self,
        earlier: Option<Pending>,
        text: &str,
    ) -> Result<Pending, HostError> {
        let (before, snapshot) = match earlier {
            Some(earlier) if earlier.written == self.api.clipboard_sequence() => {
                (earlier.before, earlier.snapshot)
            }
            _ => {
                let started = Instant::now();
                let before = self.api.snapshot_clipboard();
                (before, started.elapsed())
            }
        };
        if let Err(why) = &before {
            tracing::info!("The clipboard will keep this dictation after the paste: {why}");
        }
        Ok(Pending {
            before,
            snapshot,
            written: self.set_copy(&dictation(text))?,
        })
    }

    fn bind(&self, window: Hwnd, identity: Identity) -> Target {
        Target::Window {
            window,
            identity,
            title: self.api.title(window),
            terminal: TERMINAL_CLASSES.contains(&self.api.class(window).as_str()),
        }
    }

    fn live_process(&self, target: &Target) -> Result<Process, HostError> {
        let window = target
            .window()
            .ok_or_else(|| nothing_typed("The window closed. Nothing was pasted."))?;
        self.api
            .process(window)
            .filter(|process| Some(&process.identity) == target.identity())
            .ok_or_else(|| nothing_typed("The window closed. Nothing was pasted."))
    }

    fn check_input_reaches(&self, process: &Process) -> Result<(), HostError> {
        match process.integrity {
            Some(level) if level <= self.own_integrity => Ok(()),
            Some(_) => Err(nothing_typed(
                "That window runs with more permissions than Thalvi, such as an administrator \
                 window, and Windows drops keys sent to it. Nothing was pasted.",
            )),
            None => Err(nothing_typed(
                "Thalvi could not check whether that window runs as an administrator. Nothing \
                 was pasted.",
            )),
        }
    }

    /// One focus attempt when `window` is not in front, then a check that it is.
    fn in_front(&self, window: Hwnd) -> bool {
        if self.api.foreground() == Some(window) {
            return true;
        }
        self.api.focus(window);
        self.api.foreground() == Some(window)
    }

    /// Waits up to 200 ms, polling every 10 ms, for the bound window to reach the front.
    fn wait_for_front(&self, window: Hwnd) -> bool {
        for _ in 0..SHELL_POLLS {
            self.api.sleep(SHELL_POLL);
            if self.api.foreground() == Some(window) {
                return true;
            }
        }
        false
    }

    fn send(&self, events: &[KeyEvent], partial: &str) -> Result<(), HostError> {
        if events.is_empty() {
            return Ok(());
        }
        match self.api.send_input(events) {
            0 => Err(HostError::NothingTyped(
                "Windows refused the input. Nothing was pasted.".to_owned(),
            )),
            accepted if accepted == events.len() => Ok(()),
            accepted => {
                // A key left down would stay pressed for every program, so let go of what was pressed.
                let stuck = releases(&events[..accepted]);
                if !stuck.is_empty() && self.api.send_input(&stuck) < stuck.len() {
                    return Err(HostError::MaybePartial(format!(
                        "{partial} A key Thalvi pressed may still be held down; tap it to let go."
                    )));
                }
                Err(HostError::MaybePartial(partial.to_owned()))
            }
        }
    }
}

impl<A: Win32> Host for Windows<A> {
    type Target = Target;

    fn overlay_takes_clicks(&self) -> bool {
        true
    }

    fn copies_only(&self) -> bool {
        false
    }

    fn is_terminal(&self, target: &Target) -> bool {
        matches!(target, Target::Window { terminal: true, .. })
    }

    fn watch_field(&self, target: &Target) -> Result<Box<dyn FieldProbe>, FieldLimit> {
        match target {
            Target::Window {
                window, identity, ..
            } => Ok(field::probe(
                Arc::clone(&self.api),
                *window,
                identity.executable.clone(),
            )),
            Target::Clipboard { .. } => Err(FieldLimit::Desktop(
                "There was no window in front to paste into, so there is no field to watch.",
            )),
        }
    }

    fn learn_fields(&self, on: bool) -> Result<(), FieldLimit> {
        field::listen(on);
        Ok(())
    }

    fn capture_target(&self) -> Result<Target, HostError> {
        let window = self.api.foreground().ok_or_else(|| {
            nothing_typed("No window is in front, so Thalvi has nowhere to paste.")
        })?;
        let process = self.api.process(window).ok_or_else(|| {
            nothing_typed("Thalvi could not tell which program the window in front belongs to.")
        })?;
        if let Some(shell) = shell_check(self.api.as_ref(), window) {
            let previous = self.api.top_level_windows().into_iter().find_map(|window| {
                let process = self.api.process(window)?;
                (!process
                    .identity
                    .executable
                    .eq_ignore_ascii_case("explorer.exe")
                    && shell_check(self.api.as_ref(), window).is_none())
                .then(|| self.bind(window, process.identity))
            });
            return Ok(previous.unwrap_or(Target::Clipboard { shell }));
        }
        Ok(self.bind(window, process.identity))
    }

    fn writing_target(&self, target: &Target) -> Result<WindowApp, AppMatchLimit> {
        match target {
            Target::Window {
                identity, title, ..
            } => Ok(WindowApp::new(identity.executable.clone(), title.clone())),
            Target::Clipboard { .. } => Err(AppMatchLimit::NoWindow),
        }
    }

    fn recent_app(&self) -> Result<Option<WindowApp>, AppMatchLimit> {
        Ok(self.api.top_level_windows().into_iter().find_map(|window| {
            let process = self.api.process(window)?;
            (process.identity.pid != std::process::id())
                .then(|| WindowApp::new(process.identity.executable, self.api.title(window)))
        }))
    }

    fn deliver(
        &self,
        target: &Target,
        text: &PasteText,
        enter: bool,
    ) -> Result<Delivered, HostError> {
        let mut pending = self.pending();
        // Copied first, so the text is on the clipboard whatever happens to the window.
        let paste = !text.as_str().is_empty();
        if let Some(shell) = target.shell() {
            if paste {
                self.copy(text.as_str())?;
            }
            return Ok(Delivered::CopiedFromShell(shell.clone()));
        }
        let replaced = if paste {
            Some(self.replace_clipboard(pending.take(), text.as_str())?)
        } else {
            None
        };
        let window = target
            .window()
            .ok_or_else(|| nothing_typed("The window closed. Nothing was pasted."))?;
        let process = self.live_process(target)?;
        self.check_input_reaches(&process)?;
        let events = paste_events(paste, enter);
        let shell = self
            .api
            .foreground()
            .and_then(|front| shell_check(self.api.as_ref(), front));
        let delivered = if let Some(shell) = shell {
            self.api.focus(window);
            if self.wait_for_front(window) {
                self.send(&events, MAYBE_PASTED)
                    .map(|()| Delivered::InWindowAfterShell(shell))?
            } else {
                Delivered::CopiedFromShell(shell)
            }
        } else if !self.in_front(window) {
            return Err(nothing_typed("The window changed. Nothing was pasted."));
        } else {
            self.send(&events, MAYBE_PASTED)
                .map(|()| Delivered::InWindow)?
        };
        if delivered.in_window() && replaced.is_some() {
            *pending = replaced;
        }
        Ok(delivered)
    }

    fn link_reference(&self, target: &Target, reference: Reference) -> Result<Linking, HostError> {
        self.pick_reference(target, reference)
    }

    fn copy(&self, text: &str) -> Result<(), HostError> {
        self.set_copy(&dictation(text)).map(drop)
    }

    fn audio_target(&self) -> Result<Option<Target>, HostError> {
        let Some(window) = self.api.foreground() else {
            return Ok(None);
        };
        let Some(process) = self.api.process(window) else {
            return Ok(None);
        };
        self.check_input_reaches(&process)?;
        Ok(Some(self.bind(window, process.identity)))
    }

    fn copy_audio(&self, path: &Path, into: Option<&Target>) -> Result<AudioDelivery, HostError> {
        let written = self.set_copy(&clipboard::file(path))?;
        let Some(target) = into else {
            return Ok(AudioDelivery::Copied);
        };
        let focused = self.audio_target().ok().flatten();
        if self.api.clipboard_sequence() != written {
            return Err(HostError::NothingTyped(
                "The clipboard changed. Record again.".to_owned(),
            ));
        }
        if focused.as_ref() != Some(target) || self.api.foreground() != target.window() {
            return Ok(AudioDelivery::Copied);
        }
        Ok(AudioDelivery::after_paste(
            &self.send(&paste_events(true, false), MAYBE_PASTED),
        ))
    }

    fn paste_keys(&self, _on: bool) -> Result<(), HostError> {
        Err(HostError::Unsupported(
            "Windows always presses the paste keys itself, so there is no switch to set."
                .to_owned(),
        ))
    }

    fn paste_keys_switch(&self) -> super::PasteKeys {
        super::PasteKeys::NotOffered
    }

    fn release_keys(&self) -> Result<(), HostError> {
        Err(HostError::Unsupported(
            "Windows has no remote-control session to close.".to_owned(),
        ))
    }

    fn take_input_calls(&self) -> Vec<super::InputCall> {
        Vec::new()
    }

    fn restore_clipboard(&self) -> Result<Restored, HostError> {
        let mut pending = self.pending();
        let Some(Pending {
            before,
            snapshot,
            written,
        }) = pending.take()
        else {
            return Ok(Restored::Nothing);
        };
        let clips = match before {
            Ok(clips) => clips,
            Err(why) => {
                return Ok(Restored::Kept {
                    why: why.tag(),
                    snapshot,
                });
            }
        };
        match self.api.restore_clipboard(&clips, written) {
            Ok(true) => Ok(Restored::Back {
                formats: clips.len(),
                bytes: clips.iter().map(|clip| clip.data.len()).sum(),
                skipped_formats: 0,
                snapshot,
            }),
            Ok(false) => Ok(Restored::Newer),
            Err(refusal) => Err(nothing_typed(&format!(
                "Windows would not let Thalvi put the clipboard back: {refusal}."
            ))),
        }
    }

    fn focus_service(
        &self,
        service: crate::control::Service,
        permit: &crate::control::Permit,
    ) -> crate::control::Focus {
        use crate::control::{Focus, Service};
        if service != Service::Spotify {
            return Focus::Unsupported;
        }
        let Some((window, process)) = self.api.app_windows().into_iter().find_map(|window| {
            let process = self.api.process(window)?;
            process
                .identity
                .executable
                .eq_ignore_ascii_case("Spotify.exe")
                .then_some((window, process))
        }) else {
            return Focus::Unavailable;
        };
        let valid = || {
            self.api.process(window).is_some_and(|p| {
                p.identity == process.identity && self.check_input_reaches(&p).is_ok()
            })
        };
        if !valid() {
            return Focus::Unavailable;
        }
        if self.api.foreground() != Some(window) {
            if self.api.minimized(window)
                && let Err(stop) = permit.step("Restore", || self.api.restore(window))
            {
                return Focus::Stopped(stop);
            }
            if !valid() {
                return Focus::Unconfirmed;
            }
            if let Err(stop) =
                permit.step("Foreground change", || self.api.foreground_window(window))
            {
                return Focus::Stopped(stop);
            }
        }
        if self.api.foreground() == Some(window) && valid() {
            Focus::Focused
        } else {
            Focus::Unconfirmed
        }
    }

    fn focus_app(&self, app: &App) -> Result<Target, HostError> {
        if app.executables.is_empty() {
            return Err(HostError::Unsupported(
                "This app has no Windows program name set, so Thalvi cannot switch to it."
                    .to_owned(),
            ));
        }
        let shortcut = app
            .shortcut
            .as_ref()
            .map(|shortcut| shortcut_events(&shortcut.modifiers, &shortcut.key))
            .transpose()?;
        let (window, process) = self
            .api
            .app_windows()
            .into_iter()
            .filter_map(|window| {
                let process = self.api.process(window)?;
                app.executables
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&process.identity.executable))
                    .then_some((window, process))
            })
            // The first of the most recent ones that are open, else of the minimized ones.
            .min_by_key(|(window, _)| self.api.minimized(*window))
            .ok_or_else(|| {
                nothing_typed("That app is not open, so Thalvi could not switch to it.")
            })?;
        if shortcut.is_some() {
            self.check_input_reaches(&process)?;
        }
        if !self.in_front(window) {
            return Err(nothing_typed(
                "Windows did not let Thalvi switch to that app. Nothing was pressed.",
            ));
        }
        if let Some(events) = shortcut {
            self.send(
                &events,
                "Pressing the shortcut stopped partway. Some keys may have been pressed.",
            )?;
        }
        Ok(self.bind(window, process.identity))
    }

    fn open_url(&self, url: &WebUrl) -> Result<(), HostError> {
        if self.api.open_url(url.as_str()) {
            Ok(())
        } else {
            Err(nothing_typed("Windows could not open the web address."))
        }
    }

    fn open_folder(&self, path: &Path) -> Result<(), HostError> {
        // Opening a folder with the shell's "open" verb shows it in Explorer.
        if self.api.open_url(&path.to_string_lossy()) {
            Ok(())
        } else {
            Err(nothing_typed("Windows could not open the folder."))
        }
    }
}

pub(super) fn nothing_typed(notice: &str) -> HostError {
    HostError::NothingTyped(notice.to_owned())
}

pub(super) const VK_TAB: u16 = 0x09;
const VK_RETURN: u16 = 0x0D;
const VK_CONTROL: u16 = 0x11;
const VK_V: u16 = 0x56;

pub(super) fn tap(key: u16) -> [KeyEvent; 2] {
    [false, true].map(|release| KeyEvent { key, release })
}

/// Ctrl+V when `paste`, then Enter when `enter`.
fn paste_events(paste: bool, enter: bool) -> Vec<KeyEvent> {
    let ctrl = |release| KeyEvent {
        key: VK_CONTROL,
        release,
    };
    let mut events = Vec::new();
    if paste {
        events.push(ctrl(false));
        events.extend(tap(VK_V));
        events.push(ctrl(true));
    }
    if enter {
        events.extend(tap(VK_RETURN));
    }
    events
}

/// Key-ups for every key that `sent` pressed and did not release, the last pressed first.
fn releases(sent: &[KeyEvent]) -> Vec<KeyEvent> {
    let mut held: Vec<u16> = Vec::new();
    for event in sent {
        if event.release {
            held.retain(|key| *key != event.key);
        } else {
            held.push(event.key);
        }
    }
    held.into_iter()
        .rev()
        .map(|key| KeyEvent { key, release: true })
        .collect()
}

fn shortcut_events(modifiers: &[Modifier], key: &str) -> Result<Vec<KeyEvent>, HostError> {
    let code = virtual_key(key).ok_or_else(|| {
        HostError::Unsupported(format!(
            "Windows has no key called {key}, so the shortcut was not pressed."
        ))
    })?;
    let held = modifiers.iter().map(|modifier| match modifier {
        Modifier::Shift => 0x10,
        Modifier::Ctrl => VK_CONTROL,
        Modifier::Alt => 0x12,
        Modifier::Logo => 0x5B,
    });
    let down = |key| KeyEvent {
        key,
        release: false,
    };
    let up = |key| KeyEvent { key, release: true };
    Ok(held
        .clone()
        .map(down)
        .chain(tap(code))
        .chain(held.rev().map(up))
        .collect())
}

/// Letters, digits, function keys and the common named keys; `None` for any other name.
fn virtual_key(name: &str) -> Option<u16> {
    let lower = name.to_ascii_lowercase();
    match lower.as_bytes() {
        [letter @ b'a'..=b'z'] => Some(u16::from(letter.to_ascii_uppercase())),
        [digit @ b'0'..=b'9'] => Some(u16::from(*digit)),
        _ => match lower.as_str() {
            "return" | "enter" => Some(VK_RETURN),
            "tab" => Some(0x09),
            "escape" => Some(0x1B),
            "space" => Some(0x20),
            "backspace" => Some(0x08),
            function => {
                let number: u16 = function.strip_prefix('f')?.parse().ok()?;
                (1..=24).contains(&number).then_some(0x6F + number)
            }
        },
    }
}
