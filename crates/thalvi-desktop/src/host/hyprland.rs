//! Hyprland host: hyprctl, wtype and the clipboard.

mod clipboard;
mod field;
mod hold_binds;
mod menu;

use std::fmt;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::Deserialize;
use xkbcommon::xkb::{self, Keycode, Keysym};

use self::clipboard::{Selection, Snapshot};
use super::command::{CommandError, CommandRunner, SystemRunner, tool, wl_copy};
use super::{
    App, AppMatchLimit, AudioDelivery, Delivered, HoldReport, HoldSource, Host, HostError,
    InputCall, Linking, MAYBE_PASTED, Modifier, PasteText, Reference, Restored, Shortcut, WebUrl,
    WindowApp,
};

use crate::hold::{HoldChange, KeyBind, KeyName, ListKey};
use crate::learn::{FieldLimit, FieldProbe};
use hold_binds::{Events, Installed};

/// The window as Hyprland identifies it; the pid tells a reused address from the original window.
#[derive(Clone, Debug, Eq)]
pub struct Window {
    address: String,
    pid: u32,
    class: String,
    /// Read once, when the window was bound. Never part of [`Display`].
    title: String,
}

impl PartialEq for Window {
    fn eq(&self, other: &Self) -> bool {
        self.address == other.address && self.pid == other.pid && self.class == other.class
    }
}

impl fmt::Display for Window {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.class)
    }
}

/// The Hyprland desktop.
pub struct Hyprland<R = SystemRunner> {
    run: R,
    /// The clipboard Thalvi reads before a paste and offers its dictation on.
    selection: Arc<Selection>,
    /// The clipboard restore waiting on the last paste that reached a window.
    pending: Mutex<Option<Pending>>,
    /// Reads apps' menus, to link a pull request only once its entry is selected.
    menus: Arc<dyn menu::Menus>,
}

/// What a paste replaced on the clipboard, waiting to be put back.
struct Pending {
    /// What the selection held before the paste, or why it cannot be put back.
    before: Result<Snapshot, clipboard::Why>,
    /// How long reading it took.
    snapshot: Duration,
    /// Thalvi's offer of the dictation; it is put back only while this is still the selection.
    offer: clipboard::Offer,
}

#[derive(Clone, Copy)]
enum FocusWarp {
    Allow,
    Prevent,
}

impl Hyprland {
    pub(super) fn system() -> Self {
        Self {
            run: SystemRunner,
            selection: Arc::new(Selection::wayland()),
            pending: Mutex::new(None),
            menus: Arc::new(menu::AtSpi::new()),
        }
    }

    /// The keys a config without hold keys gets: the dictate key, then the audio key. Hyprland takes
    /// no modifier on them.
    #[must_use]
    pub fn default_hold_keys() -> (KeyName, KeyName) {
        (KeyName::f9(), KeyName::f10())
    }

    /// Refuses the keys Hyprland cannot bind without binding anything.
    ///
    /// # Errors
    /// [`HostError::Unsupported`] when a key has a modifier.
    pub fn check_hold_keys(keys: &[KeyBind]) -> Result<(), HostError> {
        hold_binds::check(keys)
    }

    /// Uses the running program's `key` command outside the picker and ordered events inside it.
    /// `on_enter` hears each press of Enter, which the focused app gets too.
    /// The binds go when the watch is dropped and come back after a reload.
    ///
    /// [`HoldSource::Refused`] when another bind holds a key or Hyprland refuses the binds; its
    /// watch binds them at the next config reload that allows it.
    ///
    /// # Errors
    /// [`HostError::Unsupported`] when a key is not F1 to F12 alone or the program path cannot be bound.
    pub fn watch_hold_keys(
        keys: &[KeyBind],
        on_change: impl Fn(usize, HoldChange) + Send + 'static,
        on_list_key: impl Fn(ListKey) + Send + 'static,
        on_enter: impl Fn() + Send + 'static,
        on_problem: impl Fn(HoldReport) + Send + Sync + 'static,
    ) -> Result<HoldSource, HostError> {
        /// Shared by every watch, since a key change has two at once.
        static INSTALLED: LazyLock<Installed> = LazyLock::new(Installed::default);
        // The mounted binary, not `$APPIMAGE`: the AppImage's `AppRun` waits up to 1 s on the desktop portal per press.
        let exe = std::env::current_exe().map_err(|_| {
            HostError::Unsupported(
                "Thalvi could not find its own program file, so the hold keys cannot be bound."
                    .to_owned(),
            )
        })?;
        hold_binds::bind(
            Arc::new(SystemRunner),
            INSTALLED.clone(),
            &exe,
            keys,
            Events::system().map(|events| events.with_picker(on_change, on_list_key, on_enter)),
            on_problem,
        )
    }

    /// Binds the Control key in Hyprland to the running program's `control-toggle` command, which
    /// reports the press to the running app, so `_on_press` is not called. The bind goes when the
    /// watch is dropped, and comes back after a config reload. Later refusals go to `on_problem`.
    ///
    /// [`HoldSource::Refused`] when another bind holds the key or Hyprland refuses the bind; its
    /// watch binds it at the next config reload that allows it.
    ///
    /// # Errors
    /// [`HostError::Unsupported`] when the key is not F1 to F12 alone or the program path cannot be bound.
    pub fn watch_control_key(
        key: &KeyName,
        _on_press: impl Fn() + Send + Sync + 'static,
        on_problem: impl Fn(HoldReport) + Send + Sync + 'static,
    ) -> Result<HoldSource, HostError> {
        /// Shared by every Control key watch, since a key change has two at once.
        static INSTALLED: LazyLock<Installed> = LazyLock::new(Installed::default);
        let exe = std::env::current_exe().map_err(|_| {
            HostError::Unsupported(
                "Thalvi could not find its own program file, so the Control key cannot be bound."
                    .to_owned(),
            )
        })?;
        hold_binds::bind_control(
            Arc::new(SystemRunner),
            INSTALLED.clone(),
            &exe,
            key,
            Events::system(),
            on_problem,
        )
    }
}

/// The default browsers Thalvi can ask for a new tab, by `.desktop` file, and their commands.
const BROWSERS: [(&str, &str); 6] = [
    ("firefox_firefox.desktop", "/snap/bin/firefox"),
    ("firefox.desktop", "firefox"),
    ("chromium_chromium.desktop", "/snap/bin/chromium"),
    ("chromium.desktop", "chromium"),
    ("google-chrome.desktop", "google-chrome"),
    ("google-chrome-stable.desktop", "google-chrome-stable"),
];

const NO_FOCUSED_WINDOW: &str = "The desktop did not identify the focused window.";
const FOCUS_FAILED: &str = "The target could not be focused.";
const INVALID_WINDOW_LIST: &str = "The desktop returned an invalid window list.";
const NOTHING_TYPED: &str = " Nothing was pasted.";
const ENTER_FAILED: &str = "The text was pasted, but Thalvi may not have pressed Enter. Check the window before trying again.";

/// One window as `hyprctl -j` prints it; any field may be absent, as for no focused window.
#[derive(Deserialize)]
struct Row {
    address: Option<String>,
    pid: Option<i64>,
    class: Option<String>,
    title: Option<String>,
    #[serde(rename = "focusHistoryID")]
    focus_history: Option<i64>,
}

