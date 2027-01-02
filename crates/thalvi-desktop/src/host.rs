//! The desktop host interface: bind the window a capture starts in, paste into it, and run desktop actions.

#[cfg(target_os = "linux")]
mod channel;
#[cfg(target_os = "linux")]
mod command;
#[cfg(target_os = "linux")]
mod gnome;
#[cfg(target_os = "linux")]
mod hyprland;
mod line;
mod screen;
pub use screen::follow_screen;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod windows;

use std::fmt;
use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::learn::{FieldLimit, FieldProbe};
use crate::report::UserError;

pub use line::refusal;

/// The title of the status overlay window, by which a desktop recognises it.
pub const OVERLAY_TITLE: &str = "Thalvi overlay";

/// The host for the desktop Thalvi runs on, and its status overlay's own surface and waker.
#[cfg(target_os = "linux")]
pub use linux::{
    APP_ID, Desktop, OverlayPlan, OverlaySurface, OverlayWaker, Session, pid_running,
    status_announcer,
};
#[cfg(target_os = "linux")]
pub(crate) use linux::{hold_port, memory_held, return_freed_memory, spawn_helper, spawn_on};
/// The host for the desktop Thalvi runs on, and its status overlay's own surface and waker.
#[cfg(target_os = "windows")]
pub use windows::{
    Desktop, OverlayPlan, OverlaySurface, OverlayWaker, pid_running, status_announcer,
};
#[cfg(target_os = "windows")]
pub(crate) use windows::{
    hold_port, loopback_server, memory_held, return_freed_memory, spawn_helper, spawn_on,
};

/// One overlay frame: `width` × `height` pixels of premultiplied BGRA, row by row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OverlayFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// What ended a wait on the overlay surface.
#[derive(Clone, Debug, PartialEq)]
pub enum OverlayEvent {
    /// Its [`OverlayWaker`] was called.
    Woken,
    /// The pointer pressed the overlay here, in points from its top-left corner.
    Press { x: f32, y: f32 },
    /// The wait reached its deadline.
    Due,
    /// The surface's connection or protocol failed; the overlay is no longer on screen.
    Lost(String),
    /// A show is still waiting for the compositor to place the surface.
    Pending,
}

/// What was seen when the Windows shell was in front, for opt-in metrics.
/// Holds a class name only, never a window title or dictated text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellCheck {
    /// The shell window's class name.
    pub class: String,
}

/// Where `deliver` left the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Delivered {
    /// Pasted into the target window.
    InWindow,
    /// Put on the clipboard for the user to paste; the desktop lets nothing paste for them.
    OnClipboard,
    /// The shell was in front; the text is on the clipboard and no keys were sent.
    CopiedFromShell(ShellCheck),
    /// The shell was in front, but the bound window came back and got the paste.
    InWindowAfterShell(ShellCheck),
}

impl Delivered {
    /// Whether the paste reached the bound window, so the clipboard gets back what it held.
    #[must_use]
    pub fn in_window(&self) -> bool {
        matches!(self, Self::InWindow | Self::InWindowAfterShell(_))
    }
}

/// Whether the desktop offers the opt-in switch that makes Thalvi press the paste keys itself
/// (GNOME through the `RemoteDesktop` portal), and how that is going.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PasteKeys {
    /// This desktop pastes the keys itself or never asks, so no switch is offered.
    NotOffered,
    /// The switch is offered; `problem` is the last reason a key press failed, in plain words,
    /// cleared by a successful paste or by turning the switch on again.
    Offered { problem: Option<String> },
}

/// One call the host made to its input session, for the opt-in metrics: a name, an outcome tag
/// and how long it took, never text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputCall {
    pub name: &'static str,
    pub outcome: &'static str,
    pub latency: Duration,
}

/// What became of the clipboard after a paste reached the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Restored {
    /// It holds again the `formats` formats and `bytes` bytes it held before the paste, leaving
    /// out any format that was too large or could not be read; reading them took `snapshot`.
    Back {
        formats: usize,
        bytes: usize,
        /// Formats whose full contents could not be read within the snapshot limits.
        skipped_formats: usize,
        snapshot: Duration,
    },
    /// Something was copied after the paste, so it was left alone.
    Newer,
    /// The dictation stays on it because what it held before could not be copied, for `why`.
    Kept {
        why: &'static str,
        snapshot: Duration,
    },
    /// No paste is waiting to be undone: none reached a window since the last restore.
    Nothing,
}

