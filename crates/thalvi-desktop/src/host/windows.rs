//! Windows host: window identity, the clipboard and `SendInput` key presses, over a small Win32 seam.

mod overlay;
mod pipe;
mod win32;

use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use super::{
    App, AppMatchLimit, Delivered, HoldReport, HoldSource, Host, HostError, MAYBE_PASTED, Modifier,
    PasteText, RequestServer, ShellCheck, StatusAnnouncer, WebUrl, WindowApp,
};
use crate::hold::{HoldChange, KeyBind, KeyName};
use crate::learn::{FieldLimit, FieldProbe};
pub use overlay::{OverlayPlan, OverlaySurface, OverlayWaker};
pub use win32::Real;

/// Thalvi does not announce its status to Windows screen readers yet (#775).
pub fn status_announcer() -> Option<Arc<dyn StatusAnnouncer>> {
    None
}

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
pub trait Win32: Send + Sync {
    fn foreground(&self) -> Option<Hwnd>;
    /// The window's title, read once when it is bound. Empty when Windows will not say.
    fn title(&self, window: Hwnd) -> String;
    /// The window's class name; empty when the window no longer exists.
    fn class(&self, window: Hwnd) -> String;
    /// `None` when the window no longer exists or its process cannot be read.
    fn process(&self, window: Hwnd) -> Option<Process>;
    /// Visible top-level windows, most recently active first.
    fn top_level_windows(&self) -> Vec<Hwnd>;
    /// Asks Windows once to bring `window` to the front; Windows may refuse.
    fn focus(&self, window: Hwnd);
    /// Waits between polls of the foreground window. The test seam does not block.
    fn sleep(&self, duration: Duration);
    fn own_integrity(&self) -> Option<u32>;
    /// How many events Windows accepted.
    fn send_input(&self, events: &[KeyEvent]) -> usize;
    fn set_clipboard(&self, text: &str) -> bool;
    fn open_url(&self, url: &str) -> bool;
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
    api: A,
    own_integrity: u32,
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