impl Row {
    fn window(self) -> Option<(i64, Window)> {
        let address = self.address.filter(|address| {
            address
                .strip_prefix("0x")
                .is_some_and(|hex| !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        })?;
        let pid = u32::try_from(self.pid?).ok().filter(|pid| *pid > 0)?;
        let class = self.class.filter(|class| !class.is_empty())?;
        let title = self.title.unwrap_or_default();
        // Windows that were never focused have no history; they rank last.
        let history = self.focus_history.filter(|id| *id >= 0).unwrap_or(i64::MAX);
        Some((
            history,
            Window {
                address,
                pid,
                class,
                title,
            },
        ))
    }
}

/// The keyboard as `hyprctl -j devices` prints it: the names its keymap is compiled from.
#[derive(Deserialize)]
struct Keyboard {
    rules: String,
    model: String,
    layout: String,
    variant: String,
    options: String,
    #[serde(default)]
    main: bool,
}

#[derive(Deserialize)]
struct Devices {
    keyboards: Vec<Keyboard>,
}

/// An option as `hyprctl -j getoption` prints it.
#[derive(Deserialize)]
struct StringOption {
    #[serde(default)]
    str: String,
    set: bool,
}

#[derive(Deserialize)]
struct IntOption {
    int: i64,
}

impl StringOption {
    /// The text the user gave, if any; Hyprland prints `[[EMPTY]]` for an option nobody set.
    fn value(self) -> Option<String> {
        Some(self.str).filter(|value| self.set && !value.is_empty() && value != "[[EMPTY]]")
    }
}

impl Keyboard {
    fn keymap(&self, context: &xkb::Context) -> Option<xkb::Keymap> {
        xkb::Keymap::new_from_names(
            context,
            &self.rules,
            &self.model,
            &self.layout,
            &self.variant,
            Some(self.options.clone()),
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
    }
}

/// The keymap in a `kb_file`, which the layout names do not describe; `None` when the file is
/// not an absolute or home path, cannot be read, or is not a keymap.
fn keymap_file(context: &xkb::Context, path: &str) -> Option<xkb::Keymap> {
    let path = match path.strip_prefix("~/") {
        Some(rest) => dirs::home_dir()?.join(rest),
        None => Path::new(path).to_path_buf(),
    };
    if !path.is_absolute() {
        return None;
    }
    xkb::Keymap::new_from_string(
        context,
        std::fs::read_to_string(path).ok()?,
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
}

/// The keycode that types `v` in `keymap`: in its first layout, since `sendshortcut` sends the
/// key with that layout's group whichever one is active, else in the first other layout that has
/// one, since a program matches Ctrl shortcuts against a Latin layout.
fn keycode(keymap: &xkb::Keymap, key: Keysym) -> Option<u32> {
    (0..keymap.num_layouts()).find_map(|layout| {
        (keymap.min_keycode().raw()..=keymap.max_keycode().raw()).find(|code| {
            keymap
                .key_get_syms_by_level(Keycode::new(*code), layout, 0)
                .contains(&key)
        })
    })
}

/// States on a failure that nothing reached a window.
fn nothing_typed(error: HostError) -> HostError {
    match error {
        HostError::Unsupported(message) => HostError::Unsupported(message + NOTHING_TYPED),
        HostError::NothingTyped(message) => HostError::NothingTyped(message + NOTHING_TYPED),
        partial @ HostError::MaybePartial(_) => partial,
    }
}

fn clipboard_write_failed(why: clipboard::Why) -> HostError {
    HostError::NothingTyped(format!(
        "Hyprland would not let Thalvi use the clipboard: {why}."
    ))
}

/// Window classes of terminals, compared ignoring case; Ctrl+V sends these a raw `^V`, so they
/// paste with Ctrl+Shift+V.
const TERMINAL_CLASSES: [&str; 14] = [
    "kitty",
    "foot",
    "footclient",
    "alacritty",
    "org.wezfurlong.wezterm",
    "com.mitchellh.ghostty",
    "org.gnome.console",
    "org.gnome.terminal",
    "gnome-terminal-server",
    "org.kde.konsole",
    "konsole",
    "xterm",
    "org.gnome.ptyxis",
    "ptyxis",
];

fn is_terminal(window: &Window) -> bool {
    TERMINAL_CLASSES.contains(&window.class.to_lowercase().as_str())
}

/// The modifiers of the paste shortcut for `target`.
fn paste_modifiers(target: &Window) -> &'static str {
    if is_terminal(target) {
        "CTRL SHIFT"
    } else {
        "CTRL"
    }
}

/// A failure of a key tool after the window was focused: some keys may have been pressed.
fn key_failure(error: &CommandError) -> HostError {
    match error {
        CommandError::NotInstalled(_) => nothing_typed(tool(error)),
        CommandError::TimedOut(_) | CommandError::Failed { .. } => {
            HostError::MaybePartial(MAYBE_PASTED.to_owned())
        }
    }
}

fn key_arguments(shortcut: &Shortcut) -> Vec<&str> {
    let mut args = Vec::new();
    for modifier in &shortcut.modifiers {
        args.extend([
            "-M",
            match modifier {
                Modifier::Ctrl => "ctrl",
                Modifier::Shift => "shift",
                Modifier::Alt => "alt",
                Modifier::Logo => "logo",
            },
        ]);
    }
    args.extend(["-k", &shortcut.key]);
    args
}

impl<R: CommandRunner> Hyprland<R> {
    fn paste_shortcut(&self, target: &Window, key: &str) -> Result<(), HostError> {
        // The compositor sends the keys with its own keymap; GTK 3 ignores a Ctrl shortcut
        // that wtype sends with its own.
        let shortcut = format!(
            "{},{},address:{}",
            paste_modifiers(target),
            key,
            target.address
        );
        let reply = self
            .run
            .run("hyprctl", &["dispatch", "sendshortcut", &shortcut], None)
            .map_err(|error| key_failure(&error))?;
        if reply.trim() != "ok" {
            return Err(HostError::NothingTyped(format!(
                "The desktop would not press the paste keys: {}. Nothing was pasted.",
                reply.trim().trim_end_matches('.')
            )));
        }
        Ok(())
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, Option<Pending>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn json(&self, query: &str) -> Result<String, HostError> {
        self.run
            .run("hyprctl", &["-j", query], None)
            .map_err(|error| tool(&error))
    }

    fn active(&self) -> Result<Window, HostError> {
        serde_json::from_str::<Row>(&self.json("activewindow")?)
            .ok()
            .and_then(Row::window)
            .map(|(_, window)| window)
            .ok_or_else(|| HostError::NothingTyped(NO_FOCUSED_WINDOW.to_owned()))
    }

    /// The keymap the main keyboard types with: the `kb_file` when one is set, else its layout
    /// names; `None` when Hyprland does not say or the keymap cannot be rebuilt, so a wrong key is
    /// never guessed from names that do not describe it.
    fn keymap(&self) -> Option<xkb::Keymap> {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let option = self
            .run
            .run("hyprctl", &["-j", "getoption", "input:kb_file"], None)
            .ok()?;
        if let Some(path) = serde_json::from_str::<StringOption>(&option).ok()?.value() {
            return keymap_file(&context, &path);
        }
        let mut keyboards = serde_json::from_str::<Devices>(&self.json("devices").ok()?)
            .ok()?
            .keyboards;
        keyboards.sort_by_key(|keyboard| !keyboard.main);
        keyboards.first()?.keymap(&context)
    }

    /// How `sendshortcut` names the V key. Hyprland resolves a key name once per name, against the
    /// keyboard that last sent a key, so a layout change leaves the old key and a virtual keyboard
    /// such as wtype's fails it with "key not found"; a keycode from the keymap now in use does not.
    /// With no keymap to read, the name is left to Hyprland: the worst it does is refuse the key.
    fn v_key(&self) -> String {
        self.key_named(Keysym::v, "v")
    }

    /// How `sendshortcut` names `key`, as [`Self::v_key`] does for V; `name` when the keymap is unknown.
    fn key_named(&self, key: Keysym, name: &str) -> String {
        self.keymap()
            .as_ref()
            .and_then(|keymap| keycode(keymap, key))
            .map_or_else(|| name.to_owned(), |code| format!("code:{code}"))
    }

    /// Every identifiable window, most recently focused first.
    fn windows(&self) -> Result<Vec<Window>, HostError> {
        let rows: Vec<Row> = serde_json::from_str(&self.json("clients")?)
            .map_err(|_| HostError::NothingTyped(INVALID_WINDOW_LIST.to_owned()))?;
        let mut windows = rows.into_iter().filter_map(Row::window).collect::<Vec<_>>();
        windows.sort_by_key(|(history, _)| *history);
        Ok(windows.into_iter().map(|(_, window)| window).collect())
    }

    fn cursor_warps_disabled(&self) -> Result<bool, HostError> {
        let value = self
            .run
            .run("hyprctl", &["-j", "getoption", "cursor:no_warps"], None)
            .map_err(|error| tool(&error))?;
        serde_json::from_str::<IntOption>(&value)
            .map(|option| option.int != 0)
            .map_err(|_| HostError::NothingTyped(FOCUS_FAILED.to_owned()))
    }

    /// Verifies that `target` has focus, refocusing by address when needed for delivery.
    fn focus(&self, target: &Window, warp: FocusWarp) -> Result<(), HostError> {
        let prevent_warp = matches!(warp, FocusWarp::Prevent);
        if prevent_warp && self.active().is_ok_and(|active| active == *target) {
            return Ok(());
        }
        if !self.windows()?.contains(target) {
            return Err(HostError::NothingTyped(
                "The original window closed.".to_owned(),
            ));
        }
        let address = format!("address:{}", target.address);
        let accepted = if prevent_warp && !self.cursor_warps_disabled()? {
            // Hyprland runs the restore even when the focus dispatch is refused.
            let batch = format!(
                "keyword cursor:no_warps 1; dispatch focuswindow {address}; keyword cursor:no_warps 0"
            );
            self.run
                .run("hyprctl", &["--batch", &batch], None)
                .map(|reply| reply.split_whitespace().eq(["ok"; 3]))
        } else {
            self.run
                .run("hyprctl", &["dispatch", "focuswindow", &address], None)
                .map(|reply| !prevent_warp || reply.trim() == "ok")
        }
        .map_err(|error| tool(&error))?;
        if self.active()? != *target || !accepted {
            return Err(HostError::NothingTyped(FOCUS_FAILED.to_owned()));
        }
        Ok(())
    }
}

impl<R: CommandRunner> Host for Hyprland<R> {
    type Target = Window;