/// What a failed paste says when it is not known whether the text reached the window.
pub(crate) const MAYBE_PASTED: &str =
    "Thalvi may or may not have pasted the text. Check the window before trying again.";

/// Why a host action did not complete. The text is the plain notice shown to the user.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HostError {
    /// This desktop cannot do it.
    #[error("{0}")]
    Unsupported(String),
    /// It failed before any input reached a window.
    #[error("{0}")]
    NothingTyped(String),
    /// Some input may have reached a window.
    #[error("{0}")]
    MaybePartial(String),
}

impl UserError for HostError {
    fn headline(&self) -> String {
        match self {
            Self::Unsupported(_) => "Desktop can't do that — Settings",
            Self::NothingTyped(_) => "Nothing was pasted — Settings",
            Self::MaybePartial(_) => "Some text may have been pasted",
        }
        .to_owned()
    }
}

/// The notice and headline an overlay failure shows in the tray and Settings.
#[must_use]
pub fn overlay_failure(reason: &str) -> (&'static str, String) {
    (
        "Status overlay unavailable",
        format!("{reason} The status overlay stays off until it recovers."),
    )
}

/// `text` with line endings of any style as `\n`.
fn plain_breaks(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Text to paste: line breaks (as `\n`) and tabs, but no other control character, so pasting a
/// single line can only insert text and never act in a terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasteText(String);

impl PasteText {
    /// Line endings of any style become `\n`.
    ///
    /// # Errors
    /// [`HostError::NothingTyped`] when `text` holds a C0 or C1 control character other than a
    /// line break or tab.
    pub fn new(text: &str) -> Result<Self, HostError> {
        if text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            return Err(HostError::NothingTyped(
                "The text contains control characters that could act in the window. Nothing was pasted."
                    .to_owned(),
            ));
        }
        Ok(Self(plain_breaks(text)))
    }

    /// The checked text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// An `http` or `https` address, checked before it reaches the browser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebUrl(reqwest::Url);

impl WebUrl {
    /// # Errors
    /// [`HostError::NothingTyped`] unless `url` parses as `http` or `https` with a host.
    pub fn parse(url: &str) -> Result<Self, HostError> {
        reqwest::Url::parse(url)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some())
            .map(Self)
            .ok_or_else(|| HostError::NothingTyped("That is not a web address.".to_owned()))
    }

    /// The address as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

/// Keeps a desktop answering requests from other programs of the same user, such as a status bar or
/// an agent; dropping it stops. A request and its reply are each one line of JSON.
pub struct RequestServer {
    _stop_on_drop: Box<dyn Send + Sync>,
}

impl RequestServer {
    /// Wraps whatever stops the answering when dropped.
    pub fn new(stop_on_drop: impl Send + Sync + 'static) -> Self {
        Self {
            _stop_on_drop: Box::new(stop_on_drop),
        }
    }
}

/// Keeps a desktop reporting the hold key's presses and releases; dropping it stops, and lets the
/// key go if it was held.
pub struct HoldWatch {
    _stop_on_drop: Box<dyn Send>,
    configure: Option<Box<dyn Fn() -> bool + Send>>,
}

/// Where Thalvi's status goes for the desktop's screen reader.
pub trait StatusAnnouncer: Send + Sync {
    /// Says `announcement` once, without taking focus from the window the user is in.
    fn announce(&self, announcement: &str);
}

impl HoldWatch {
    /// Wraps whatever stops the watching when dropped.
    pub fn new(stop_on_drop: impl Send + 'static) -> Self {
        Self {
            _stop_on_drop: Box::new(stop_on_drop),
            configure: None,
        }
    }

    /// As [`Self::new`], for a desktop where `configure` may open its own dialog to change the keys.
    pub fn configurable(
        stop_on_drop: impl Send + 'static,
        configure: impl Fn() -> bool + Send + 'static,
    ) -> Self {
        Self {
            configure: Some(Box::new(configure)),
            ..Self::new(stop_on_drop)
        }
    }

    /// Opens the desktop's own dialog to change the keys; false when it has none to open.
    #[must_use]
    pub fn configure(&self) -> bool {
        self.configure.as_ref().is_some_and(|open| open())
    }
}

/// How a desktop reports the hold key.
pub enum HoldSource {
    /// The desktop reports the key until this is dropped, to the app's keyboard hook or to binds
    /// it added to the compositor.
    Watching(HoldWatch),
    /// The desktop gives the app no way to see the key, as `reason` says: not a failure, since
    /// the user did nothing wrong, but the key does nothing and Settings says why.
    Unavailable(&'static str),
    /// The desktop refused the keys for now; the watch binds them when the desktop reloads its config.
    Refused { reason: HostError, watch: HoldWatch },
}

/// Whether the desktop can currently report the hold keys, after their initial setup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoldReport {
    /// The keys cannot be used; the notice says why.
    Problem(String),
    /// The keys work again after the desktop reloaded its config.
    Working,
}

/// What the desktop tells while it watches the hold keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyReport {
    Hold(HoldReport),
    /// Where a desktop that hands out keys itself is with Thalvi's.
    Grant(KeyGrant),
    /// One call to that desktop, or one press of a key it gave, for the opt-in metrics.
    Call(InputCall),
}