    /// The keys a config without hold keys gets on this desktop: the hold key, then the write key.
    #[must_use]
    pub fn default_hold_keys() -> (KeyName, KeyName) {
        (KeyName::alt_z(), KeyName::alt_x())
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

impl<A: Win32> Windows<A> {
    fn new(api: A) -> Result<Self, HostError> {
        let own_integrity = api.own_integrity().ok_or_else(|| {
            HostError::Unsupported(
                "Thalvi could not read its own permission level from Windows.".to_owned(),
            )
        })?;
        Ok(Self { api, own_integrity })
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

    fn watch_field(&self, _target: &Target) -> Result<Box<dyn FieldProbe>, FieldLimit> {
        Err(FieldLimit::Desktop(
            "Learning from corrections isn't available on this desktop yet.",
        ))
    }

    fn learn_fields(&self, _on: bool) -> Result<(), FieldLimit> {
        Err(FieldLimit::Desktop(
            "Learning from corrections isn't available on this desktop yet.",
        ))
    }

    fn capture_target(&self) -> Result<Target, HostError> {
        let window = self.api.foreground().ok_or_else(|| {
            nothing_typed("No window is in front, so Thalvi has nowhere to paste.")
        })?;
        let process = self.api.process(window).ok_or_else(|| {
            nothing_typed("Thalvi could not tell which program the window in front belongs to.")
        })?;
        if let Some(shell) = shell_check(&self.api, window) {
            let previous = self.api.top_level_windows().into_iter().find_map(|window| {
                let process = self.api.process(window)?;
                (!process
                    .identity
                    .executable
                    .eq_ignore_ascii_case("explorer.exe")
                    && shell_check(&self.api, window).is_none())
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
        // Copied first, so the text is on the clipboard whatever happens to the window.
        let paste = !text.as_str().is_empty();
        if paste {
            self.copy(text.as_str())?;
        }
        if let Some(shell) = target.shell() {
            return Ok(Delivered::CopiedFromShell(shell.clone()));
        }
        let window = target
            .window()
            .ok_or_else(|| nothing_typed("The window closed. Nothing was pasted."))?;
        let process = self.live_process(target)?;
        self.check_input_reaches(&process)?;
        let events = paste_events(paste, enter);
        let shell = self
            .api
            .foreground()
            .and_then(|front| shell_check(&self.api, front));
        if let Some(shell) = shell {
            self.api.focus(window);
            if self.wait_for_front(window) {
                self.send(&events, MAYBE_PASTED)
                    .map(|()| Delivered::InWindowAfterShell(shell))
            } else {
                Ok(Delivered::CopiedFromShell(shell))
            }
        } else if !self.in_front(window) {
            Err(nothing_typed("The window changed. Nothing was pasted."))
        } else {
            self.send(&events, MAYBE_PASTED)
                .map(|()| Delivered::InWindow)
        }
    }

    fn copy(&self, text: &str) -> Result<(), HostError> {
        // Windows text uses CRLF line breaks, and some programs show a lone LF as one line.
        let text = text.replace("\r\n", "\n").replace('\n', "\r\n");
        if self.api.set_clipboard(&text) {
            Ok(())
        } else {
            Err(nothing_typed(
                "Windows would not let Thalvi use the clipboard.",
            ))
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
            .top_level_windows()
            .into_iter()
            .find_map(|window| {
                let process = self.api.process(window)?;
                app.executables
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&process.identity.executable))
                    .then_some((window, process))
            })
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

fn nothing_typed(notice: &str) -> HostError {
    HostError::NothingTyped(notice.to_owned())
}

const VK_RETURN: u16 = 0x0D;
const VK_CONTROL: u16 = 0x11;
const VK_V: u16 = 0x56;

fn tap(key: u16) -> [KeyEvent; 2] {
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
    use crate::host::Shortcut;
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
        /// Window that `focus` brings to the front; `None` when Windows refuses.
        focus_grants: Option<Hwnd>,
        /// Durations of the foreground polls; the fake clock never actually waits.
        sleeps: Vec<Duration>,
        accepts: Option<usize>,
        /// How many events of a batch after the first Windows accepts; `accepts` when unset.
        later_accepts: Option<usize>,
        focused: Vec<Hwnd>,
        sent: Vec<Vec<KeyEvent>>,
        clipboard: Vec<String>,
        clipboard_open: bool,
        opened: Vec<String>,
        browser_open: bool,
        titles: HashMap<Hwnd, String>,
        classes: HashMap<Hwnd, String>,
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
                clipboard_open: true,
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
        fn top_level_windows(&self) -> Vec<Hwnd> {
            self.read(|state| state.stack.clone())
        }
        fn focus(&self, window: Hwnd) {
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
        fn set_clipboard(&self, text: &str) -> bool {
            let mut state = self.0.lock().unwrap();
            if state.clipboard_open {
                state.clipboard.push(text.to_owned());
            }
            state.clipboard_open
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
            fn top_level_windows(&self) -> Vec<Hwnd> {
                self.0.top_level_windows()
            }
            fn focus(&self, window: Hwnd) {
                self.0.focus(window);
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
            fn set_clipboard(&self, text: &str) -> bool {
                self.0.set_clipboard(text)
            }
            fn open_url(&self, url: &str) -> bool {
                self.0.open_url(url)
            }
        }
        assert!(matches!(
            Windows::new(Blind(Fake::desktop())),
            Err(HostError::Unsupported(_))
        ));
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
                desktop.api.read(|state| state.clipboard.clone()),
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
            assert_eq!(desktop.api.read(|state| state.clipboard.clone()), ["hi"]);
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
            assert_eq!(desktop.api.read(|state| state.clipboard.clone()), ["hi"]);
            let sleeps = desktop.api.read(|state| state.sleeps.clone());
            let expected = if pasted { 2 } else { SHELL_POLLS };
            assert_eq!(sleeps, vec![SHELL_POLL; expected], "{grants_after:?}");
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
            assert_eq!(desktop.api.read(|state| state.clipboard.clone()), ["hi"]);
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
        let desktop = windows(Fake::desktop());
        desktop.api.with(|state| state.focus_grants = Some(OTHER));
        let shortcut = Shortcut {
            modifiers: vec![Modifier::Ctrl, Modifier::Shift],
            key: "k".to_owned(),
        };

        let target = desktop
            .focus_app(&app(&["t3 code.EXE"], Some(shortcut)))
            .unwrap();

        assert_eq!(desktop.api.read(|state| state.focused.clone()), [OTHER]);
        assert_eq!(target.window(), Some(OTHER));
        assert_eq!(target.identity(), Some(&identity(3, "T3 Code.exe")));
        let expected: Vec<KeyEvent> = [
            tap(0x11)[0],
            tap(0x10)[0],
            virtual_tap(0x4B)[0],
            virtual_tap(0x4B)[1],
            tap(0x10)[1],
            tap(0x11)[1],
        ]
        .to_vec();
        assert_eq!(desktop.api.read(|state| state.sent.clone()), [expected]);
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
        assert_eq!(desktop.api.read(|state| state.clipboard.clone()), ["kept"]);
        assert_eq!(
            desktop.api.read(|state| state.opened.clone()),
            ["https://github.com/NotPellew/Thalvi", r"C:\Users\me\thalvi"]
        );

        desktop.api.with(|state| {
            state.clipboard_open = false;
            state.browser_open = false;
        });
        assert_eq!(
            nothing_typed_text(desktop.copy("lost").unwrap_err()),
            "Windows would not let Thalvi use the clipboard."
        );
        let target = desktop.capture_target().unwrap();
        assert_eq!(
            nothing_typed_text(desktop.deliver(&target, &text("lost"), true).unwrap_err()),
            "Windows would not let Thalvi use the clipboard."
        );
        assert!(desktop.api.read(|state| state.sent.is_empty()));
        assert_eq!(
            nothing_typed_text(desktop.open_url(&url).unwrap_err()),
            "Windows could not open the web address."
        );
        assert_eq!(
            nothing_typed_text(desktop.open_folder(Path::new("x")).unwrap_err()),
            "Windows could not open the folder."
        );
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