    // Hyprland routes no pointer input to a `no_focus` window, and the overlay must stay one.
    fn overlay_takes_clicks(&self) -> bool {
        false
    }

    fn copies_only(&self) -> bool {
        false
    }

    fn is_terminal(&self, target: &Window) -> bool {
        is_terminal(target)
    }

    fn watch_field(&self, target: &Window) -> Result<Box<dyn FieldProbe>, FieldLimit> {
        Ok(field::probe(target, |window| {
            Hyprland::system()
                .active()
                .is_ok_and(|active| active == *window)
        }))
    }

    fn learn_fields(&self, on: bool) -> Result<(), FieldLimit> {
        field::listen(on);
        Ok(())
    }

    fn writing_target(&self, target: &Window) -> Result<WindowApp, AppMatchLimit> {
        Ok(WindowApp::new(target.class.clone(), target.title.clone()))
    }

    fn recent_app(&self) -> Result<Option<WindowApp>, AppMatchLimit> {
        Ok(self.windows().ok().and_then(|windows| {
            windows
                .into_iter()
                .find(|window| window.pid != std::process::id())
                .map(|window| WindowApp::new(window.class, window.title))
        }))
    }

    fn capture_target(&self) -> Result<Window, HostError> {
        self.active()
    }

    fn deliver(
        &self,
        target: &Window,
        text: &PasteText,
        enter: bool,
    ) -> Result<Delivered, HostError> {
        let paste = !text.as_str().is_empty();
        // Held until the paste is done, so a restore due now cannot interleave with it.
        let mut pending = self.pending();
        let mut replaced = None;
        if paste {
            let earlier = pending.take();
            // Read before the dictation replaces it; an earlier paste's snapshot carries over
            // while Thalvi still holds the selection, so two dictations put the user's back once.
            let (before, snapshot) = match earlier {
                Some(earlier) if self.selection.current(&earlier.offer) => {
                    (earlier.before, earlier.snapshot)
                }
                _ => {
                    let started = Instant::now();
                    let before = self.selection.snapshot();
                    (before, started.elapsed())
                }
            };
            match self.selection.take(text.as_str()) {
                Ok(offer) => replaced = Some((before, snapshot, offer)),
                Err(clipboard::Why::NoProtocol) => {
                    wl_copy(&self.run, text.as_str()).map_err(nothing_typed)?;
                }
                Err(why) => return Err(nothing_typed(clipboard_write_failed(why))),
            }
        }
        self.focus(target, FocusWarp::Prevent)
            .map_err(nothing_typed)?;
        if paste {
            self.paste_shortcut(target, &self.v_key())?;
        }
        if enter {
            // Terminal agents read an Enter that arrives right after a paste as a new line.
            let pause: &[&str] = if paste { &["-s", "250"] } else { &[] };
            let keys: Vec<&str> = pause.iter().copied().chain(["-k", "Return"]).collect();
            self.run.run("wtype", &keys, None).map_err(|error| {
                if paste {
                    // The paste went through, so the text is in the window even if Enter is not.
                    HostError::MaybePartial(ENTER_FAILED.to_owned())
                } else {
                    key_failure(&error)
                }
            })?;
        }
        if let Some((before, snapshot, offer)) = replaced {
            *pending = Some(Pending {
                before,
                snapshot,
                offer,
            });
        }
        Ok(Delivered::InWindow)
    }

    fn audio_target(&self) -> Result<Option<Window>, HostError> {
        self.active().map(Some)
    }

    fn copy_audio(&self, path: &Path, into: Option<&Window>) -> Result<AudioDelivery, HostError> {
        let url = reqwest::Url::from_file_path(path).map_err(|()| {
            HostError::NothingTyped("The recording needs an absolute file path.".to_owned())
        })?;
        let file = clipboard::Format::new("text/uri-list", format!("{url}\r\n").into_bytes());
        let offer = self
            .selection
            .take_format(file)
            .map_err(clipboard_write_failed)?;
        let Some(target) = into else {
            return Ok(AudioDelivery::Copied);
        };
        let key = self.v_key();
        let focused = self.audio_target().ok().flatten();
        if !self.selection.current(&offer) {
            return Err(HostError::NothingTyped(
                "The clipboard changed. Record again.".to_owned(),
            ));
        }
        if focused.as_ref() != Some(target) {
            return Ok(AudioDelivery::Copied);
        }
        Ok(AudioDelivery::after_paste(
            &self.paste_shortcut(target, &key),
        ))
    }

    fn link_reference(
        &self,
        target: &Window,
        reference: Reference,
        locked: &dyn Fn() -> bool,
    ) -> Result<Linking, HostError> {
        self.pick_reference(target, reference, locked)
    }

    fn copy(&self, text: &str) -> Result<(), HostError> {
        if text.is_empty() {
            return Ok(());
        }
        // Thalvi's own offer replaces the pending one, so a restore due now sees it was replaced,
        // even when the bytes are the same.
        match self.selection.take(text) {
            Ok(_) => Ok(()),
            Err(clipboard::Why::NoProtocol) => wl_copy(&self.run, text),
            Err(why) => Err(clipboard_write_failed(why)),
        }
    }

    fn paste_keys(&self, _on: bool) -> Result<(), HostError> {
        Err(HostError::Unsupported(
            "Hyprland always presses the paste keys itself, so there is no switch to set."
                .to_owned(),
        ))
    }

    fn list_keys(&self, on: bool) -> Result<(), HostError> {
        let submap = if on { hold_binds::LIST } else { "reset" };
        let reply = self
            .run
            .run("hyprctl", &["dispatch", "submap", submap], None)
            .map_err(|error| tool(&error))?;
        match reply.trim() {
            "ok" => Ok(()),
            refusal => Err(HostError::NothingTyped(format!(
                "Hyprland would not switch the list keys: {refusal}"
            ))),
        }
    }

    fn paste_keys_switch(&self) -> super::PasteKeys {
        super::PasteKeys::NotOffered
    }

    fn release_keys(&self) -> Result<(), HostError> {
        Err(HostError::Unsupported(
            "Hyprland has no remote-control session to close.".to_owned(),
        ))
    }

    fn take_input_calls(&self) -> Vec<InputCall> {
        Vec::new()
    }

    fn restore_clipboard(&self) -> Result<Restored, HostError> {
        let Some(pending) = self.pending().take() else {
            return Ok(Restored::Nothing);
        };
        let snapshot = pending.snapshot;
        let before = match pending.before {
            Ok(before) => before,
            Err(why) => {
                return Ok(Restored::Kept {
                    why: why.tag(),
                    snapshot,
                });
            }
        };
        match self.selection.restore(&pending.offer, &before) {
            Ok(false) => Ok(Restored::Newer),
            Ok(true) => Ok(Restored::Back {
                formats: before.formats().len(),
                bytes: before.bytes(),
                skipped_formats: before.skipped(),
                snapshot,
            }),
            Err(why) => Err(HostError::NothingTyped(format!(
                "Thalvi could not put the clipboard back: {why}."
            ))),
        }
    }

    fn focus_service(
        &self,
        _service: crate::control::Service,
        _permit: &crate::control::Permit,
    ) -> crate::control::Focus {
        crate::control::Focus::Unsupported
    }

    fn focus_app(&self, app: &App) -> Result<Window, HostError> {
        let classes: Vec<String> = app
            .classes
            .iter()
            .map(|class| class.to_lowercase())
            .collect();
        let selected = self
            .windows()?
            .into_iter()
            .find(|window| classes.contains(&window.class.to_lowercase()))
            .ok_or_else(|| HostError::NothingTyped("No window of that app is open.".to_owned()))?;
        self.focus(&selected, FocusWarp::Allow)?;
        if let Some(shortcut) = &app.shortcut {
            self.run
                .run("wtype", &key_arguments(shortcut), None)
                .map_err(|error| match error {
                    CommandError::NotInstalled(_) => tool(&error),
                    CommandError::TimedOut(_) | CommandError::Failed { .. } => {
                        HostError::MaybePartial(
                            "The app's shortcut may have been pressed only partly. Check the app."
                                .to_owned(),
                        )
                    }
                })?;
        }
        Ok(selected)
    }