/// What a desktop that hands out keys itself, as GNOME does, has given Thalvi.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum KeyGrant {
    /// The user has not set the keys up, or changed the rows since.
    NotSetUp,
    /// The desktop is asking the user.
    Asking,
    /// The keys work.
    Granted {
        /// What to press for each row, in the desktop's words; `None` when the user left it empty.
        triggers: Vec<Option<String>>,
    },
    /// The keys do not work, and why.
    Failed { reason: String },
}

/// Why the hold keys are watched now. A desktop that asks the user before it gives out keys asks
/// only for something the user just did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyRequest {
    /// Thalvi started.
    Start,
    /// The user changed the rows.
    Changed,
    /// The user asked to set the keys up.
    SetUp,
}

/// A key held while the last key of a [`Shortcut`] is pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Modifier {
    Ctrl,
    Shift,
    Alt,
    Logo,
}

/// A key chord such as `ctrl+k`, pressed after an app is focused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub modifiers: Vec<Modifier>,
    /// One key name made of ASCII letters, digits and `_`, such as `k` or `Return`.
    pub key: String,
}

/// The program a window belongs to, and its title as read once when the window was bound.
/// `Display` is the app name only: the title stays out of notices, history, metrics and recordings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowApp {
    app: String,
    title: String,
}

impl WindowApp {
    /// `app` is the Hyprland class or the Windows executable name.
    #[must_use]
    pub fn new(app: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            app: app.into(),
            title: title.into(),
        }
    }

    /// The app name a writing style matches.
    #[must_use]
    pub fn app(&self) -> &str {
        &self.app
    }

    /// The window title a writing style may require.
    #[must_use]
    pub fn title(&self) -> &str {
        &self.title
    }
}

impl fmt::Display for WindowApp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.app)
    }
}

/// Why a desktop cannot match a writing style to the focused app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppMatchLimit {
    /// Mutter tells no app which window is focused, so an app style has nothing to match.
    Gnome,
    /// No window was bound, so an app style has nothing to match.
    NoWindow,
}

impl AppMatchLimit {
    /// The sentence Settings shows on the App styles section.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::Gnome => "GNOME doesn't say which app you're in, so app styles don't apply here.",
            Self::NoWindow => "There is no window to match an app style to.",
        }
    }
}

/// A configured app and how each desktop recognises its windows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    /// Window classes on Linux desktops.
    pub classes: Vec<String>,
    /// Executable names on Windows, such as `T3 Code.exe`.
    pub executables: Vec<String>,
    /// Pressed once the app is focused.
    pub shortcut: Option<Shortcut>,
    /// What the app links when a reference is typed at the caret; `None` pastes references as text.
    pub references: Option<References>,
}

impl App {
    /// Whether `window` belongs to this app, by its Linux class or Windows executable, ignoring case.
    #[must_use]
    pub fn owns(&self, window: &WindowApp) -> bool {
        self.classes
            .iter()
            .chain(&self.executables)
            .any(|name| name.eq_ignore_ascii_case(window.app()))
    }
}

/// The references an app turns into links when one is picked from its menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum References {
    /// T3 Code: `#<n>` at the caret opens its pull request menu, and picking an entry attaches
    /// that pull request to the draft.
    T3PullRequest,
}

