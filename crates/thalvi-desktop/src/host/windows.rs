//! Windows host: window identity, the clipboard and `SendInput` key presses, over a small Win32 seam.

mod announce;
mod clipboard;
mod field;
mod menu;
mod overlay;
mod pipe;
mod win32;

use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DesktopConfig;
    use crate::delivery::Delivery;
    use crate::host::{References, Shortcut};
    use crate::metrics::Recorder;
    use std::collections::HashMap;
    use std::sync::Mutex;

    const MEDIUM: u32 = 0x2000;
    const HIGH: u32 = 0x3000;
    const NOTEPAD: Hwnd = 10;
    const EDITOR: Hwnd = 20;
    const OTHER: Hwnd = 30;
    const SHELL: Hwnd = 40;

    fn identity(pid: u32, executable: &str) -> Identity {
        Identity {
            pid,
            started: 1_000 + u64::from(pid),
            executable: executable.to_owned(),
        }
    }

    fn process(pid: u32, executable: &str, integrity: Option<u32>) -> Process {
        Process {
            identity: identity(pid, executable),
            integrity,
        }
    }

    #[derive(Default)]
    struct State {
        foreground: Option<Hwnd>,
        /// When set, `foreground` reports `window` from this many reads on, so a poll can win focus.
        foreground_after: Option<(usize, Hwnd)>,
        foreground_reads: usize,
        processes: HashMap<Hwnd, Process>,
        stack: Vec<Hwnd>,
        minimized: Vec<Hwnd>,
        /// Window that `focus` brings to the front; `None` when Windows refuses.
        focus_grants: Option<Hwnd>,
        /// Durations of the foreground polls; the fake clock never actually waits.
        sleeps: Vec<Duration>,
        accepts: Option<usize>,
        /// How many events of a batch after the first Windows accepts; `accepts` when unset.
        later_accepts: Option<usize>,
        focused: Vec<Hwnd>,
        sent: Vec<Vec<KeyEvent>>,
        /// What the clipboard holds now, and its sequence number.
        clipboard: Vec<Clip>,
        sequence: u32,
        /// Every time Thalvi replaced the clipboard, dictations and restores alike.
        writes: Vec<Vec<Clip>>,
        clipboard_refuses: Option<ClipboardRefusal>,
        snapshot_refuses: Option<Unsnapshottable>,
        opened: Vec<String>,
        browser_open: bool,
        titles: HashMap<Hwnd, String>,
        classes: HashMap<Hwnd, String>,
        /// This window's pull request menu selects this item.
        menu: Option<(Hwnd, &'static str)>,
    }

    struct Fake(Mutex<State>);

    impl Fake {
        fn desktop() -> Self {
            Self(Mutex::new(State {
                foreground: Some(NOTEPAD),
                processes: HashMap::from([
                    (NOTEPAD, process(1, "notepad.exe", Some(MEDIUM))),
                    (EDITOR, process(2, "T3 Code.exe", Some(MEDIUM))),
                    (OTHER, process(3, "T3 Code.exe", Some(MEDIUM))),
                ]),
                stack: vec![NOTEPAD, OTHER, EDITOR],
                browser_open: true,
                ..State::default()
            }))
        }

        fn with(&self, change: impl FnOnce(&mut State)) {
            change(&mut self.0.lock().unwrap());
        }

        fn read<T>(&self, read: impl FnOnce(&State) -> T) -> T {
            read(&self.0.lock().unwrap())
        }

        /// Another program puts `clips` on the clipboard.
        fn copied(&self, clips: Vec<Clip>) {
            self.with(|state| {
                state.clipboard = clips;
                state.sequence += 1;
            });
        }

        fn write(state: &mut State, clips: &[Clip]) -> Result<u32, ClipboardRefusal> {
            if let Some(refusal) = state.clipboard_refuses {
                return Err(refusal);
            }
            state.clipboard = clips.to_vec();
            state.writes.push(clips.to_vec());
            state.sequence += 1;
            Ok(state.sequence)
        }
    }

    /// The text of each clipboard write.
    fn texts(state: &State) -> Vec<String> {
        state
            .writes
            .iter()
            .filter_map(|clips| text_of(clips))
            .collect()
    }

    fn text_of(clips: &[Clip]) -> Option<String> {
        clips
            .iter()
            .find_map(|clip| match (&clip.format, &clip.data) {
                (Format::Id(CF_UNICODETEXT), Data::Bytes(bytes)) => {
                    let units: Vec<u16> = bytes
                        .chunks(2)
                        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                        .collect();
                    Some(String::from_utf16(units.strip_suffix(&[0]).unwrap()).unwrap())
                }
                _ => None,
            })
    }

    impl Win32 for Fake {
        fn foreground(&self) -> Option<Hwnd> {
            let mut state = self.0.lock().unwrap();
            state.foreground_reads += 1;
            match state.foreground_after {
                Some((count, window)) if state.foreground_reads >= count => Some(window),
                _ => state.foreground,
            }
        }
        fn title(&self, window: Hwnd) -> String {
            self.read(|state| state.titles.get(&window).cloned().unwrap_or_default())
        }
        fn class(&self, window: Hwnd) -> String {
            self.read(|state| state.classes.get(&window).cloned().unwrap_or_default())
        }
        fn process(&self, window: Hwnd) -> Option<Process> {
            self.read(|state| state.processes.get(&window).cloned())
        }
        fn app_windows(&self) -> Vec<Hwnd> {
            self.read(|state| state.stack.clone())
        }
        fn minimized(&self, window: Hwnd) -> bool {
            self.read(|state| state.minimized.contains(&window))
        }
        fn restore(&self, window: Hwnd) {
            self.with(|state| state.minimized.retain(|other| *other != window));
        }
        fn foreground_window(&self, window: Hwnd) {
            self.with(|state| {
                state.focused.push(window);
                if state.focus_grants == Some(window) {
                    state.foreground = Some(window);
                }
            });
        }
        fn sleep(&self, duration: Duration) {
            self.with(|state| state.sleeps.push(duration));
        }
        fn own_integrity(&self) -> Option<u32> {
            Some(MEDIUM)
        }
        fn send_input(&self, events: &[KeyEvent]) -> usize {
            let mut state = self.0.lock().unwrap();
            let limit = if state.sent.is_empty() {
                state.accepts
            } else {
                state.later_accepts.or(state.accepts)
            };
            state.sent.push(events.to_vec());
            limit.map_or(events.len(), |n| n.min(events.len()))
        }
        fn clipboard_sequence(&self) -> u32 {
            self.read(|state| state.sequence)
        }
        fn snapshot_clipboard(&self) -> Result<Vec<Clip>, Unsnapshottable> {
            self.read(|state| match state.snapshot_refuses {
                Some(why) => Err(why),
                None => Ok(state.clipboard.clone()),
            })
        }
        fn set_clipboard(&self, clips: &[Clip]) -> Result<u32, ClipboardRefusal> {
            Self::write(&mut self.0.lock().unwrap(), clips)
        }
        fn restore_clipboard(
            &self,
            clips: &[Clip],
            written: u32,
        ) -> Result<bool, ClipboardRefusal> {
            let mut state = self.0.lock().unwrap();
            if state.sequence != written {
                return Ok(false);
            }
            Self::write(&mut state, clips).map(|_| true)
        }
        fn selected_in_list(&self, window: Hwnd, list: &str) -> Option<String> {
            let state = self.0.lock().unwrap();
            state
                .menu
                .filter(|&(menu, _)| menu == window && list == "Pull requests")
                .map(|(_, item)| item.to_owned())
        }
        fn open_url(&self, url: &str) -> bool {
            let mut state = self.0.lock().unwrap();
            if state.browser_open {
                state.opened.push(url.to_owned());
            }
            state.browser_open
        }
    }

    fn windows(fake: Fake) -> Windows<Fake> {
        Windows::new(fake).unwrap()
    }

    fn text(text: &str) -> PasteText {
        PasteText::new(text).unwrap()
    }

    fn ctrl_v() -> Vec<KeyEvent> {
        [
            vec![KeyEvent {
                key: VK_CONTROL,
                release: false,
            }],
            virtual_tap(VK_V).to_vec(),
            vec![KeyEvent {
                key: VK_CONTROL,
                release: true,
            }],
        ]
        .concat()
    }

    fn virtual_tap(code: u16) -> [KeyEvent; 2] {
        tap(code)
    }

    fn app(executables: &[&str], shortcut: Option<Shortcut>) -> App {
        App {
            classes: Vec::new(),
            executables: executables.iter().map(|name| (*name).to_owned()).collect(),
            shortcut,
            references: None,
        }
    }

    fn nothing_typed_text(error: HostError) -> String {
        match error {
            HostError::NothingTyped(notice) => notice,
            other => panic!("expected NothingTyped, got {other:?}"),
        }
    }

    #[test]
    fn the_recent_app_skips_this_process_and_windows_with_no_process() {
        let desktop = windows(Fake::desktop());
        desktop.api.with(|state| {
            state.processes.insert(
                NOTEPAD,
                process(std::process::id(), "thalvi.exe", Some(MEDIUM)),
            );
            state.processes.remove(&OTHER);
            state.titles.insert(EDITOR, "main.rs".to_owned());
        });
        assert_eq!(
            desktop.recent_app(),
            Ok(Some(WindowApp::new("T3 Code.exe", "main.rs")))
        );
        desktop.api.with(|state| {
            state.processes.remove(&EDITOR);
        });
        assert_eq!(desktop.recent_app(), Ok(None));
        desktop.api.with(|state| state.stack.clear());
        assert_eq!(desktop.recent_app(), Ok(None));
    }

    #[test]
    fn capture_binds_the_foreground_window_or_says_why_not() {
        let desktop = windows(Fake::desktop());
        desktop.api.with(|state| {
            state
                .titles
                .insert(NOTEPAD, "notes.txt - Notepad".to_owned());
        });
        let target = desktop.capture_target().unwrap();
        assert_eq!(target.window(), Some(NOTEPAD));
        assert_eq!(target.identity(), Some(&identity(1, "notepad.exe")));
        assert_eq!(target.to_string(), "notepad.exe");
        assert_eq!(
            desktop.writing_target(&target).unwrap(),
            WindowApp::new("notepad.exe", "notes.txt - Notepad")
        );

        desktop.api.with(|state| {
            state.titles.insert(NOTEPAD, "renamed.txt".to_owned());
        });
        assert_eq!(desktop.capture_target().unwrap(), target);
        assert_eq!(
            desktop.writing_target(&target).unwrap().title(),
            "notes.txt - Notepad"
        );

        desktop.api.with(|state| state.foreground = None);
        assert_eq!(
            nothing_typed_text(desktop.capture_target().unwrap_err()),
            "No window is in front, so Thalvi has nowhere to paste."
        );

        desktop.api.with(|state| state.foreground = Some(999));
        assert_eq!(
            nothing_typed_text(desktop.capture_target().unwrap_err()),
            "Thalvi could not tell which program the window in front belongs to."
        );
    }

    #[test]
    fn tab_picks_a_pull_request_only_once_its_window_selects_it_in_front() {
        let tab = || vec![tap(VK_TAB).to_vec()];
        for (menu, front, linked, sent) in [
            (NOTEPAD, NOTEPAD, Ok(Linking::Linked), tab()),
            (EDITOR, NOTEPAD, Ok(Linking::NotOffered), Vec::new()),
            (
                NOTEPAD,
                OTHER,
                Err(HostError::NothingTyped(
                    "The window changed before Thalvi could link the pull request.".to_owned(),
                )),
                Vec::new(),
            ),
        ] {
            let desktop = windows(Fake::desktop());
            let target = desktop.capture_target().unwrap();
            desktop.api.with(|state| {
                state.menu = Some((menu, "Open #1114 title"));
                state.foreground = Some(front);
                state.focus_grants = Some(NOTEPAD);
            });
            let reference = Reference {
                kind: References::T3PullRequest,
                number: 1114,
            };
            assert_eq!(desktop.link_reference(&target, reference), linked);
            desktop.api.read(|state| assert_eq!(state.sent, sent));
        }
    }

    #[test]
    fn the_console_and_windows_terminal_are_terminals() {
        for (class, terminal) in [
            ("ConsoleWindowClass", true),
            ("CASCADIA_HOSTING_WINDOW_CLASS", true),
            ("Notepad", false),
            ("", false),
        ] {
            let desktop = windows(Fake::desktop());
            desktop.api.with(|state| {
                state.classes.insert(NOTEPAD, class.to_owned());
            });
            let target = desktop.capture_target().unwrap();
            assert_eq!(desktop.is_terminal(&target), terminal, "{class:?}");
        }
    }

    #[test]
    fn unreadable_own_permissions_make_the_desktop_unsupported() {
        struct Blind(Fake);
        impl Win32 for Blind {
            fn foreground(&self) -> Option<Hwnd> {
                self.0.foreground()
            }
            fn title(&self, window: Hwnd) -> String {
                self.0.title(window)
            }
            fn class(&self, window: Hwnd) -> String {
                self.0.class(window)
            }
            fn process(&self, window: Hwnd) -> Option<Process> {
                self.0.process(window)
            }
            fn app_windows(&self) -> Vec<Hwnd> {
                self.0.app_windows()
            }
            fn minimized(&self, window: Hwnd) -> bool {
                self.0.minimized(window)
            }
            fn restore(&self, window: Hwnd) {
                self.0.restore(window);
            }
            fn foreground_window(&self, window: Hwnd) {
                self.0.foreground_window(window);
            }
            fn sleep(&self, duration: Duration) {
                self.0.sleep(duration);
            }
            fn own_integrity(&self) -> Option<u32> {
                None
            }
            fn send_input(&self, events: &[KeyEvent]) -> usize {
                self.0.send_input(events)
            }
            fn clipboard_sequence(&self) -> u32 {
                self.0.clipboard_sequence()
            }
            fn snapshot_clipboard(&self) -> Result<Vec<Clip>, Unsnapshottable> {
                self.0.snapshot_clipboard()
            }
            fn set_clipboard(&self, clips: &[Clip]) -> Result<u32, ClipboardRefusal> {
                self.0.set_clipboard(clips)
            }
            fn restore_clipboard(
                &self,
                clips: &[Clip],
                written: u32,
            ) -> Result<bool, ClipboardRefusal> {
                self.0.restore_clipboard(clips, written)
            }
            fn open_url(&self, url: &str) -> bool {
                self.0.open_url(url)
            }
            fn selected_in_list(&self, window: Hwnd, list: &str) -> Option<String> {
                self.0.selected_in_list(window, list)
            }
        }
        assert!(matches!(
            Windows::new(Blind(Fake::desktop())),
            Err(HostError::Unsupported(_))
        ));
    }

    #[test]
    fn audio_paste_never_refocuses_or_submits_the_draft() {
        for (window, reused, expected) in [
            (Some(EDITOR), false, AudioDelivery::PasteRequested),
            (Some(EDITOR), true, AudioDelivery::Copied),
            (Some(OTHER), false, AudioDelivery::Copied),
            (Some(NOTEPAD), false, AudioDelivery::Copied),
            (None, false, AudioDelivery::Copied),
        ] {
            let desktop = windows(Fake::desktop());
            let notepad = desktop.audio_target().unwrap();
            assert_eq!(notepad.and_then(|target| target.window()), Some(NOTEPAD));
            desktop.api.with(|state| state.foreground = Some(EDITOR));
            let bound = desktop.audio_target().unwrap().unwrap();
            desktop.api.with(|state| {
                state.foreground = window;
                if reused {
                    state.processes.get_mut(&EDITOR).unwrap().identity.started += 1;
                }
            });
            assert_eq!(
                desktop.copy_audio(Path::new(r"C:\clip.wav"), Some(&bound)),
                Ok(expected)
            );
            desktop.api.read(|state| {
                assert_eq!(state.focused, Vec::<Hwnd>::new());
                if expected == AudioDelivery::PasteRequested {
                    assert_eq!(state.sent, [ctrl_v()]);
                } else {
                    assert_eq!(state.sent, Vec::<Vec<KeyEvent>>::new());
                }
            });
        }
    }

    #[test]
    fn pasting_into_the_bound_foreground_sets_the_clipboard_with_crlf_and_sends_one_batch() {
        let return_key = virtual_tap(VK_RETURN).to_vec();
        for (words, enter, copied, events) in [
            (
                "aé👋\nline",
                true,
                Some("aé👋\r\nline"),
                [ctrl_v(), return_key.clone()].concat(),
            ),
            ("hi", false, Some("hi"), ctrl_v()),
            ("", true, None, return_key),
            ("", false, None, Vec::new()),
        ] {
            let desktop = windows(Fake::desktop());
            let target = desktop.capture_target().unwrap();

            desktop.deliver(&target, &text(words), enter).unwrap();

            let sent = desktop.api.read(|state| state.sent.clone());
            let expected = if events.is_empty() {
                vec![]
            } else {
                vec![events]
            };
            assert_eq!(sent, expected, "{words:?} enter={enter}");
            assert_eq!(
                desktop.api.read(texts),
                copied.map(str::to_owned).into_iter().collect::<Vec<_>>(),
                "{words:?}"
            );
            assert!(desktop.api.read(|state| state.focused.is_empty()));
        }
    }

    #[test]
    fn a_changed_foreground_gets_one_focus_attempt_and_pastes_only_if_it_works() {
        for (grants, pasted) in [(Some(NOTEPAD), true), (None, false)] {
            let desktop = windows(Fake::desktop());
            let target = desktop.capture_target().unwrap();
            desktop.api.with(|state| {
                state.foreground = Some(EDITOR);
                state.focus_grants = grants;
            });

            let result = desktop.deliver(&target, &text("hi"), false);

            assert_eq!(desktop.api.read(|state| state.focused.clone()), [NOTEPAD]);
            assert_eq!(
                desktop.api.read(|state| state.sent.len()),
                usize::from(pasted)
            );
            assert_eq!(desktop.api.read(texts), ["hi"]);
            if pasted {
                result.unwrap();
            } else {
                assert_eq!(
                    nothing_typed_text(result.unwrap_err()),
                    "The window changed. Nothing was pasted."
                );
            }
        }
    }

    fn shell_in_front(state: &mut State, class: &str) {
        state.foreground = Some(SHELL);
        state
            .processes
            .insert(SHELL, process(4, "explorer.exe", Some(MEDIUM)));
        state.classes.insert(SHELL, class.to_owned());
    }

    #[test]
    fn only_explorer_owned_shell_classes_are_skipped_at_wake() {
        for (class, owner, expected) in [
            ("Progman", "explorer.exe", "notepad.exe"),
            ("WorkerW", "explorer.exe", "notepad.exe"),
            ("Shell_TrayWnd", "explorer.exe", "notepad.exe"),
            ("Shell_SecondaryTrayWnd", "explorer.exe", "notepad.exe"),
            (
                "TopLevelWindowForOverflowXamlIsland",
                "explorer.exe",
                "notepad.exe",
            ),
            ("Shell_TrayWnd", "calc.exe", "calc.exe"),
            ("CabinetWClass", "explorer.exe", "explorer.exe"),
        ] {
            let desktop = windows(Fake::desktop());
            desktop.api.with(|state| {
                state.foreground = Some(OTHER);
                state
                    .processes
                    .insert(OTHER, process(5, owner, Some(MEDIUM)));
                state.classes.insert(OTHER, class.to_owned());
            });

            let bound = desktop.capture_target().unwrap();
            assert_eq!(
                desktop.writing_target(&bound).unwrap().app(),
                expected,
                "{class} owned by {owner}"
            );
        }
    }

    #[test]
    fn a_shell_in_front_with_no_other_window_leaves_nothing_to_write_to() {
        let desktop = windows(Fake::desktop());
        desktop.api.with(|state| {
            shell_in_front(state, "Shell_TrayWnd");
            state.stack = vec![SHELL];
        });

        let bound = desktop.capture_target().unwrap();

        assert!(
            desktop.writing_target(&bound).is_err(),
            "no real window should be bound when only the shell is there"
        );
    }

    #[test]
    fn a_shell_in_front_at_delivery_pastes_only_when_the_bound_window_comes_back() {
        for (grants_after, pasted) in [(Some(4), true), (None, false)] {
            let desktop = windows(Fake::desktop());
            let target = desktop.capture_target().unwrap();
            desktop.api.with(|state| {
                shell_in_front(state, "Shell_TrayWnd");
                state.foreground_after = grants_after.map(|count| (count, NOTEPAD));
            });

            let result = desktop.deliver(&target, &text("hi"), false);

            assert!(result.is_ok(), "{result:?}");
            let sent = desktop.api.read(|state| state.sent.clone());
            assert_eq!(!sent.is_empty(), pasted, "{grants_after:?}");
            assert_eq!(desktop.api.read(texts), ["hi"]);
            let sleeps = desktop.api.read(|state| state.sleeps.clone());
            let expected = if pasted { 2 } else { SHELL_POLLS };
            assert_eq!(sleeps, vec![SHELL_POLL; expected], "{grants_after:?}");
            let restored = desktop.restore_clipboard().unwrap();
            assert_eq!(
                matches!(restored, Restored::Back { .. }),
                pasted,
                "only a paste gives the clipboard back: {restored:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_shell_in_front_says_the_text_was_copied_instead_of_delivered() {
        let desktop = windows(Fake::desktop());
        desktop
            .api
            .with(|state| shell_in_front(state, "Shell_TrayWnd"));
        let delivery = Delivery::new(desktop);
        let recorder = Recorder::disabled();
        let config = DesktopConfig::from_json_str("{}").unwrap();

        let bound = delivery.bind(&recorder).await;
        let finished = delivery
            .finish(
                &crate::engine::CaptureOutcome::Accepted(crate::capture::CaptureRequest {
                    route: crate::capture::CaptureRoute::Paste,
                    text: "hi".to_owned(),
                }),
                &bound,
                &config,
                &recorder,
            )
            .await
            .unwrap();

        assert_eq!(
            finished.notice,
            "Copied — the desktop was in front. Press Ctrl+V to paste."
        );
        assert!(finished.delivered, "the copy is still a delivery");
    }

    #[tokio::test]
    async fn shell_metrics_name_the_class_and_never_a_window_title() {
        let root =
            std::env::temp_dir().join(format!("thalvi-shell-metrics-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let recorder = Recorder::in_dir(
            crate::metrics::RecordKinds {
                metrics: true,
                text: false,
                audio: false,
            },
            &root,
        )
        .unwrap();
        let desktop = windows(Fake::desktop());
        desktop.api.with(|state| {
            state.titles.insert(NOTEPAD, "private title".to_owned());
            shell_in_front(state, "Shell_TrayWnd");
        });
        let delivery = Delivery::new(desktop);
        let config = DesktopConfig::from_json_str("{}").unwrap();

        let bound = delivery.bind(&recorder).await;
        delivery
            .finish(
                &crate::engine::CaptureOutcome::Accepted(crate::capture::CaptureRequest {
                    route: crate::capture::CaptureRoute::Paste,
                    text: "hi".to_owned(),
                }),
                &bound,
                &config,
                &recorder,
            )
            .await;
        recorder.finish().await;

        let written = std::fs::read_to_string(root.join("metrics.jsonl")).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert!(written.contains("Shell_TrayWnd"), "{written}");
        assert!(!written.contains("private title"), "{written}");
    }

    #[test]
    fn a_closed_window_or_reused_handle_or_reused_pid_never_matches() {
        let reused = [
            ("closed", None),
            (
                "handle reused by another program",
                Some(process(7, "calc.exe", Some(MEDIUM))),
            ),
            (
                "same pid started later",
                Some(Process {
                    identity: Identity {
                        started: 5_000,
                        ..identity(1, "notepad.exe")
                    },
                    integrity: Some(MEDIUM),
                }),
            ),
        ];
        for (case, now) in reused {
            let desktop = windows(Fake::desktop());
            let target = desktop.capture_target().unwrap();
            desktop.api.with(|state| {
                match now {
                    Some(process) => state.processes.insert(NOTEPAD, process),
                    None => state.processes.remove(&NOTEPAD),
                };
            });

            let notice =
                nothing_typed_text(desktop.deliver(&target, &text("hi"), true).unwrap_err());

            assert_eq!(notice, "The window closed. Nothing was pasted.", "{case}");
            assert_eq!(desktop.api.read(texts), ["hi"]);
            assert!(
                desktop
                    .api
                    .read(|state| state.sent.is_empty() && state.focused.is_empty()),
                "{case}"
            );
        }
    }

    #[test]
    fn a_target_with_more_permissions_than_thalvi_is_refused_before_any_input() {
        for (integrity, allowed) in [
            (Some(MEDIUM), true),
            (Some(0x1000), true),
            (Some(HIGH), false),
            (None, false),
        ] {
            let desktop = windows(Fake::desktop());
            desktop.api.with(|state| {
                state.processes.get_mut(&NOTEPAD).unwrap().integrity = integrity;
                state.foreground = Some(EDITOR);
                state.focus_grants = Some(NOTEPAD);
            });
            let target = Target::Window {
                window: NOTEPAD,
                identity: identity(1, "notepad.exe"),
                title: String::new(),
                terminal: false,
            };

            let result = desktop.deliver(&target, &text("hi"), false);

            assert_eq!(result.is_ok(), allowed, "{integrity:?}");
            if !allowed {
                assert!(
                    nothing_typed_text(result.unwrap_err()).contains("administrator"),
                    "{integrity:?}"
                );
                assert!(
                    desktop
                        .api
                        .read(|state| state.sent.is_empty() && state.focused.is_empty())
                );
            }
        }
    }

    #[test]
    fn a_paste_that_windows_cut_short_is_reported_once_and_releases_the_keys_it_pressed() {
        let key_up = |key| KeyEvent { key, release: true };
        // The batch is Ctrl down, V down, V up, Ctrl up, Return down, Return up.
        for (accepted, released) in [
            (1, vec![key_up(VK_CONTROL)]),
            (2, vec![key_up(VK_V), key_up(VK_CONTROL)]),
            (3, vec![key_up(VK_CONTROL)]),
            (4, vec![]),
            (5, vec![key_up(VK_RETURN)]),
        ] {
            let desktop = windows(Fake::desktop());
            let target = desktop.capture_target().unwrap();
            desktop.api.with(|state| state.accepts = Some(accepted));

            let error = desktop.deliver(&target, &text("hello"), true).unwrap_err();

            assert!(
                matches!(&error, HostError::MaybePartial(notice) if notice == MAYBE_PASTED),
                "{accepted}: {error:?}"
            );
            let sent = desktop.api.read(|state| state.sent.clone());
            assert_eq!(
                sent.len(),
                1 + usize::from(!released.is_empty()),
                "{accepted}"
            );
            assert_eq!(
                sent.get(1).cloned().unwrap_or_default(),
                released,
                "{accepted}"
            );
        }

        // Windows refusing the key-ups too is told, since Ctrl would stay down.
        let desktop = windows(Fake::desktop());
        let target = desktop.capture_target().unwrap();
        desktop.api.with(|state| {
            state.accepts = Some(2);
            state.later_accepts = Some(1);
        });
        let error = desktop.deliver(&target, &text("hello"), true).unwrap_err();
        assert!(
            matches!(&error, HostError::MaybePartial(notice) if notice.starts_with(MAYBE_PASTED) && notice.contains("still be held down")),
            "{error:?}"
        );
        assert_eq!(desktop.api.read(|state| state.sent.len()), 2);

        let desktop = windows(Fake::desktop());
        let target = desktop.capture_target().unwrap();
        desktop.api.with(|state| state.accepts = Some(0));
        let error = desktop.deliver(&target, &text("hello"), true).unwrap_err();
        assert!(matches!(error, HostError::NothingTyped(_)), "{error:?}");
        assert_eq!(desktop.api.read(|state| state.sent.len()), 1);
    }

    #[test]
    fn switching_to_an_app_takes_its_most_recent_window_and_presses_the_shortcut() {
        for (case, minimized, chosen) in [
            ("none minimized", vec![], OTHER),
            ("only window minimized", vec![OTHER], OTHER),
            ("open before minimized", vec![OTHER], EDITOR),
        ] {
            let desktop = windows(Fake::desktop());
            desktop.api.with(|state| {
                state.focus_grants = Some(chosen);
                state.minimized = minimized;
                if case == "only window minimized" {
                    state.stack.retain(|window| *window != EDITOR);
                }
            });
            let shortcut = Shortcut {
                modifiers: vec![Modifier::Ctrl, Modifier::Shift],
                key: "k".to_owned(),
            };

            let target = desktop
                .focus_app(&app(&["t3 code.EXE"], Some(shortcut)))
                .unwrap();

            desktop.api.read(|state| {
                assert_eq!(state.focused, [chosen], "{case}");
                assert!(!state.minimized.contains(&chosen), "{case}");
            });
            assert_eq!(target.window(), Some(chosen), "{case}");
            let pid = if chosen == OTHER { 3 } else { 2 };
            assert_eq!(
                target.identity(),
                Some(&identity(pid, "T3 Code.exe")),
                "{case}"
            );
            let expected: Vec<KeyEvent> = [
                tap(0x11)[0],
                tap(0x10)[0],
                virtual_tap(0x4B)[0],
                virtual_tap(0x4B)[1],
                tap(0x10)[1],
                tap(0x11)[1],
            ]
            .to_vec();
            assert_eq!(
                desktop.api.read(|state| state.sent.clone()),
                [expected],
                "{case}"
            );
        }
    }

    #[test]
    fn switching_to_an_app_that_is_already_in_front_presses_only_the_shortcut() {
        let desktop = windows(Fake::desktop());
        let shortcut = Shortcut {
            modifiers: Vec::new(),
            key: "Return".to_owned(),
        };

        desktop
            .focus_app(&app(&["notepad.exe"], Some(shortcut)))
            .unwrap();

        assert!(desktop.api.read(|state| state.focused.is_empty()));
        assert_eq!(
            desktop.api.read(|state| state.sent.clone()),
            [virtual_tap(VK_RETURN).to_vec()]
        );
    }

    #[test]
    fn switching_fails_in_plain_words_presses_nothing_or_reports_a_cut_short_shortcut() {
        enum Failure {
            Said(&'static str),
            MaybePartial,
        }
        let shortcut = || {
            Some(Shortcut {
                modifiers: Vec::new(),
                key: "k".to_owned(),
            })
        };
        let cases = [
            (
                "no executables",
                app(&[], None),
                None,
                Failure::Said("no Windows program name"),
            ),
            (
                "not running",
                app(&["slack.exe"], shortcut()),
                None,
                Failure::Said("not open"),
            ),
            (
                "unknown key",
                app(
                    &["T3 Code.exe"],
                    Some(Shortcut {
                        modifiers: Vec::new(),
                        key: "Hyper_L".to_owned(),
                    }),
                ),
                None,
                Failure::Said("no key called Hyper_L"),
            ),
            (
                "focus refused",
                app(&["T3 Code.exe"], shortcut()),
                None,
                Failure::Said("did not let Thalvi switch"),
            ),
            (
                "elevated app",
                app(&["T3 Code.exe"], shortcut()),
                Some(HIGH),
                Failure::Said("administrator"),
            ),
            (
                "shortcut cut short",
                app(
                    &["notepad.exe"],
                    Some(Shortcut {
                        modifiers: vec![Modifier::Alt],
                        key: "F4".to_owned(),
                    }),
                ),
                None,
                Failure::MaybePartial,
            ),
        ];
        for (case, app, integrity, expected) in cases {
            let desktop = windows(Fake::desktop());
            if let Some(level) = integrity {
                desktop.api.with(|state| {
                    for window in [EDITOR, OTHER] {
                        state.processes.get_mut(&window).unwrap().integrity = Some(level);
                    }
                });
            }
            if matches!(expected, Failure::MaybePartial) {
                desktop.api.with(|state| state.accepts = Some(1));
            }

            let error = desktop.focus_app(&app).unwrap_err();

            match (error, expected) {
                (
                    HostError::Unsupported(notice) | HostError::NothingTyped(notice),
                    Failure::Said(expected),
                ) => {
                    assert!(notice.contains(expected), "{case}: {notice}");
                    assert!(desktop.api.read(|state| state.sent.is_empty()), "{case}");
                    if case != "focus refused" {
                        assert!(desktop.api.read(|state| state.focused.is_empty()), "{case}");
                    }
                }
                (HostError::MaybePartial(_), Failure::MaybePartial) => {}
                (error, _) => panic!("{case}: {error:?}"),
            }
        }
    }

    #[test]
    fn key_names_map_to_virtual_keys() {
        for (name, code) in [
            ("k", Some(0x4B)),
            ("K", Some(0x4B)),
            ("7", Some(0x37)),
            ("F1", Some(0x70)),
            ("f24", Some(0x87)),
            ("F25", None),
            ("F0", None),
            ("Return", Some(0x0D)),
            ("tab", Some(0x09)),
            ("Escape", Some(0x1B)),
            ("space", Some(0x20)),
            ("BackSpace", Some(0x08)),
            ("Hyper_L", None),
        ] {
            assert_eq!(virtual_key(name), code, "{name}");
        }
    }

    #[test]
    fn the_clipboard_and_the_browser_report_what_windows_refused() {
        let desktop = windows(Fake::desktop());
        let url = WebUrl::parse("https://github.com/NotPellew/Thalvi").unwrap();

        desktop.copy("kept").unwrap();
        desktop.open_url(&url).unwrap();
        desktop
            .open_folder(Path::new(r"C:\Users\me\thalvi"))
            .unwrap();
        assert_eq!(desktop.api.read(texts), ["kept"]);
        assert_eq!(
            desktop.api.read(|state| state.opened.clone()),
            ["https://github.com/NotPellew/Thalvi", r"C:\Users\me\thalvi"]
        );

        let recording = Path::new(r"C:\Temp\clip.wav");
        desktop.copy_audio(recording, None).unwrap();
        desktop.api.read(|state| {
            assert_eq!(state.sent, Vec::<Vec<KeyEvent>>::new());
            assert_eq!(state.focused, Vec::<Hwnd>::new());
            assert_eq!(text_of(&state.clipboard), None);
        });

        for (refusal, reason) in [
            (ClipboardRefusal::Busy, "another program is holding it"),
            (ClipboardRefusal::NotEmptied, "it could not be emptied"),
            (
                ClipboardRefusal::Unmarked,
                "it would not keep the copy out of clipboard history and cloud sync",
            ),
            (ClipboardRefusal::Refused, "it would not take the copy"),
        ] {
            desktop
                .api
                .with(|state| state.clipboard_refuses = Some(refusal));
            let notice = format!("Windows would not let Thalvi use the clipboard: {reason}.");
            assert_eq!(
                nothing_typed_text(desktop.copy("lost").unwrap_err()),
                notice
            );
            assert_eq!(
                nothing_typed_text(desktop.copy_audio(recording, None).unwrap_err()),
                notice
            );
            let target = desktop.capture_target().unwrap();
            assert_eq!(
                nothing_typed_text(desktop.deliver(&target, &text("lost"), true).unwrap_err()),
                notice
            );
            assert!(desktop.api.read(|state| state.sent.is_empty()));
        }
        desktop.api.with(|state| state.browser_open = false);
        assert_eq!(
            nothing_typed_text(desktop.open_url(&url).unwrap_err()),
            "Windows could not open the web address."
        );
        assert_eq!(
            nothing_typed_text(desktop.open_folder(Path::new("x")).unwrap_err()),
            "Windows could not open the folder."
        );
    }

    fn html() -> Clip {
        Clip {
            format: Format::Id(0xC0F0),
            data: Data::Bytes(b"<b>mine</b>".to_vec()),
        }
    }

    fn plain(text: &str) -> Clip {
        dictation(text).pop().unwrap()
    }

    fn marked(clips: &[Clip]) -> Vec<&'static str> {
        clips
            .iter()
            .filter_map(|clip| match clip.format {
                Format::Mark(name) => Some(name),
                Format::Id(_) => None,
            })
            .collect()
    }

    #[test]
    fn formats_windows_makes_from_another_are_skipped_and_handles_refuse_the_snapshot() {
        const HTML: u32 = 0xC0F0;
        for (format, listed, copied) in [
            (
                CF_UNICODETEXT,
                &[CF_UNICODETEXT, CF_TEXT][..],
                CopiedAs::Bytes,
            ),
            (CF_TEXT, &[CF_UNICODETEXT, CF_TEXT], CopiedAs::Synthesized),
            (
                CF_OEMTEXT,
                &[CF_UNICODETEXT, CF_OEMTEXT],
                CopiedAs::Synthesized,
            ),
            (CF_TEXT, &[CF_TEXT], CopiedAs::Bytes),
            (HTML, &[HTML], CopiedAs::Bytes),
            (15, &[15], CopiedAs::Bytes),
            (CF_DIB, &[CF_DIB, CF_BITMAP], CopiedAs::Bytes),
            (CF_DIBV5, &[CF_DIBV5, CF_BITMAP], CopiedAs::Bytes),
            (CF_BITMAP, &[CF_DIB, CF_BITMAP], CopiedAs::Synthesized),
            (CF_BITMAP, &[CF_DIBV5, CF_BITMAP], CopiedAs::Synthesized),
            (CF_PALETTE, &[CF_DIB, CF_PALETTE], CopiedAs::Synthesized),
            (CF_BITMAP, &[CF_BITMAP], CopiedAs::Handle),
            (
                CF_ENHMETAFILE,
                &[CF_ENHMETAFILE],
                CopiedAs::EnhancedMetafile,
            ),
            (
                CF_METAFILEPICT,
                &[CF_ENHMETAFILE, CF_METAFILEPICT],
                CopiedAs::Synthesized,
            ),
            (CF_METAFILEPICT, &[CF_METAFILEPICT], CopiedAs::Handle),
            (0x80, &[0x80], CopiedAs::Handle),
            (0x8E, &[0x8E], CopiedAs::Handle),
            (0x200, &[0x200], CopiedAs::Handle),
            (0x3FF, &[0x3FF], CopiedAs::Handle),
        ] {
            assert_eq!(
                copied_as(format, listed),
                copied,
                "{format:#x} in {listed:?}"
            );
        }
    }

    #[test]
    fn a_paste_gives_the_clipboard_back_unmarked_unless_something_newer_was_copied() {
        #[derive(Debug)]
        enum Case {
            Mine,
            Empty,
            CantCopy,
            CopiedOver,
            PastedAgain,
            FailedPaste,
        }
        let mine = vec![html(), plain("mine")];
        let back = |clips: &[Clip]| Restored::Back {
            formats: clips.len(),
            bytes: clips.iter().map(|clip| clip.data.len()).sum(),
            skipped_formats: 0,
            snapshot: Duration::ZERO,
        };
        let kept = Restored::Kept {
            why: "handle",
            snapshot: Duration::ZERO,
        };
        for (case, expected, after) in [
            (Case::Mine, back(&mine), mine.clone()),
            (Case::Empty, back(&[]), Vec::new()),
            (Case::CantCopy, kept, dictation("hi")),
            (Case::CopiedOver, Restored::Newer, vec![plain("newer")]),
            (Case::PastedAgain, back(&mine), mine.clone()),
            (Case::FailedPaste, Restored::Nothing, dictation("again")),
        ] {
            let desktop = windows(Fake::desktop());
            desktop.api.with(|state| {
                state.clipboard = mine.clone();
                match case {
                    Case::Empty => state.clipboard.clear(),
                    Case::CantCopy => {
                        state.snapshot_refuses = Some(Unsnapshottable::Handle(CF_BITMAP));
                    }
                    _ => {}
                }
            });
            let target = desktop.capture_target().unwrap();
            assert_eq!(
                desktop.deliver(&target, &text("hi"), false),
                Ok(Delivered::InWindow)
            );
            match case {
                Case::CopiedOver => desktop.api.copied(vec![plain("newer")]),
                Case::PastedAgain => {
                    desktop.deliver(&target, &text("again"), true).unwrap();
                }
                Case::FailedPaste => {
                    desktop.api.with(|state| state.foreground = Some(EDITOR));
                    desktop.deliver(&target, &text("again"), false).unwrap_err();
                }
                Case::Mine | Case::Empty | Case::CantCopy => {}
            }

            let untimed = match desktop.restore_clipboard().unwrap() {
                Restored::Back {
                    formats,
                    bytes,
                    skipped_formats,
                    ..
                } => Restored::Back {
                    formats,
                    bytes,
                    skipped_formats,
                    snapshot: Duration::ZERO,
                },
                Restored::Kept { why, .. } => Restored::Kept {
                    why,
                    snapshot: Duration::ZERO,
                },
                other => other,
            };

            assert_eq!(untimed, expected, "{case:?}");
            assert_eq!(
                desktop.api.read(|state| state.clipboard.clone()),
                after,
                "{case:?}"
            );
            let writes = desktop.api.read(|state| state.writes.clone());
            assert_eq!(
                marked(&writes[0]),
                clipboard::MARKS,
                "{case:?}: the dictation is marked"
            );
            if matches!(expected, Restored::Back { .. }) {
                assert!(
                    marked(writes.last().unwrap()).is_empty(),
                    "{case:?}: the restore is not"
                );
            }
            assert_eq!(
                desktop.restore_clipboard(),
                Ok(Restored::Nothing),
                "{case:?}: a paste is put back once"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_paste_restores_the_clipboard_after_500_ms_but_never_over_a_newer_copy() {
        use crate::capture::{CaptureRequest, CaptureRoute};
        use crate::config::DesktopConfig;
        use crate::delivery::Delivery;
        use crate::engine::CaptureOutcome;
        use crate::metrics::Recorder;

        let mine = vec![html(), plain("mine")];
        for (copied_meanwhile, after) in [(false, mine.clone()), (true, vec![plain("newer")])] {
            let delivery = Delivery::new(windows(Fake::desktop()));
            let fake = &delivery.host().api;
            fake.with(|state| state.clipboard = mine.clone());
            let recorder = Recorder::disabled();
            let config = DesktopConfig::from_json_str("{}").unwrap();
            let bound = delivery.bind(&recorder).await;
            let paste = CaptureOutcome::Accepted(CaptureRequest {
                route: CaptureRoute::Paste,
                text: "hi".to_owned(),
            });
            assert!(
                delivery
                    .finish(&paste, &bound, &config, &recorder)
                    .await
                    .unwrap()
                    .delivered
            );

            tokio::time::advance(Duration::from_millis(200)).await;
            if copied_meanwhile {
                fake.copied(vec![plain("newer")]);
            }
            tokio::time::advance(Duration::from_millis(299)).await;
            assert_eq!(
                fake.read(|state| state.writes.len()),
                1,
                "not before 500 ms"
            );
            assert!(delivery.restored().await);

            assert_eq!(fake.read(|state| state.clipboard.clone()), after);
            assert_eq!(
                fake.read(|state| state.writes.len()),
                1 + usize::from(!copied_meanwhile)
            );
        }
    }

    #[test]
    fn the_real_process_lookup_reads_this_test_process() {
        let me = win32::process_by_pid(std::process::id()).unwrap();
        let exe = std::env::current_exe().unwrap();
        assert_eq!(
            me.identity.executable,
            exe.file_name().unwrap().to_string_lossy()
        );
        assert!(me.identity.started > 0);
        assert_eq!(me.integrity, Real.own_integrity());
        assert!(me.integrity.is_some());
    }
}