    fn open_url(&self, url: &WebUrl) -> Result<(), HostError> {
        let default = self
            .run
            .run("xdg-settings", &["get", "default-web-browser"], None)
            .map_err(|error| tool(&error))?;
        let (_, browser) = BROWSERS
            .iter()
            .find(|(desktop_file, _)| *desktop_file == default.trim())
            .ok_or_else(|| {
                HostError::Unsupported(
                    "The default browser does not support this new-tab action yet.".to_owned(),
                )
            })?;
        self.run
            .spawn_detached(browser, &["--new-tab", url.as_str()])
            .map_err(|error| tool(&error))
    }

    fn open_folder(&self, path: &Path) -> Result<(), HostError> {
        self.run
            .spawn_detached("xdg-open", &[&path.to_string_lossy()])
            .map_err(|error| tool(&error))
    }
}

#[cfg(test)]
mod tests {
    use crate::hold::{Action, KeyMode, KeyName};

    #[test]
    fn a_modifier_is_refused_before_anything_is_bound() {
        let key = |name: &str| {
            KeyBind::new(
                Action::Dictate,
                KeyMode::Hold,
                KeyName::parse(name).unwrap(),
            )
        };
        assert!(Hyprland::check_hold_keys(&[key("F9")]).is_ok());
        assert!(matches!(
            Hyprland::check_hold_keys(&[key("F9"), key("Alt+KeyZ")]),
            Err(HostError::Unsupported(reason)) if reason.contains("Alt+KeyZ")
        ));
    }

    #[test]
    fn the_shipped_binds_leave_the_hold_keys_to_thalvi() {
        let conf = include_str!("../../../../integrations/hyprland/hyprland-binds.conf");
        let hand_written: Vec<&str> = conf
            .lines()
            .filter(|line| {
                ["hold-start", "hold-end", "write-start", "write-end"]
                    .iter()
                    .any(|command| line.ends_with(command))
            })
            .collect();
        assert!(
            hand_written.is_empty(),
            "Thalvi would refuse these binds as its own: {hand_written:?}"
        );
        assert!(conf.contains("Thalvi binds its keys itself"));
    }

    use std::sync::Mutex;

    use super::super::command::fakes::FakeRunner;
    use super::clipboard::Format;
    use super::clipboard::fake::FakeClipboard;
    use super::*;

    fn host(
        reply: impl Fn(&[String], Option<&str>) -> Result<String, CommandError> + Send + Sync + 'static,
    ) -> Hyprland<FakeRunner> {
        on(FakeClipboard::absent(), reply)
    }

    /// A desktop over `clipboard`, answering its tools with `reply`.
    fn on(
        clipboard: FakeClipboard,
        reply: impl Fn(&[String], Option<&str>) -> Result<String, CommandError> + Send + Sync + 'static,
    ) -> Hyprland<FakeRunner> {
        Hyprland {
            run: FakeRunner::new(reply),
            selection: Arc::new(Selection::of(clipboard)),
            pending: Mutex::new(None),
            menus: Arc::new(menu::FakeMenu(Ok(None))),
        }
    }

    pub(super) fn commands(host: &Hyprland<FakeRunner>) -> Vec<String> {
        host.run.commands()
    }

    pub(super) fn row(address: &str, pid: i64, class: &str, history: i64) -> String {
        format!(
            r#"{{"address": "{address}", "mapped": true, "title": "TITLE", "pid": {pid},
                "class": "{class}", "focusHistoryID": {history}}}"#
        )
    }

    /// `hyprctl -j getoption input:kb_file` when nobody set it.
    const UNSET: &str = r#"{"option": "input:kb_file", "str": "[[EMPTY]]", "set": false }"#;
    const FOCUS_WITHOUT_WARP: &str = concat!(
        "hyprctl --batch keyword cursor:no_warps 1; ",
        "dispatch focuswindow address:0x2; keyword cursor:no_warps 0"
    );

    fn kb_file(path: &str) -> String {
        format!(r#"{{"option": "input:kb_file", "str": "{path}", "set": true }}"#)
    }

    /// A `kb_file` of the given layout, written where the host can read it; returns its path.
    fn keymap_file(name: &str, layout: &str, variant: &str) -> String {
        let keymap = xkb::Keymap::new_from_names(
            &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            "",
            "",
            layout,
            variant,
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .unwrap();
        let path =
            std::env::temp_dir().join(format!("thalvi-hyprland-{}-{name}.xkb", std::process::id()));
        std::fs::write(&path, keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)).unwrap();
        path.to_string_lossy().into_owned()
    }

    /// `hyprctl -j devices` for keyboards given as (layout, variant, active index, main).
    fn keyboards(keyboards: &[(&str, &str, u32, bool)]) -> String {
        let rows: Vec<String> = keyboards
            .iter()
            .map(|(layout, variant, index, main)| {
                format!(
                    r#"{{"rules": "", "model": "", "layout": "{layout}", "variant": "{variant}",
                        "options": "", "active_layout_index": {index}, "main": {main}}}"#
                )
            })
            .collect();
        format!(r#"{{"keyboards": [{}], "mice": []}}"#, rows.join(","))
    }

    pub(super) fn window(address: &str, pid: u32, class: &str) -> Window {
        Window {
            address: address.to_owned(),
            pid,
            class: class.to_owned(),
            title: "TITLE".to_owned(),
        }
    }

    /// A desktop with `windows` open, `active` focused, and focus following `focuswindow`.
    pub(super) fn desktop(
        windows: Vec<String>,
        active: &'static str,
        focus_lands_on: &'static str,
    ) -> Hyprland<FakeRunner> {
        desktop_typing(windows, active, focus_lands_on, false, Ok(String::new()))
    }

    /// A [`desktop`] whose `wtype` answers `typing`.
    fn desktop_typing(
        windows: Vec<String>,
        active: &'static str,
        focus_lands_on: &'static str,
        no_warps: bool,
        typing: Result<String, CommandError>,
    ) -> Hyprland<FakeRunner> {
        desktop_typing_on(
            FakeClipboard::absent(),
            windows,
            active,
            focus_lands_on,
            no_warps,
            typing,
        )
    }

    /// A [`desktop_typing`] whose clipboard is `clipboard`.
    fn desktop_typing_on(
        clipboard: FakeClipboard,
        windows: Vec<String>,
        active: &'static str,
        focus_lands_on: &'static str,
        no_warps: bool,
        typing: Result<String, CommandError>,
    ) -> Hyprland<FakeRunner> {
        let focused = Mutex::new(active.to_owned());
        on(clipboard, move |argv, _| {
            let args: Vec<&str> = argv.iter().map(String::as_str).collect();
            let focus = || {
                if focus_lands_on.is_empty() {
                    "No such window found"
                } else {
                    *focused.lock().unwrap() = focus_lands_on.to_owned();
                    "ok"
                }
            };
            match args[..] {
                ["hyprctl", "-j", "clients"] => Ok(format!("[{}]", windows.join(","))),
                ["hyprctl", "-j", "activewindow"] => {
                    let focused = focused.lock().unwrap();
                    Ok(windows
                        .iter()
                        .find(|window| window.contains(&format!("\"{}\"", *focused)))
                        .cloned()
                        .unwrap_or_else(|| "{}".to_owned()))
                }
                ["hyprctl", "dispatch", "focuswindow", _] => Ok(focus().to_owned()),
                ["hyprctl", "--batch", _] => Ok(format!("ok\n\n\n{}\n\n\nok", focus())),
                ["hyprctl", "-j", "getoption", "cursor:no_warps"] => Ok(format!(
                    r#"{{"option":"cursor:no_warps","int":{},"set":true}}"#,
                    u8::from(no_warps)
                )),
                ["hyprctl", "-j", "getoption", "input:kb_file"] => Ok(UNSET.to_owned()),
                ["hyprctl", "-j", "devices"] => Ok(keyboards(&[("us", "", 0, true)])),
                ["hyprctl", "dispatch", "sendshortcut", _] => Ok("ok\n".to_owned()),
                ["wtype", ..] => typing.clone(),
                _ => Ok(String::new()),
            }
        })
    }

    fn paste(text: &str) -> PasteText {
        PasteText::new(text).unwrap()
    }