impl References {
    /// The accessible name of the menu the app lists these references in; in another language
    /// nothing matches.
    #[must_use]
    pub fn menu(self) -> &'static str {
        match self {
            Self::T3PullRequest => "Pull requests",
        }
    }

    /// Whether menu entry `entry` is reference `number`; T3 Code names one `<state> #<n> <title>`.
    #[must_use]
    pub fn names(self, entry: &str, number: u32) -> bool {
        match self {
            Self::T3PullRequest => {
                entry.split_whitespace().nth(1) == Some(format!("#{number}").as_str())
            }
        }
    }
}

/// A reference dictated into an app that links it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reference {
    /// What the app links it as.
    pub kind: References,
    /// Its number, above zero.
    pub number: u32,
}

/// What came of asking the bound window to link a pull request reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Linking {
    /// The app highlighted that pull request and Tab picked it.
    Linked,
    /// The app highlighted no entry for that pull request in time, so no key was pressed.
    NotOffered,
}

/// Why GNOME can't link references.
pub(crate) const NO_APP_KNOWN: &str =
    "GNOME doesn't say which app you're in, so Thalvi can't link pull requests here.";
/// T3 Code waits 180 ms before it looks a pull request up, and Chromium shares its page only a
/// moment after the first read.
const LINK_WAIT: Duration = Duration::from_secs(3);
const LINK_POLL: Duration = Duration::from_millis(50);
/// The least time left of `LINK_WAIT` that starts a read; one started with less can time out on a
/// healthy app and be mistaken for an unreadable menu.
const LINK_READ: Duration = Duration::from_millis(500);
/// Caps the reads when they return at once, as test fakes' do.
const LINK_POLLS: u32 = 60;

/// Reads the menu `reference` is listed in with `selected` until its selected entry is that
/// reference, pausing with `pause` between reads; whether it was before the wait ran out or the
/// screen was `locked`.
/// Each `selected` call gets the time left of `LINK_WAIT`, so a frozen app cannot block past it.
fn offered<E>(
    reference: Reference,
    locked: &dyn Fn() -> bool,
    mut selected: impl FnMut(&str, Duration) -> Result<Option<String>, E>,
    mut pause: impl FnMut(Duration),
) -> Result<bool, E> {
    let started = Instant::now();
    for _ in 0..LINK_POLLS {
        let remaining = LINK_WAIT.saturating_sub(started.elapsed());
        if remaining < LINK_READ {
            break;
        }
        let found = selected(reference.kind.menu(), remaining)?
            .is_some_and(|entry| reference.kind.names(&entry, reference.number));
        if locked() {
            break;
        }
        if found {
            return Ok(true);
        }
        pause(LINK_POLL);
    }
    Ok(false)
}

/// The outcome after publishing the WAV. A paste shortcut has no receipt from the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioDelivery {
    Copied,
    PasteRequested,
    CheckDraft,
}

impl AudioDelivery {
    fn after_paste(result: &Result<(), HostError>) -> Self {
        match result {
            Ok(()) => Self::PasteRequested,
            Err(HostError::MaybePartial(_)) => Self::CheckDraft,
            Err(_) => Self::Copied,
        }
    }
}

/// Why [`Host::copy`] puts text on the clipboard, which decides whether clipboard history
/// managers are asked to skip it. Windows marks every write and GNOME cannot mark one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyKind {
    /// A dictation or writing result.
    Dictation,
    /// A copy the user asked for.
    Requested,
}

/// What a desktop can do for Thalvi. Calls block; run them off the capture loop.
///
/// Every method returns a typed reason when this desktop cannot do it, never a silent no-op.
pub trait Host: Send + Sync {
    /// A window as bound at wake. Equal targets are the same live window, never a reused handle;
    /// `Display` names it in notices, without its title.
    type Target: Clone + PartialEq + fmt::Debug + fmt::Display + Send + 'static;

    /// The app and title of a bound window.
    ///
    /// # Errors
    /// Why this desktop cannot name the focused app.
    fn writing_target(&self, target: &Self::Target) -> Result<WindowApp, AppMatchLimit>;

    /// The most recently focused window outside this process; `None` when none can be read.
    ///
    /// # Errors
    /// Why this desktop cannot name an app.
    fn recent_app(&self) -> Result<Option<WindowApp>, AppMatchLimit>;

    /// Whether a click on the overlay reaches it; where it does not, the overlay shows no buttons.
    fn overlay_takes_clicks(&self) -> bool;

    /// Whether this desktop can only put dictation on the clipboard, never paste it, so the
    /// target names no window and the user pastes it themselves.
    fn copies_only(&self) -> bool;