    #[test]
    fn the_focused_window_is_bound_by_address_pid_and_class() {
        let host = desktop(vec![row("0x1f", 42, "kitty", 0)], "0x1f", "0x1f");
        let bound = host.capture_target().unwrap();
        assert_eq!(bound, window("0x1f", 42, "kitty"));
        assert_eq!(bound.to_string(), "kitty");
        assert_eq!(
            host.writing_target(&bound).unwrap(),
            WindowApp::new("kitty", "TITLE")
        );
        assert_eq!(commands(&host), ["hyprctl -j activewindow"]);
        let mut renamed = bound.clone();
        renamed.title = "another title".to_owned();
        assert_eq!(
            bound, renamed,
            "a new title does not replace the bound window"
        );
        assert_eq!(host.focus(&renamed, FocusWarp::Allow), Ok(()));
    }

    #[test]
    fn the_recent_app_skips_this_process_and_follows_focus_history() {
        let own = row("0x1", i64::from(std::process::id()), "thalvi", 0);
        for (windows, expected) in [
            (
                vec![
                    row("0x2", 2, "older", 5),
                    own.clone(),
                    row("0x3", 3, "kitty", 1),
                    row("0x4", 4, "", 0),
                ],
                Some(WindowApp::new("kitty", "TITLE")),
            ),
            (vec![own], None),
            (vec![], None),
        ] {
            let host = desktop(windows, "0x1", "0x1");
            assert_eq!(host.recent_app(), Ok(expected));
            assert_eq!(commands(&host), ["hyprctl -j clients"]);
        }
        let host = host(|_, _| Ok("unreadable".to_owned()));
        assert_eq!(host.recent_app(), Ok(None));
    }

    #[test]
    fn an_unidentifiable_focus_is_refused_in_plain_words() {
        for json in [
            "{}",
            r#"{"address": "main", "pid": 1, "class": "a"}"#,
            r#"{"address": "0x", "pid": 1, "class": "a"}"#,
            r#"{"address": "0x1", "pid": 0, "class": "a"}"#,
            r#"{"address": "0x1", "pid": -3, "class": "a"}"#,
            r#"{"address": "0x1", "pid": 1, "class": ""}"#,
            r#"{"address": "0x1", "pid": "1", "class": "a"}"#,
            "not json",
        ] {
            let host = host(move |_, _| Ok(json.to_owned()));
            assert_eq!(
                host.capture_target(),
                Err(HostError::NothingTyped(
                    "The desktop did not identify the focused window.".to_owned()
                ))
            );
        }
    }

    #[test]
    fn missing_or_failing_tools_are_told_apart() {
        for (error, expected) in [
            (
                CommandError::NotInstalled("hyprctl".to_owned()),
                HostError::Unsupported("Desktop tool hyprctl is not installed.".to_owned()),
            ),
            (
                CommandError::TimedOut("hyprctl".to_owned()),
                HostError::NothingTyped("Desktop tool hyprctl took too long.".to_owned()),
            ),
            (
                CommandError::Failed {
                    program: "hyprctl".to_owned(),
                    reason: None,
                },
                HostError::NothingTyped("Desktop tool hyprctl failed.".to_owned()),
            ),
        ] {
            let host = host(move |_, _| Err(error.clone()));
            assert_eq!(host.capture_target(), Err(expected));
        }
    }

    #[test]
    fn delivery_copies_then_focuses_if_needed_without_warping_and_presses_the_paste_shortcut() {
        let text = "--help $(not-a-command) `nor-this` café 👋\nsecond line";
        let enter = "wtype -s 250 -k Return";
        let mut observed = Vec::new();
        let mut expected = Vec::new();
        for (class, submit, shortcut, active, no_warps, other_class) in [
            ("browser", false, "CTRL", "0x1", false, "other"),
            ("browser", true, "CTRL", "0x1", false, "other"),
            ("kitty", false, "CTRL SHIFT", "0x1", false, "other"),
            ("Alacritty", true, "CTRL SHIFT", "0x1", false, "other"),
            (
                "org.gnome.Console",
                false,
                "CTRL SHIFT",
                "0x1",
                false,
                "other",
            ),
            ("browser", false, "CTRL", "0x2", false, "other"),
            ("browser", false, "CTRL", "0x1", true, "other"),
            ("browser", false, "CTRL", "0x1", false, ""),
        ] {
            let host = desktop_typing(
                vec![row("0x1", 1, other_class, 0), row("0x2", 2, class, 1)],
                active,
                "0x2",
                no_warps,
                Ok(String::new()),
            );
            let case = format!(
                "{class}, submit={submit}, active={active}, no_warps={no_warps}, other_class={other_class:?}"
            );
            assert_eq!(
                host.deliver(&window("0x2", 2, class), &paste(text), submit),
                Ok(Delivered::InWindow),
                "{case}"
            );
            let mut commands_for_case = vec![
                format!("wl-copy --type text/plain;charset=utf-8 <{text}>"),
                "hyprctl -j activewindow".to_owned(),
            ];
            if active != "0x2" {
                commands_for_case.extend([
                    "hyprctl -j clients".to_owned(),
                    "hyprctl -j getoption cursor:no_warps".to_owned(),
                    if no_warps {
                        "hyprctl dispatch focuswindow address:0x2".to_owned()
                    } else {
                        FOCUS_WITHOUT_WARP.to_owned()
                    },
                    "hyprctl -j activewindow".to_owned(),
                ]);
            }
            commands_for_case.extend([
                "hyprctl -j getoption input:kb_file".to_owned(),
                "hyprctl -j devices".to_owned(),
                format!("hyprctl dispatch sendshortcut {shortcut},code:55,address:0x2"),
            ]);
            commands_for_case.extend(submit.then(|| enter.to_owned()));
            expected.push((case.clone(), commands_for_case));
            observed.push((case, commands(&host)));
            assert_eq!(
                host.is_terminal(&window("0x2", 2, class)),
                shortcut == "CTRL SHIFT",
                "{class}"
            );
        }
        assert_eq!(observed, expected);
    }

    type Reply = Result<String, CommandError>;

    #[test]
    fn the_paste_key_is_the_one_that_types_v_in_the_layout_now_in_use() {
        let dvorak_file = keymap_file("dvorak", "us", "dvorak");
        let garbage =
            std::env::temp_dir().join(format!("thalvi-hyprland-{}-bad.xkb", std::process::id()));
        std::fs::write(&garbage, "not a keymap").unwrap();
        let garbage = garbage.to_string_lossy().into_owned();
        let us = || Ok(keyboards(&[("us", "", 0, true)]));
        let unset = || Ok(UNSET.to_owned());
        let failing = || Err(CommandError::TimedOut("hyprctl".to_owned()));
        let cases: Vec<(&str, Reply, Reply, &str)> = vec![
            ("us", unset(), us(), "code:55"),
            (
                "de",
                unset(),
                Ok(keyboards(&[("de", "", 0, true)])),
                "code:55",
            ),
            (
                "dvorak, where V sits elsewhere",
                unset(),
                Ok(keyboards(&[("us", "dvorak", 0, true)])),
                "code:60",
            ),
            (
                "the first layout, though another is active",
                unset(),
                Ok(keyboards(&[("us,de", "dvorak,", 1, true)])),
                "code:60",
            ),
            (
                "a first layout without a V falls back to one that has it",
                unset(),
                Ok(keyboards(&[("ru,us", "", 0, true)])),
                "code:55",
            ),
            (
                "the main keyboard, not a virtual one",
                unset(),
                Ok(keyboards(&[
                    ("de", "", 0, false),
                    ("us", "dvorak", 0, true),
                ])),
                "code:60",
            ),
            (
                "a kb_file, which the layout names do not describe",
                Ok(kb_file(&dvorak_file)),
                us(),
                "code:60",
            ),
            (
                "an option set to nothing is no kb_file",
                Ok(kb_file("")),
                us(),
                "code:55",
            ),
            (
                "a kb_file that is missing",
                Ok(kb_file("/no/such/keymap.xkb")),
                us(),
                "v",
            ),
            (
                "a kb_file that is no keymap",
                Ok(kb_file(&garbage)),
                us(),
                "v",
            ),
            (
                "a kb_file relative to the config",
                Ok(kb_file("keymap.xkb")),
                us(),
                "v",
            ),
            ("an option Hyprland does not answer", failing(), us(), "v"),
            ("an unreadable option", Ok("nope".to_owned()), us(), "v"),
            (
                "an unknown layout is left to Hyprland",
                unset(),
                Ok(keyboards(&[("no-such-layout", "", 0, true)])),
                "v",
            ),
            ("no keyboards", unset(), Ok(keyboards(&[])), "v"),
            ("not json", unset(), Ok("nope".to_owned()), "v"),
            ("devices failing", unset(), failing(), "v"),
        ];
        for (name, option, devices, expected) in cases {
            let host = host(move |argv, _| {
                if argv.iter().any(|arg| arg == "getoption") {
                    option.clone()
                } else {
                    devices.clone()
                }
            });
            assert_eq!(host.v_key(), expected, "{name}");
        }
        std::fs::remove_file(dvorak_file).unwrap();
        std::fs::remove_file(garbage).unwrap();
    }

    #[test]
    fn submitting_nothing_presses_only_enter_and_leaves_the_clipboard_alone() {
        let host = desktop(vec![row("0x1", 1, "kitty", 0)], "0x1", "0x1");
        assert_eq!(
            host.deliver(&window("0x1", 1, "kitty"), &paste(""), true),
            Ok(Delivered::InWindow)
        );
        assert_eq!(
            commands(&host).last().map(String::as_str),
            Some("wtype -k Return")
        );
        assert!(
            commands(&host)
                .iter()
                .all(|command| !command.starts_with("wl-copy") && !command.contains("sendshortcut"))
        );
    }

    #[test]
    fn nothing_is_pasted_when_the_target_is_gone_reused_or_not_focusable() {
        for (name, windows, lands_on, message) in [
            (
                "closed",
                vec![row("0x1", 1, "browser", 0)],
                "0x1",
                "The original window closed. Nothing was pasted.",
            ),
            (
                "address reused by another process",
                vec![row("0x2", 99, "terminal", 0)],
                "0x2",
                "The original window closed. Nothing was pasted.",
            ),
            (
                "focus did not move",
                vec![row("0x1", 1, "browser", 0), row("0x2", 2, "terminal", 1)],
                "0x1",
                "The target could not be focused. Nothing was pasted.",
            ),
            (
                "focus dispatch was refused",
                vec![row("0x1", 1, "browser", 0), row("0x2", 2, "terminal", 1)],
                "",
                "The target could not be focused. Nothing was pasted.",
            ),
        ] {
            let host = desktop(windows, "0x1", lands_on);
            assert_eq!(
                host.deliver(&window("0x2", 2, "terminal"), &paste("hi"), true),
                Err(HostError::NothingTyped(message.to_owned())),
                "{name}"
            );
            if name == "focus dispatch was refused" {
                assert!(
                    commands(&host)
                        .iter()
                        .any(|command| command == FOCUS_WITHOUT_WARP),
                    "the batch must restore the setting even when focus is refused"
                );
            }
            // The text is kept on the clipboard, and no key is pressed.
            assert!(
                commands(&host)
                    .iter()
                    .all(|command| !command.starts_with("wtype")
                        && !command.contains("sendshortcut")),
                "{name}"
            );
            assert_eq!(
                commands(&host)[0],
                "wl-copy --type text/plain;charset=utf-8 <hi>",
                "{name}"
            );
        }
    }

    #[test]
    fn a_key_tool_that_fails_after_focus_may_have_pasted_part_of_the_text() {
        let partial = HostError::MaybePartial(
            "Thalvi may or may not have pasted the text. Check the window before trying again."
                .to_owned(),
        );
        let enter_failed = HostError::MaybePartial(
            "The text was pasted, but Thalvi may not have pressed Enter. Check the window before trying again."
                .to_owned(),
        );
        let failed = |program: &str| CommandError::Failed {
            program: program.to_owned(),
            reason: None,
        };
        for (name, program, reply, submit, expected) in [
            (
                "shortcut tool fails",
                "hyprctl",
                Err(failed("hyprctl")),
                false,
                partial,
            ),
            (
                "shortcut refused",
                "hyprctl",
                Ok("window not found".to_owned()),
                false,
                HostError::NothingTyped(
                    "The desktop would not press the paste keys: window not found. Nothing was pasted."
                        .to_owned(),
                ),
            ),
            (
                "enter fails after the paste",
                "wtype",
                Err(failed("wtype")),
                true,
                enter_failed.clone(),
            ),
            (
                "enter tool missing after the paste",
                "wtype",
                Err(CommandError::NotInstalled("wtype".to_owned())),
                true,
                enter_failed,
            ),
        ] {
            let host = host(move |argv, _| match argv {
                [tool, ..] if tool == program && (tool == "wtype" || argv[2] == "sendshortcut") => {
                    reply.clone()
                }
                [_, _, query] if query == "clients" => Ok(format!("[{}]", row("0x1", 1, "a", 0))),
                [_, _, query] if query == "activewindow" => Ok(row("0x1", 1, "a", 0)),
                [_, _, _, _] if argv[2] == "sendshortcut" => Ok("ok".to_owned()),
                _ => Ok(String::new()),
            });
            assert_eq!(
                host.deliver(&window("0x1", 1, "a"), &paste("hi"), submit),
                Err(expected),
                "{name}"
            );
        }
    }

    #[test]
    fn a_missing_enter_tool_is_unsupported_when_nothing_was_pasted() {
        let host = host(|argv, _| match argv[0].as_str() {
            "wtype" => Err(CommandError::NotInstalled("wtype".to_owned())),
            _ if argv.last().is_some_and(|arg| arg == "clients") => {
                Ok(format!("[{}]", row("0x1", 1, "a", 0)))
            }
            _ if argv.last().is_some_and(|arg| arg == "activewindow") => Ok(row("0x1", 1, "a", 0)),
            _ => Ok("ok".to_owned()),
        });
        assert_eq!(
            host.deliver(&window("0x1", 1, "a"), &paste(""), true),
            Err(HostError::Unsupported(
                "Desktop tool wtype is not installed. Nothing was pasted.".to_owned()
            ))
        );
    }

    mod copies;

    #[test]
    fn focusing_an_app_picks_its_most_recently_used_window_by_class_ignoring_case() {
        let app = |classes: &[&str], shortcut: Option<Shortcut>| App {
            classes: classes.iter().map(|class| (*class).to_owned()).collect(),
            executables: Vec::new(),
            shortcut,
            references: None,
        };
        let windows = || {
            vec![
                row("0x1", 1, "Slack", 3),
                row("0x2", 2, "Code", 2),
                row("0x3", 3, "code", 1),
                row("0x4", 4, "code", -1),
                row("0x5", 5, "", 0),
            ]
        };
        let host = desktop(windows(), "0x1", "0x3");
        assert_eq!(
            host.focus_app(&app(&["CODE"], None)),
            Ok(window("0x3", 3, "code"))
        );
        assert_eq!(
            commands(&host),
            [
                "hyprctl -j clients",
                "hyprctl -j clients",
                "hyprctl dispatch focuswindow address:0x3",
                "hyprctl -j activewindow",
            ]
        );

        let host = desktop(windows(), "0x1", "0x1");
        assert_eq!(
            host.focus_app(&app(&["terminal"], None)),
            Err(HostError::NothingTyped(
                "No window of that app is open.".to_owned()
            ))
        );
        assert_eq!(commands(&host), ["hyprctl -j clients"]);
    }

    #[test]
    fn an_apps_shortcut_is_pressed_only_after_focus_is_verified() {
        let app = App {
            classes: vec!["code".to_owned()],
            executables: Vec::new(),
            shortcut: Some(Shortcut {
                modifiers: vec![
                    Modifier::Ctrl,
                    Modifier::Shift,
                    Modifier::Alt,
                    Modifier::Logo,
                ],
                key: "Return".to_owned(),
            }),
            references: None,
        };
        let host = desktop(vec![row("0x1", 1, "code", 0)], "0x1", "0x1");
        assert_eq!(host.focus_app(&app), Ok(window("0x1", 1, "code")));
        assert_eq!(
            commands(&host).last().map(String::as_str),
            Some("wtype -M ctrl -M shift -M alt -M logo -k Return")
        );

        let host = desktop(
            vec![row("0x1", 1, "code", 0), row("0x2", 2, "slack", 1)],
            "0x2",
            "0x2",
        );
        assert_eq!(
            host.focus_app(&app),
            Err(HostError::NothingTyped(
                "The target could not be focused.".to_owned()
            ))
        );
        assert!(
            commands(&host)
                .iter()
                .all(|command| !command.starts_with("wtype"))
        );

        for (name, typing, expected) in [
            (
                "wtype is missing",
                CommandError::NotInstalled("wtype".to_owned()),
                HostError::Unsupported("Desktop tool wtype is not installed.".to_owned()),
            ),
            (
                "wtype fails after focus",
                CommandError::Failed {
                    program: "wtype".to_owned(),
                    reason: None,
                },
                HostError::MaybePartial(
                    "The app's shortcut may have been pressed only partly. Check the app."
                        .to_owned(),
                ),
            ),
        ] {
            let host = desktop_typing(
                vec![row("0x1", 1, "code", 0)],
                "0x1",
                "0x1",
                false,
                Err(typing),
            );
            assert_eq!(host.focus_app(&app), Err(expected), "{name}");
        }
    }