    /// Whether `target` is a terminal that the paste shortcut pastes into, where a pasted line
    /// break can run a command.
    fn is_terminal(&self, target: &Self::Target) -> bool;

    /// Arms a watch for the field the next paste will reach. Call just before `deliver`; return
    /// at once and do no I/O here, so the paste never waits for a field.
    ///
    /// # Errors
    /// Why this desktop cannot read that app's field.
    fn watch_field(&self, target: &Self::Target) -> Result<Box<dyn FieldProbe>, FieldLimit>;

    /// Starts the field listener when learning turns on, and stops it when learning turns off.
    /// Call whenever the switch changes and once at start with its current value. Do no I/O on
    /// the caller: a listener that cannot connect reports [`FieldLimit::NoAccessibility`] at the
    /// next probe, which shows it on the switch.
    ///
    /// # Errors
    /// Why this desktop cannot watch fields at all.
    fn learn_fields(&self, on: bool) -> Result<(), FieldLimit>;

    /// Binds the focused window.
    ///
    /// # Errors
    /// Why no window could be bound.
    fn capture_target(&self) -> Result<Self::Target, HostError>;

    /// Puts `text` on the clipboard and pastes it into `target`, then presses Enter when `enter`,
    /// only if `target` is still the window that will receive the input; a desktop that cannot
    /// paste leaves `text` on the clipboard and presses nothing. A paste that reached the window
    /// is undone on the clipboard by [`Host::restore_clipboard`].
    ///
    /// # Errors
    /// [`HostError::NothingTyped`] when the target closed, lost focus or refuses input;
    /// [`HostError::MaybePartial`] when it is not known whether the paste or Enter reached the window.
    fn deliver(
        &self,
        target: &Self::Target,
        text: &PasteText,
        enter: bool,
    ) -> Result<Delivered, HostError>;

    /// Waits a bounded time for `target`'s open menu to highlight `reference`, which a paste
    /// ending in it opens, then presses Tab to pick it. Never presses Enter, and
    /// presses nothing unless that entry is highlighted and the screen is not `locked`.
    ///
    /// # Errors
    /// [`HostError::Unsupported`] when this desktop cannot read the menu;
    /// [`HostError::NothingTyped`] when the target closed or lost focus;
    /// [`HostError::MaybePartial`] when it is not known whether Tab reached the window.
    fn link_reference(
        &self,
        target: &Self::Target,
        reference: Reference,
        locked: &dyn Fn() -> bool,
    ) -> Result<Linking, HostError>;

    /// Puts `text` on the clipboard, offered as `kind` says.
    ///
    /// # Errors
    /// Why the clipboard could not be set.
    fn copy(&self, text: &str, kind: CopyKind) -> Result<(), HostError>;

    /// The focused window a recording may be pasted into, without the shell fallback used for
    /// dictation.
    ///
    /// # Errors
    /// Why the desktop could not identify the foreground window.
    fn audio_target(&self) -> Result<Option<Self::Target>, HostError>;

    /// Copies the WAV. Only a still-focused `into` window receives the paste keys. Never focus or submit.
    ///
    /// # Errors
    /// Why the desktop could not copy the file.
    fn copy_audio(
        &self,
        path: &Path,
        into: Option<&Self::Target>,
    ) -> Result<AudioDelivery, HostError>;

    /// Turns the opt-in switch that makes Thalvi press the paste keys itself on or off. Call at
    /// start with the config value and whenever the setting changes. Turning it on clears a
    /// sticky refusal, so off→on asks the desktop again. Desktops that always paste themselves
    /// return [`HostError::Unsupported`], which the app ignores here.
    ///
    /// # Errors
    /// Why the switch could not be set.
    fn paste_keys(&self, on: bool) -> Result<(), HostError>;

    /// Whether this desktop offers the paste-keys switch, with the last problem in plain words.
    fn paste_keys_switch(&self) -> PasteKeys;

    /// Gives Up, Down, Enter and Escape to the open list of recent dictations, or back to the
    /// focused app. The presses arrive where the hold keys' do.
    ///
    /// # Errors
    /// Why the desktop could not switch the keys.
    fn list_keys(&self, on: bool) -> Result<(), HostError>;

    /// Closes the open input session, so the desktop's remote-control indicator goes off.
    ///
    /// # Errors
    /// [`HostError::Unsupported`] on a desktop with no input session to close.
    fn release_keys(&self) -> Result<(), HostError>;

    /// The input-session calls made since the last drain, each with its outcome and latency;
    /// drained after each `deliver` and `release_keys`.
    fn take_input_calls(&self) -> Vec<InputCall>;

    /// Puts back what the clipboard held before the last paste that reached a window, every format
    /// that could be read, unless a newer copy is seen first; a copy made between that check and
    /// the restore is lost. Call once the window has taken the paste.
    ///
    /// # Errors
    /// [`HostError::Unsupported`] when this desktop keeps the dictation on the clipboard;
    /// [`HostError::NothingTyped`] when the clipboard could not be written.
    fn restore_clipboard(&self) -> Result<Restored, HostError>;

    /// Bring the requested service forward, checking the original permit at each effect.
    fn focus_service(
        &self,
        service: crate::control::Service,
        permit: &crate::control::Permit,
    ) -> crate::control::Focus;

    /// Focuses the most recently used window of `app`, then presses its shortcut.
    ///
    /// # Errors
    /// Why no window of `app` could be focused.
    fn focus_app(&self, app: &App) -> Result<Self::Target, HostError>;

    /// Opens `url` in the default browser.
    ///
    /// # Errors
    /// Why the browser could not be asked.
    fn open_url(&self, url: &WebUrl) -> Result<(), HostError>;

    /// Opens the folder `path` in the file manager.
    ///
    /// # Errors
    /// Why the file manager could not be asked.
    fn open_folder(&self, path: &Path) -> Result<(), HostError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn a_reference_is_offered_once_its_menu_selects_exactly_that_entry() {
        let bench = "Merged #1114 test(desktop): a bench";
        for (shown, locked_at, offered_now, reads) in [
            (Some((3, "Pull requests", bench)), None, true, 3),
            // The screen is locked during the read that finds it, or before.
            (Some((3, "Pull requests", bench)), Some(3), false, 3),
            (Some((3, "Pull requests", bench)), Some(2), false, 2),
            (
                Some((1, "Pull requests", "Open #11140 other")),
                None,
                false,
                60,
            ),
            (
                Some((1, "Pull requests", "Open #42 reverts #1114")),
                None,
                false,
                60,
            ),
            (Some((1, "Pull requests", "#1114")), None, false, 60),
            (Some((1, "Issues", "Open #1114 title")), None, false, 60),
            (None, None, false, 60),
        ] {
            let count = Cell::new(0);
            let found = offered(
                Reference {
                    kind: References::T3PullRequest,
                    number: 1114,
                },
                &|| locked_at.is_some_and(|read| count.get() >= read),
                |menu, _remaining| {
                    count.set(count.get() + 1);
                    Ok::<_, ()>(shown.and_then(|(after, list, entry)| {
                        (count.get() >= after && list == menu).then(|| entry.to_owned())
                    }))
                },
                |_| {},
            );
            assert_eq!(
                (found, count.get()),
                (Ok(offered_now), reads),
                "{shown:?}, locked at {locked_at:?}"
            );
        }
    }

    #[test]
    fn a_window_app_displays_only_the_app_name() {
        let window = WindowApp::new("firefox", "Private window title");
        assert_eq!(window.app(), "firefox");
        assert_eq!(window.title(), "Private window title");
        assert_eq!(window.to_string(), "firefox");
    }

    #[test]
    fn paste_text_keeps_line_breaks_and_tabs_and_refuses_other_control_characters() {
        for (text, pasted) in [
            ("äöüß é 👋 plain words", Some("äöüß é 👋 plain words")),
            ("", Some("")),
            ("line\nbreak\ttab", Some("line\nbreak\ttab")),
            ("dos\r\nold mac\rlone\n", Some("dos\nold mac\nlone\n")),
            ("escape\u{1b}[A", None),
            ("bell\u{7}", None),
            ("delete\u{7f}", None),
            ("next line\u{85}", None),
        ] {
            assert_eq!(
                PasteText::new(text).ok().as_ref().map(PasteText::as_str),
                pasted,
                "{text:?}"
            );
        }
    }

    #[test]
    fn web_urls_must_be_http_or_https_with_a_host() {
        for (url, valid) in [
            ("https://github.com/NotPellew/Thalvi", true),
            ("http://127.0.0.1:8080/", true),
            ("file:///etc/passwd", false),
            ("javascript:alert(1)", false),
            ("github.com", false),
        ] {
            assert_eq!(WebUrl::parse(url).is_ok(), valid, "{url}");
        }
    }
}