    #[test]
    fn the_list_keys_are_a_submap_that_hyprland_must_confirm() {
        for (on, submap) in [(true, "thalvi"), (false, "reset")] {
            let host = host(|_, _| Ok("ok\n".to_owned()));
            assert_eq!(host.list_keys(on), Ok(()));
            assert_eq!(
                commands(&host),
                [format!("hyprctl dispatch submap {submap}")]
            );
            let refused = Ok("Cannot set submap: submap doesn't exist\n".to_owned());
            for reply in [refused, Err(CommandError::TimedOut("hyprctl".to_owned()))] {
                let host = self::host(move |_, _| reply.clone());
                assert!(matches!(
                    host.list_keys(on),
                    Err(HostError::NothingTyped(_))
                ));
            }
        }
    }

    #[test]
    fn a_folder_opens_in_the_file_manager() {
        let ready = host(|_, _| Ok(String::new()));
        assert_eq!(
            ready.open_folder(Path::new("/home/me/.local/share/thalvi")),
            Ok(())
        );
        let want = "detached xdg-open /home/me/.local/share/thalvi";
        assert_eq!(commands(&ready), [want]);
    }

    #[test]
    fn urls_open_in_a_new_tab_of_a_supported_default_browser() {
        let url = WebUrl::parse("https://example.com/Case?q=Value").unwrap();
        for (default, command) in [
            ("firefox_firefox.desktop\n", "/snap/bin/firefox"),
            ("firefox.desktop", "firefox"),
            ("chromium_chromium.desktop", "/snap/bin/chromium"),
            ("chromium.desktop", "chromium"),
            ("google-chrome.desktop", "google-chrome"),
            ("google-chrome-stable.desktop", "google-chrome-stable"),
        ] {
            let host = host(move |argv, _| {
                Ok(if argv[0] == "xdg-settings" {
                    default.to_owned()
                } else {
                    String::new()
                })
            });
            assert_eq!(host.open_url(&url), Ok(()), "{default}");
            assert_eq!(
                commands(&host),
                [
                    "xdg-settings get default-web-browser".to_owned(),
                    format!("detached {command} --new-tab https://example.com/Case?q=Value"),
                ],
                "{default}"
            );
        }

        let host = host(|_, _| Ok("other.desktop".to_owned()));
        assert_eq!(
            host.open_url(&url),
            Err(HostError::Unsupported(
                "The default browser does not support this new-tab action yet.".to_owned()
            ))
        );
        assert_eq!(commands(&host), ["xdg-settings get default-web-browser"]);
    }

    #[test]
    fn hyprctl_window_lists_rank_identifiable_rows_by_focus_history() {
        let host = desktop(
            vec![
                row("0x1", 1, "a", 5),
                r#"{"address": "0x2", "pid": 2, "class": "never"}"#.to_owned(),
                row("0x3", 3, "b", 0),
                row("0x4", 4, "c", -1),
                row("not-an-address", 5, "d", 0),
                row("0x6", 0, "e", 0),
                r#"{"address": "0x7"}"#.to_owned(),
            ],
            "0x3",
            "0x3",
        );
        let order: Vec<_> = host
            .windows()
            .unwrap()
            .into_iter()
            .map(|window| window.address)
            .collect();
        assert_eq!(order, ["0x3", "0x1", "0x2", "0x4"]);

        for json in ["{}", "[42]", "nope"] {
            let host = self::host(move |_, _| Ok(json.to_owned()));
            assert_eq!(
                host.windows(),
                Err(HostError::NothingTyped(
                    "The desktop returned an invalid window list.".to_owned()
                )),
                "{json}"
            );
        }
    }

    fn sorted(mut formats: Vec<Format>) -> Vec<Format> {
        formats.sort_by(|a, b| a.mime().cmp(b.mime()));
        formats
    }

    /// A desktop over `clipboard` with `windows` open and `active` focused.
    fn holding(
        clipboard: FakeClipboard,
        windows: Vec<String>,
        active: &'static str,
    ) -> Hyprland<FakeRunner> {
        desktop_typing_on(clipboard, windows, active, active, false, Ok(String::new()))
    }

    #[test]
    fn a_paste_puts_back_every_format_the_clipboard_held() {
        let mine = vec![
            Format::new("image/png", vec![0x89, b'P', b'N', b'G', 0, 1, 255]),
            Format::text("before ✓\nsecond line"),
        ];
        let clipboard = FakeClipboard::holding(mine.clone());
        let host = holding(clipboard.clone(), vec![row("0x1", 1, "kitty", 0)], "0x1");
        let target = host.capture_target().unwrap();
        assert_eq!(
            host.deliver(&target, &paste("hi"), false),
            Ok(Delivered::InWindow)
        );
        assert_eq!(
            clipboard.formats(),
            vec![Format::text("hi")],
            "the dictation replaces the selection"
        );
        let bytes = mine.iter().map(|format| format.bytes().len()).sum();
        match host.restore_clipboard().unwrap() {
            Restored::Back {
                formats,
                bytes: restored,
                snapshot,
                skipped_formats,
            } => {
                assert_eq!((formats, restored), (2, bytes));
                assert_eq!(skipped_formats, 0);
                assert!(snapshot <= Duration::from_secs(1));
            }
            other => panic!("expected every format back, got {other:?}"),
        }
        assert_eq!(sorted(clipboard.formats()), sorted(mine));
        assert_eq!(
            host.restore_clipboard(),
            Ok(Restored::Nothing),
            "a paste is put back once"
        );
    }

    #[test]
    fn an_empty_clipboard_stays_empty_after_a_paste() {
        let quit_owner = FakeClipboard::holding(vec![
            Format::text("copied"),
            Format::new("image/png", vec![1, 2, 3]),
        ]);
        quit_owner.owner_exited();
        for (case, clipboard) in [
            (
                "nothing was ever copied",
                FakeClipboard::holding(Vec::new()),
            ),
            ("the owner of the copy exited", quit_owner),
        ] {
            let host = holding(clipboard.clone(), vec![row("0x1", 1, "kitty", 0)], "0x1");
            let target = host.capture_target().unwrap();
            host.deliver(&target, &paste("hi"), false).unwrap();
            match host.restore_clipboard().unwrap() {
                Restored::Back {
                    formats,
                    bytes,
                    snapshot,
                    skipped_formats,
                } => {
                    assert_eq!((formats, bytes), (0, 0), "{case}");
                    assert_eq!(skipped_formats, 0, "{case}");
                    assert!(snapshot <= Duration::from_secs(1), "{case}");
                }
                other => panic!("{case}: expected an empty clipboard back, got {other:?}"),
            }
            assert_eq!(clipboard.formats().len(), 0, "{case}");
        }
    }

    #[test]
    fn a_format_too_large_to_snapshot_does_not_keep_the_rest_off_the_clipboard() {
        let clipboard = FakeClipboard::holding(vec![
            Format::new("image/png", vec![7; (32 << 20) + 1]),
            Format::text("before"),
        ]);
        let host = holding(clipboard.clone(), vec![row("0x1", 1, "kitty", 0)], "0x1");
        let target = host.capture_target().unwrap();
        host.deliver(&target, &paste("hi"), false).unwrap();
        match host.restore_clipboard().unwrap() {
            Restored::Back {
                formats,
                bytes,
                skipped_formats,
                ..
            } => {
                assert_eq!((formats, bytes), (1, 6));
                assert_eq!(skipped_formats, 1);
            }
            other => panic!("expected the text back, got {other:?}"),
        }
        assert_eq!(clipboard.formats(), vec![Format::text("before")]);
    }

    #[test]
    fn a_second_dictation_puts_back_what_the_clipboard_held_before_the_first() {
        let mine = vec![Format::text("mine")];
        let clipboard = FakeClipboard::holding(mine.clone());
        let host = holding(clipboard.clone(), vec![row("0x1", 1, "kitty", 0)], "0x1");
        let target = host.capture_target().unwrap();
        host.deliver(&target, &paste("one"), false).unwrap();
        host.deliver(&target, &paste("two"), false).unwrap();
        match host.restore_clipboard().unwrap() {
            Restored::Back { formats, .. } => assert_eq!(formats, 1),
            other => panic!("expected the original back, got {other:?}"),
        }
        assert_eq!(clipboard.formats(), mine);
        let writes = clipboard.writes();
        assert_eq!(
            writes.len(),
            3,
            "the dictation twice, then the original: {writes:?}"
        );
        assert_eq!(writes[0], vec![Format::text("one")]);
        assert_eq!(writes[1], vec![Format::text("two")]);
        assert_eq!(writes[2], mine);
    }

    #[test]
    fn a_copy_during_the_restore_window_keeps_the_new_clipboard_even_with_the_same_bytes() {
        for same in [false, true] {
            let clipboard = FakeClipboard::holding(vec![Format::text("mine")]);
            let host = holding(clipboard.clone(), vec![row("0x1", 1, "kitty", 0)], "0x1");
            let target = host.capture_target().unwrap();
            host.deliver(&target, &paste("hi"), false).unwrap();
            let newer = if same { "hi" } else { "newer" };
            host.copy(newer).unwrap();
            assert_eq!(host.restore_clipboard(), Ok(Restored::Newer), "{newer}");
            assert_eq!(clipboard.formats(), vec![Format::text(newer)], "{newer}");
            assert_eq!(
                clipboard.writes().len(),
                2,
                "{newer}: the dictation and the copy, no restore"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_copy_200_ms_after_the_paste_keeps_the_new_clipboard() {
        // High risk: #762 - a copy inside the 500 ms window may carry the very same text as
        // the dictation; ownership, not a byte comparison, decides whether it is put back.
        use crate::capture::{CaptureRequest, CaptureRoute};
        use crate::config::DesktopConfig;
        use crate::delivery::Delivery;
        use crate::engine::CaptureOutcome;
        use crate::metrics::Recorder;

        for same in [false, true] {
            let clipboard = FakeClipboard::holding(vec![Format::text("mine")]);
            let delivery = Delivery::new(holding(
                clipboard.clone(),
                vec![row("0x1", 1, "kitty", 0)],
                "0x1",
            ));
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
                    .delivered,
                "{same}"
            );
            tokio::time::advance(Duration::from_millis(200)).await;
            let newer = if same { "hi" } else { "newer" };
            clipboard.copied(vec![Format::text(newer)]);
            tokio::time::advance(Duration::from_millis(299)).await;
            assert_eq!(clipboard.writes().len(), 1, "{newer}: not before 500 ms");
            assert!(delivery.restored().await);
            assert_eq!(clipboard.formats(), vec![Format::text(newer)], "{newer}");
            assert_eq!(
                clipboard.writes().len(),
                1,
                "{newer}: the timer left the newer copy alone"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_restore_records_counts_and_never_the_text() {
        use crate::capture::{CaptureRequest, CaptureRoute};
        use crate::config::DesktopConfig;
        use crate::delivery::Delivery;
        use crate::engine::CaptureOutcome;
        use crate::metrics::{RecordKinds, Recorder};

        let dir = std::env::temp_dir().join(format!("thalvi-762-metrics-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let clipboard = FakeClipboard::holding(vec![
            Format::text("SECRET-mine"),
            Format::new("image/png", vec![1]),
        ])
        .unreadable("image/png");
        let delivery = Delivery::new(holding(clipboard, vec![row("0x1", 1, "kitty", 0)], "0x1"));
        let recorder = Recorder::in_dir(
            RecordKinds {
                metrics: true,
                text: false,
                audio: false,
            },
            &dir,
        )
        .unwrap();
        let config = DesktopConfig::from_json_str("{}").unwrap();
        let bound = delivery.bind(&recorder).await;
        let paste = CaptureOutcome::Accepted(CaptureRequest {
            route: CaptureRoute::Paste,
            text: "SECRET-hi".to_owned(),
        });
        delivery
            .finish(&paste, &bound, &config, &recorder)
            .await
            .unwrap();
        assert!(delivery.restored().await);
        drop(delivery);
        recorder.finish().await;
        let line = std::fs::read_to_string(dir.join("metrics.jsonl"))
            .unwrap()
            .lines()
            .find(|line| line.contains("desktop_clipboard_restore"))
            .expect("a restore was recorded")
            .to_owned();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(line.contains("\"outcome\":\"restored\""), "{line}");
        assert!(line.contains("\"formats\":1"), "{line}");
        assert!(line.contains("\"skipped_formats\":1"), "{line}");
        assert!(!line.contains("SECRET"), "no contents in metrics: {line}");
    }

    #[test]
    fn an_enter_only_submit_keeps_the_restore_a_paste_left_waiting() {
        let mine = vec![Format::text("mine")];
        let clipboard = FakeClipboard::holding(mine.clone());
        let host = holding(clipboard.clone(), vec![row("0x1", 1, "kitty", 0)], "0x1");
        let target = host.capture_target().unwrap();
        host.deliver(&target, &paste("hi"), false).unwrap();
        host.deliver(&target, &paste(""), true).unwrap();
        match host.restore_clipboard().unwrap() {
            Restored::Back { formats, .. } => assert_eq!(formats, 1),
            other => panic!("expected the original back after the submit, got {other:?}"),
        }
        assert_eq!(clipboard.formats(), mine);
        assert_eq!(
            clipboard.writes().len(),
            2,
            "the dictation, then the original once"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_restore_that_wakes_during_a_second_paste_waits_until_its_last_key() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;

        use crate::capture::{CaptureRequest, CaptureRoute};
        use crate::config::DesktopConfig;
        use crate::delivery::Delivery;
        use crate::engine::CaptureOutcome;
        use crate::metrics::Recorder;

        let mine = vec![Format::text("mine")];
        let clipboard = FakeClipboard::holding(mine.clone());
        let armed = std::sync::Arc::new(AtomicBool::new(false));
        let (reached, mut reached_rx) = tokio::sync::mpsc::unbounded_channel();
        let (go, go_rx) = mpsc::channel();
        let (go, go_rx) = (go, std::sync::Mutex::new(go_rx));
        let host = on(clipboard.clone(), {
            let armed = std::sync::Arc::clone(&armed);
            move |argv, _| {
                if argv.first().is_some_and(|program| program == "wtype")
                    && armed.swap(false, Ordering::SeqCst)
                {
                    let _ = reached.send(());
                    let _ = go_rx.lock().unwrap().recv_timeout(Duration::from_secs(5));
                }
                match argv.get(2).map(String::as_str) {
                    Some("activewindow") => Ok(row("0x1", 1, "kitty", 0)),
                    Some("clients") => Ok(format!("[{}]", row("0x1", 1, "kitty", 0))),
                    Some("getoption") => Ok("{}".to_owned()),
                    _ => Ok("ok\n".to_owned()),
                }
            }
        });
        let delivery = Arc::new(Delivery::new(host));
        let recorder = Recorder::disabled();
        let config = DesktopConfig::from_json_str("{}").unwrap();
        let bound = delivery.bind(&recorder).await;
        let first = CaptureOutcome::Accepted(CaptureRequest {
            route: CaptureRoute::Paste,
            text: "one".to_owned(),
        });
        assert!(
            delivery
                .finish(&first, &bound, &config, &recorder)
                .await
                .unwrap()
                .delivered
        );
        tokio::time::advance(Duration::from_millis(300)).await;
        armed.store(true, Ordering::SeqCst);
        let second = tokio::spawn({
            let delivery = Arc::clone(&delivery);
            async move {
                let submit = CaptureOutcome::Accepted(CaptureRequest {
                    route: CaptureRoute::Submit,
                    text: "two".to_owned(),
                });
                delivery
                    .finish(&submit, &bound, &config, &recorder)
                    .await
                    .unwrap()
            }
        });
        tokio::time::timeout(Duration::from_secs(5), reached_rx.recv())
            .await
            .expect("the second paste is in flight")
            .expect("the submit reached Enter");
        tokio::time::advance(Duration::from_millis(201)).await;
        go.send(()).unwrap();
        assert!(second.await.unwrap().delivered);
        let last = tokio::time::Instant::now();
        tokio::time::advance(Duration::from_millis(499)).await;
        assert_eq!(clipboard.formats(), vec![Format::text(" two")]);
        assert!(delivery.restored().await);
        assert_eq!(last.elapsed(), Duration::from_millis(500));
        assert_eq!(clipboard.formats(), mine);
        assert_eq!(
            clipboard.writes().len(),
            3,
            "both dictations, then the original once"
        );
    }
}
