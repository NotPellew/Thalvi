//! GNOME Wayland host: the app's own X11 GTK clipboard and `gio`, since Mutter shows apps no focused window and takes no typed keys.
//! With the opt-in paste-keys switch on, keys go through the `RemoteDesktop` portal instead.

mod portal;
mod toolkit;

use self::portal::{Portal, PortalFailure, RemoteDesktop};
use self::toolkit::{Gtk, Toolkit};

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::command::{CommandRunner, SystemRunner, tool};
use super::{
    App, AppMatchLimit, AudioDelivery, Delivered, HoldReport, HoldSource, Host, HostError,
    InputCall, Linking, NO_APP_KNOWN, PasteKeys, PasteText, Reference, Restored, WebUrl, WindowApp,
};
use crate::hold::{HoldChange, KeyBind};
use crate::learn::{FieldLimit, FieldProbe};

/// How the host waits between a paste and Enter, the same pause Hyprland's `wtype -s 250` makes
/// (decisions/delivery.md); the test seam records the wait instead of sleeping.
pub trait Sleeper: Send + Sync {
    /// Waits `duration` on the calling thread.
    fn sleep(&self, duration: Duration);
}

/// Sleeps on the calling thread.
pub struct ThreadSleep;

impl Sleeper for ThreadSleep {
    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// The paste-and-Enter pause after a paste, so a terminal agent does not read the Enter as a new line.
const ENTER_WAIT: Duration = Duration::from_millis(250);

/// Where GNOME dictation goes: the clipboard, or with the paste-keys switch on, the focused window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// The text waits on the clipboard for the user to paste.
    Clipboard,
    /// The text is pasted into whatever window has focus, through the portal.
    FocusedWindow,
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Clipboard => f.write_str("the clipboard"),
            Self::FocusedWindow => f.write_str("the focused window"),
        }
    }
}

/// The paste-keys switch. Locked only briefly and never across a portal call, so the runner
/// and Settings read it at once even while a permission dialog waits for an answer.
#[derive(Default)]
struct Switch {
    on: bool,
    /// A refusal or a missing portal keeps the switch copies-only until `paste_keys(true)` runs.
    sticky: bool,
    /// The last portal problem in plain words, for the Settings row; cleared by a good paste.
    problem: Option<String>,
}

/// The GNOME Wayland desktop.
pub struct Gnome<R = SystemRunner, T = Gtk, P = LazyPortal, S = ThreadSleep> {
    run: R,
    toolkit: T,
    portal: P,
    sleep: S,
    /// The file holding the portal's restore token, owner-only; `None` when the platform has
    /// no per-user data directory.
    token_path: Option<PathBuf>,
    switch: Mutex<Switch>,
    /// The open portal session, held across portal calls so pastes and releases take turns.
    session: Mutex<Option<portal::Session>>,
    /// The input calls since the last drain, recorded as metrics.
    calls: Mutex<Vec<InputCall>>,
}

impl Gnome {
    pub(super) fn system() -> Self {
        Self {
            run: SystemRunner,
            toolkit: Gtk,
            portal: LazyPortal::default(),
            sleep: ThreadSleep,
            token_path: token_file(),
            switch: Mutex::default(),
            session: Mutex::default(),
            calls: Mutex::default(),
        }
    }

    /// GNOME cannot tell an app when a key is let go, so a held key cannot dictate.
    ///
    /// # Errors
    /// Never fails.
    #[expect(
        clippy::unnecessary_wraps,
        reason = "the same signature as the other hosts, whose hook can fail"
    )]
    pub fn watch_hold_keys(
        _keys: &[KeyBind],
        _on_change: impl Fn(usize, HoldChange) + Send + 'static,
        _on_problem: impl Fn(HoldReport) + Send + Sync + 'static,
    ) -> Result<HoldSource, HostError> {
        Ok(HoldSource::Unavailable(
            "GNOME Wayland does not tell Thalvi when a key is let go, so holding a key to dictate or write is unavailable. The wake word still works.",
        ))
    }

    /// Control is available through the agent and overlay only.
    #[must_use]
    pub fn control_key() -> HoldSource {
        HoldSource::Unavailable("GNOME does not support a global Control key.")
    }
}

/// Connects to the portal on the first call only, so with the paste-keys switch off the app
/// never touches the portal. A failed connect is not remembered: the next call tries again,
/// so a portal that was not ready yet can answer later. [`reset`](Portal::reset) drops the
/// cached connection, so turning the switch off and on connects again.
pub struct LazyPortal {
    connect: fn() -> Result<std::sync::Arc<dyn Portal>, PortalFailure>,
    connection: Mutex<Option<std::sync::Arc<dyn Portal>>>,
}

impl Default for LazyPortal {
    fn default() -> Self {
        Self::new(|| {
            RemoteDesktop::connect()
                .map(|portal| std::sync::Arc::new(portal) as std::sync::Arc<dyn Portal>)
        })
    }
}

impl LazyPortal {
    fn new(connect: fn() -> Result<std::sync::Arc<dyn Portal>, PortalFailure>) -> Self {
        Self {
            connect,
            connection: Mutex::new(None),
        }
    }

    fn get(&self) -> Result<std::sync::Arc<dyn Portal>, PortalFailure> {
        let mut slot = self
            .connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(portal) = slot.as_ref() {
            return Ok(portal.clone());
        }
        let portal = (self.connect)()?;
        *slot = Some(portal.clone());
        Ok(portal)
    }
}

impl Portal for LazyPortal {
    fn open(&self, restore_token: Option<&str>) -> Result<portal::Opened, PortalFailure> {
        self.get()?.open(restore_token)
    }

    fn key(
        &self,
        session: &portal::Session,
        keycode: i32,
        pressed: bool,
    ) -> Result<(), PortalFailure> {
        self.get()?.key(session, keycode, pressed)
    }

    fn close(&self, session: &portal::Session) -> Result<(), PortalFailure> {
        self.get()?.close(session)
    }

    fn reset(&self) {
        let mut slot = self
            .connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *slot = None;
    }
}

/// Where the portal's restore token lives: a file in the app's per-user data directory
/// (`dirs::data_local_dir()/thalvi`, where the history, models and recordings already live),
/// never the config, readable only by its owner. `None` when the platform has no per-user data
/// directory.
fn token_file() -> Option<PathBuf> {
    dirs::data_local_dir().map(|dir| dir.join("thalvi").join("portal-restore-token"))
}

impl<R: CommandRunner, T: Toolkit, P: Portal, S: Sleeper> Gnome<R, T, P, S> {
    fn gio_open(&self, what: &str) -> Result<(), HostError> {
        self.run
            .run("gio", &["open", what], None)
            .map(|_| ())
            .map_err(|error| tool(&error))
    }

    /// The top of the work area, below the panel, in logical pixels; the app runs on the X11
    /// backend here, where a window can be placed below it.
    ///
    /// # Errors
    /// Why the work area could not be read.
    pub(super) fn overlay_top(&self) -> Result<f64, HostError> {
        self.toolkit.work_area_top()
    }

    fn switch(&self) -> std::sync::MutexGuard<'_, Switch> {
        self.switch.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn session(&self) -> std::sync::MutexGuard<'_, Option<portal::Session>> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the focused-window target is live: the switch is on and nothing sticky refuses it.
    fn window_target(&self) -> bool {
        let switch = self.switch();
        switch.on && !switch.sticky
    }

    /// Records a portal failure for the Settings row; a refusal or a missing portal is sticky.
    fn failed(&self, failure: &PortalFailure) {
        let mut switch = self.switch();
        switch.problem = Some(failure.sentence());
        if matches!(failure, PortalFailure::Refused | PortalFailure::Missing) {
            switch.sticky = true;
        }
    }

    /// Runs one portal call, timing it into the drained input calls.
    fn timed<Out>(
        &self,
        name: &'static str,
        call: impl FnOnce() -> Result<Out, PortalFailure>,
    ) -> Result<Out, PortalFailure> {
        let started = Instant::now();
        let result = call();
        let outcome = match &result {
            Ok(_) => "ok",
            Err(failure) => failure.outcome(),
        };
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(InputCall {
                name,
                outcome,
                latency: started.elapsed(),
            });
        result
    }

    /// The stored restore token, when there is one.
    fn stored_token(&self) -> Option<String> {
        let path = self.token_path.as_ref()?;
        std::fs::read_to_string(path).ok().and_then(|token| {
            let token = token.trim();
            (!token.is_empty()).then(|| token.to_owned())
        })
    }

    /// Saves `token` over the stored one, owner-only.
    fn store_token(&self, token: &str) {
        let Some(path) = self.token_path.as_ref() else {
            tracing::warn!("no per-user data directory, so the portal restore token is not saved");
            return;
        };
        if let Some(parent) = path.parent()
            && let Err(error) = crate::private::create_dir(parent)
        {
            tracing::warn!(
                "could not create the portal token folder {}: {error}",
                parent.display()
            );
        }
        if let Err(error) = crate::private::write_atomically(path, token.as_bytes()) {
            tracing::warn!(
                "could not save the portal restore token to {}: {error}",
                path.display()
            );
        }
    }

    /// Presses or releases `keycode` on the open session, recording the call.
    fn key(
        &self,
        session: &portal::Session,
        keycode: i32,
        pressed: bool,
    ) -> Result<(), PortalFailure> {
        self.timed("portal_keys", || self.portal.key(session, keycode, pressed))
    }

    /// Sets the clipboard as today, then presses Ctrl+V through the portal — opening or
    /// restoring the session first — and Enter after [`ENTER_WAIT`] when `enter`. GNOME names
    /// no window, so the keys go to whatever has focus.
    fn paste_into_window(&self, text: &PasteText, enter: bool) -> Result<Delivered, HostError> {
        let paste = !text.as_str().is_empty();
        if paste {
            self.toolkit.set_clipboard(text.as_str())?;
        }
        let mut open = self.session();
        let session = if let Some(session) = open.as_ref() {
            session.clone()
        } else {
            let token = self.stored_token();
            let name = if token.is_some() {
                "portal_restore"
            } else {
                "portal_start"
            };
            match self.timed(name, || self.portal.open(token.as_deref())) {
                Ok(opened) => {
                    // A token is single-use; each new one replaces the stored one, and an
                    // absent one (the grant is not persisted) leaves the stored token alone.
                    if let Some(token) = &opened.restore_token {
                        self.store_token(token);
                    }
                    *open = Some(opened.session.clone());
                    opened.session
                }
                Err(failure) => {
                    self.failed(&failure);
                    return Err(HostError::NothingTyped(failure.sentence()));
                }
            }
        };
        let mut down: Vec<i32> = Vec::new();
        let mut sent = false;
        let mut failure = None;
        if paste {
            // Ctrl down, V down, V up, Ctrl up.
            for (keycode, pressed) in [
                (portal::CTRL_L, true),
                (portal::V, true),
                (portal::V, false),
                (portal::CTRL_L, false),
            ] {
                if let Err(failed) = self.send_key(&session, &mut down, &mut sent, keycode, pressed)
                {
                    failure = Some(failed);
                    break;
                }
            }
        }
        if failure.is_none() && enter {
            if paste {
                self.sleep.sleep(ENTER_WAIT);
            }
            for (keycode, pressed) in [(portal::RETURN, true), (portal::RETURN, false)] {
                if let Err(failed) = self.send_key(&session, &mut down, &mut sent, keycode, pressed)
                {
                    failure = Some(failed);
                    break;
                }
            }
        }
        // A failure after a key went down would leave it held, so always try to release
        // whatever is still down.
        for keycode in down.drain(..) {
            let _ = self.key(&session, keycode, false);
        }
        match failure {
            None => {
                self.switch().problem = None;
                Ok(Delivered::InWindow)
            }
            Some(failed) => {
                self.failed(&failed);
                // The session is gone; the next paste reopens it from the token.
                if failed == PortalFailure::Closed {
                    *open = None;
                }
                // Once any key went out it is not known whether the text reached the window.
                let sentence = failed.sentence();
                Err(if sent {
                    HostError::MaybePartial(sentence)
                } else {
                    HostError::NothingTyped(sentence)
                })
            }
        }
    }

    /// Sends one key event, remembering which keys are down and whether any key went out.
    fn send_key(
        &self,
        session: &portal::Session,
        down: &mut Vec<i32>,
        sent: &mut bool,
        keycode: i32,
        pressed: bool,
    ) -> Result<(), PortalFailure> {
        self.key(session, keycode, pressed)?;
        *sent = true;
        if pressed {
            down.push(keycode);
        } else {
            down.retain(|held| *held != keycode);
        }
        Ok(())
    }
}

impl<R: CommandRunner, T: Toolkit, P: Portal, S: Sleeper> Host for Gnome<R, T, P, S> {
    type Target = Target;

    // The overlay is an ordinary window here, and a click on it only focuses it.
    fn overlay_takes_clicks(&self) -> bool {
        true
    }

    fn copies_only(&self) -> bool {
        !self.window_target()
    }

    // No window is read on GNOME, so no line can be held back from a terminal here.
    fn is_terminal(&self, _target: &Target) -> bool {
        false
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

    fn writing_target(&self, _target: &Target) -> Result<WindowApp, AppMatchLimit> {
        Err(AppMatchLimit::Gnome)
    }

    fn recent_app(&self) -> Result<Option<WindowApp>, AppMatchLimit> {
        Err(AppMatchLimit::Gnome)
    }

    fn capture_target(&self) -> Result<Target, HostError> {
        Ok(if self.window_target() {
            Target::FocusedWindow
        } else {
            Target::Clipboard
        })
    }

    fn deliver(
        &self,
        target: &Target,
        text: &PasteText,
        enter: bool,
    ) -> Result<Delivered, HostError> {
        match target {
            Target::Clipboard => {
                if text.as_str().is_empty() {
                    return Err(HostError::Unsupported(
                        "There is no text to copy, and Thalvi cannot press Enter on GNOME Wayland."
                            .to_owned(),
                    ));
                }
                self.toolkit.set_clipboard(text.as_str())?;
                Ok(Delivered::OnClipboard)
            }
            Target::FocusedWindow => self.paste_into_window(text, enter),
        }
    }

    fn audio_target(&self) -> Result<Option<Target>, HostError> {
        Err(HostError::Unsupported(
            "GNOME Wayland cannot identify the focused window.".to_owned(),
        ))
    }

    fn copy_audio(&self, _path: &Path, _into: Option<&Target>) -> Result<AudioDelivery, HostError> {
        Err(HostError::Unsupported(
            "GNOME Wayland cannot detect the release of the audio key.".to_owned(),
        ))
    }

    fn link_reference(
        &self,
        _target: &Target,
        _reference: Reference,
    ) -> Result<Linking, HostError> {
        Err(HostError::Unsupported(NO_APP_KNOWN.to_owned()))
    }

    fn copy(&self, text: &str) -> Result<(), HostError> {
        // An empty copy would clear the clipboard instead of keeping anything.
        if text.is_empty() {
            return Ok(());
        }
        self.toolkit.set_clipboard(text)
    }

    // No I/O: an open session closes at the release the last paste scheduled.
    fn paste_keys(&self, on: bool) -> Result<(), HostError> {
        {
            let mut switch = self.switch();
            switch.on = on;
            if on {
                // Off→on asks GNOME again.
                switch.sticky = false;
                switch.problem = None;
            }
        }
        if on {
            // Drop any cached connection, so the next paste connects again.
            self.portal.reset();
        }
        Ok(())
    }

    fn paste_keys_switch(&self) -> PasteKeys {
        PasteKeys::Offered {
            problem: self.switch().problem.clone(),
        }
    }

    fn release_keys(&self) -> Result<(), HostError> {
        let mut open = self.session();
        if let Some(session) = open.take()
            && let Err(failure) = self.timed("portal_close", || self.portal.close(&session))
        {
            self.switch().problem = Some(failure.sentence());
        }
        Ok(())
    }

    fn take_input_calls(&self) -> Vec<InputCall> {
        std::mem::take(&mut *self.calls.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn restore_clipboard(&self) -> Result<Restored, HostError> {
        Err(HostError::Unsupported(
            "GNOME only copies, so no paste replaced the clipboard.".to_owned(),
        ))
    }

    fn focus_service(
        &self,
        _service: crate::control::Service,
        _permit: &crate::control::Permit,
    ) -> crate::control::Focus {
        crate::control::Focus::Unsupported
    }

    fn focus_app(&self, _app: &App) -> Result<Target, HostError> {
        Err(HostError::Unsupported(
            "Switching apps is unavailable on GNOME Wayland.".to_owned(),
        ))
    }

    fn open_url(&self, url: &WebUrl) -> Result<(), HostError> {
        self.gio_open(url.as_str())
    }

    fn open_folder(&self, path: &Path) -> Result<(), HostError> {
        self.gio_open(&path.to_string_lossy())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;

    use super::super::command::{CommandError, fakes::FakeRunner};
    use super::portal::{Opened, Session};
    use super::*;
    use crate::hold::{Action, KeyMode, KeyName};

    /// A clipboard that keeps what it is given, or refuses it, and a fixed work area.
    #[derive(Default)]
    struct FakeToolkit {
        clipboard: Mutex<Vec<String>>,
        refuse: Option<HostError>,
    }

    impl Toolkit for FakeToolkit {
        fn set_clipboard(&self, text: &str) -> Result<(), HostError> {
            if let Some(error) = &self.refuse {
                return Err(error.clone());
            }
            self.clipboard.lock().unwrap().push(text.to_owned());
            Ok(())
        }

        fn work_area_top(&self) -> Result<f64, HostError> {
            Ok(32.0)
        }
    }

    /// A portal that records every call and fails the next open, the next key, or the n-th key
    /// when told to; it can also answer without a restore token.
    #[derive(Clone, Default)]
    struct FakePortal {
        calls: std::sync::Arc<Mutex<Vec<String>>>,
        fail_open: std::sync::Arc<Mutex<Option<PortalFailure>>>,
        fail_key: std::sync::Arc<Mutex<Option<PortalFailure>>>,
        fail_key_on: std::sync::Arc<Mutex<Option<(usize, PortalFailure)>>>,
        key_calls: std::sync::Arc<Mutex<usize>>,
        no_token: std::sync::Arc<std::sync::atomic::AtomicBool>,
        opens: std::sync::Arc<Mutex<usize>>,
    }

    impl FakePortal {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }

        fn fail_open(&self, failure: PortalFailure) {
            *self.fail_open.lock().unwrap() = Some(failure);
        }

        fn fail_key(&self, failure: PortalFailure) {
            *self.fail_key.lock().unwrap() = Some(failure);
        }

        /// Fails the n-th key call (1-based), leaving the earlier ones to succeed.
        fn fail_key_on(&self, n: usize, failure: PortalFailure) {
            *self.fail_key_on.lock().unwrap() = Some((n, failure));
        }

        fn without_token(&self) {
            self.no_token
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }

        fn opens(&self) -> usize {
            *self.opens.lock().unwrap()
        }
    }

    impl Portal for FakePortal {
        fn open(&self, restore_token: Option<&str>) -> Result<Opened, PortalFailure> {
            *self.opens.lock().unwrap() += 1;
            self.calls
                .lock()
                .unwrap()
                .push(format!("open:{}", restore_token.unwrap_or("none")));
            if let Some(failure) = self.fail_open.lock().unwrap().take() {
                return Err(failure);
            }
            let opened = self.opens();
            let restore_token = if self.no_token.load(std::sync::atomic::Ordering::Relaxed) {
                None
            } else {
                Some(format!("token-{opened}"))
            };
            Ok(Opened {
                session: Session(
                    format!("/org/freedesktop/portal/desktop/session/thalvi/{opened}")
                        .try_into()
                        .unwrap(),
                ),
                restore_token,
            })
        }

        fn key(
            &self,
            _session: &Session,
            keycode: i32,
            pressed: bool,
        ) -> Result<(), PortalFailure> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("key:{keycode}:{}", u8::from(pressed)));
            *self.key_calls.lock().unwrap() += 1;
            let at = *self.key_calls.lock().unwrap();
            let mut fail_key_on = self.fail_key_on.lock().unwrap();
            if let Some((n, _)) = *fail_key_on
                && n == at
            {
                let (_, failure) = fail_key_on.take().unwrap();
                return Err(failure);
            }
            drop(fail_key_on);
            if let Some(failure) = self.fail_key.lock().unwrap().take() {
                return Err(failure);
            }
            Ok(())
        }

        fn close(&self, _session: &Session) -> Result<(), PortalFailure> {
            self.calls.lock().unwrap().push("close".to_owned());
            Ok(())
        }
    }

    /// A sleeper that records the waits instead of sleeping.
    #[derive(Clone, Default)]
    struct FakeSleep {
        waits: std::sync::Arc<Mutex<Vec<Duration>>>,
    }

    impl Sleeper for FakeSleep {
        fn sleep(&self, duration: Duration) {
            self.waits.lock().unwrap().push(duration);
        }
    }

    type TestGnome = Gnome<FakeRunner, FakeToolkit, FakePortal, FakeSleep>;

    fn host_with(
        toolkit: FakeToolkit,
        reply: impl Fn(&[String], Option<&str>) -> Result<String, CommandError> + Send + Sync + 'static,
    ) -> TestGnome {
        host_with_portal(toolkit, FakePortal::default(), FakeSleep::default(), reply)
    }

    fn host_with_portal(
        toolkit: FakeToolkit,
        portal: FakePortal,
        sleep: FakeSleep,
        reply: impl Fn(&[String], Option<&str>) -> Result<String, CommandError> + Send + Sync + 'static,
    ) -> TestGnome {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_HOST: AtomicU64 = AtomicU64::new(0);
        let token_path = std::env::temp_dir().join(format!(
            "thalvi-gnome-test-token-{}-{}",
            std::process::id(),
            NEXT_HOST.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&token_path);
        Gnome {
            run: FakeRunner::new(reply),
            toolkit,
            portal,
            sleep,
            token_path: Some(token_path),
            switch: Mutex::default(),
            session: Mutex::default(),
            calls: Mutex::default(),
        }
    }

    fn host(
        reply: impl Fn(&[String], Option<&str>) -> Result<String, CommandError> + Send + Sync + 'static,
    ) -> TestGnome {
        host_with(FakeToolkit::default(), reply)
    }

    fn clipboard(host: &TestGnome) -> Vec<String> {
        host.toolkit.clipboard.lock().unwrap().clone()
    }

    fn typed(text: &str) -> PasteText {
        PasteText::new(text).unwrap()
    }

    #[test]
    fn app_styles_are_unavailable_because_gnome_names_no_app() {
        let host = host(|_, _| panic!("app matching must not run a command"));
        assert_eq!(
            host.writing_target(&Target::Clipboard),
            Err(AppMatchLimit::Gnome)
        );
        assert_eq!(host.recent_app(), Err(AppMatchLimit::Gnome));
        assert_eq!(
            AppMatchLimit::Gnome.reason(),
            "GNOME doesn't say which app you're in, so app styles don't apply here."
        );
    }

    #[test]
    fn the_overlay_hangs_below_the_top_panel() {
        let host = host(|_, _| Ok(String::new()));
        assert_eq!(host.overlay_top(), Ok(32.0));
    }

    mod copies;

    #[test]
    fn switching_apps_is_refused_in_plain_words_and_starts_nothing() {
        let host = host(|_, _| Ok(String::new()));
        let app = App {
            classes: vec!["Code".to_owned()],
            executables: Vec::new(),
            shortcut: None,
            references: None,
        };
        assert_eq!(
            host.focus_app(&app),
            Err(HostError::Unsupported(
                "Switching apps is unavailable on GNOME Wayland.".to_owned()
            ))
        );
        assert_eq!(host.run.commands(), Vec::<String>::new());
    }

    #[test]
    fn links_and_folders_open_through_gio() {
        let host_ok = host(|_, _| Ok(String::new()));
        host_ok
            .open_url(&WebUrl::parse("https://github.com/NotPellew/Thalvi").unwrap())
            .unwrap();
        host_ok
            .open_folder(&PathBuf::from("/home/me/My Notes"))
            .unwrap();
        assert_eq!(
            host_ok.run.commands(),
            [
                "gio open https://github.com/NotPellew/Thalvi",
                "gio open /home/me/My Notes"
            ]
        );
    }

    #[test]
    fn the_hold_key_is_no_failure_on_gnome_but_says_why_it_does_nothing() {
        let source = Gnome::watch_hold_keys(
            &[KeyBind::new(
                Action::Dictate,
                KeyMode::Hold,
                KeyName::alt_z(),
            )],
            |_, _| {},
            drop,
        );
        assert!(matches!(source, Ok(HoldSource::Unavailable(reason)) if reason.contains("let go")));
    }

    #[test]
    fn the_control_key_is_refused_on_gnome_with_a_reason_the_setting_shows() {
        let source = Gnome::control_key();
        assert!(matches!(source, HoldSource::Unavailable(reason) if reason.contains("GNOME")));
    }

    #[test]
    fn with_the_switch_off_no_key_is_pressed_and_no_portal_session_is_opened() {
        // High risk: #104 - a regression here would quietly type into arbitrary windows.
        let portal = FakePortal::default();
        let host = host_with_portal(
            FakeToolkit::default(),
            portal.clone(),
            FakeSleep::default(),
            |_, _| Ok(String::new()),
        );
        assert_eq!(host.paste_keys(false), Ok(()));
        assert_eq!(host.capture_target(), Ok(Target::Clipboard));
        assert!(host.copies_only());
        assert_eq!(
            host.deliver(&Target::Clipboard, &typed("hi"), false),
            Ok(Delivered::OnClipboard)
        );
        assert_eq!(
            host.deliver(&Target::Clipboard, &typed("hi"), true),
            Ok(Delivered::OnClipboard)
        );
        assert_eq!(
            portal.calls(),
            Vec::<String>::new(),
            "the fake portal records zero calls"
        );
        assert_eq!(host.take_input_calls(), Vec::<InputCall>::new());
        assert_eq!(
            host.paste_keys_switch(),
            PasteKeys::Offered { problem: None }
        );
    }

    #[test]
    fn with_the_switch_on_a_paste_sets_the_clipboard_then_sends_exactly_ctrl_v_and_reuses_the_session()
     {
        let portal = FakePortal::default();
        let host = host_with_portal(
            FakeToolkit::default(),
            portal.clone(),
            FakeSleep::default(),
            |_, _| Ok(String::new()),
        );
        host.paste_keys(true).unwrap();
        assert_eq!(host.capture_target(), Ok(Target::FocusedWindow));
        assert_eq!(Target::FocusedWindow.to_string(), "the focused window");
        assert!(!host.copies_only());
        let target = host.capture_target().unwrap();
        assert_eq!(
            host.deliver(&target, &typed("hi"), false),
            Ok(Delivered::InWindow)
        );
        assert_eq!(clipboard(&host), ["hi"]);
        assert_eq!(
            portal.calls(),
            ["open:none", "key:29:1", "key:47:1", "key:47:0", "key:29:0"]
        );
        // A second dictation within the session reuses it: one CreateSession in all.
        assert_eq!(
            host.deliver(&target, &typed("again"), false),
            Ok(Delivered::InWindow)
        );
        assert_eq!(portal.opens(), 1);
        assert_eq!(
            portal.calls(),
            [
                "open:none",
                "key:29:1",
                "key:47:1",
                "key:47:0",
                "key:29:0",
                "key:29:1",
                "key:47:1",
                "key:47:0",
                "key:29:0",
            ]
        );
        let calls = host.take_input_calls();
        assert!(
            calls
                .iter()
                .any(|call| call.name == "portal_start" && call.outcome == "ok")
        );
        assert_eq!(
            calls
                .iter()
                .filter(|call| call.name == "portal_keys")
                .count(),
            8
        );
        assert!(
            calls
                .iter()
                .all(|call| call.latency <= Duration::from_secs(60))
        );
        assert_eq!(host.take_input_calls(), Vec::<InputCall>::new(), "drained");
        assert_eq!(
            host.paste_keys_switch(),
            PasteKeys::Offered { problem: None }
        );
    }

    #[test]
    fn a_submit_waits_250_ms_between_ctrl_v_and_enter() {
        let portal = FakePortal::default();
        let sleep = FakeSleep::default();
        let host = host_with_portal(
            FakeToolkit::default(),
            portal.clone(),
            sleep.clone(),
            |_, _| Ok(String::new()),
        );
        host.paste_keys(true).unwrap();
        let target = host.capture_target().unwrap();
        assert_eq!(
            host.deliver(&target, &typed("run it"), true),
            Ok(Delivered::InWindow)
        );
        assert_eq!(
            portal.calls(),
            [
                "open:none",
                "key:29:1",
                "key:47:1",
                "key:47:0",
                "key:29:0",
                "key:28:1",
                "key:28:0",
            ]
        );
        assert_eq!(*sleep.waits.lock().unwrap(), [ENTER_WAIT]);
        assert_eq!(clipboard(&host), ["run it"]);
    }

    #[test]
    fn release_keys_closes_the_session_and_the_next_paste_restores_it_from_the_saved_token() {
        let portal = FakePortal::default();
        let host = host_with_portal(
            FakeToolkit::default(),
            portal.clone(),
            FakeSleep::default(),
            |_, _| Ok(String::new()),
        );
        host.paste_keys(true).unwrap();
        let target = host.capture_target().unwrap();
        host.deliver(&target, &typed("hi"), false).unwrap();
        assert_eq!(host.release_keys(), Ok(()));
        assert_eq!(portal.calls().last().map(String::as_str), Some("close"));
        assert!(
            host.take_input_calls()
                .iter()
                .any(|call| call.name == "portal_close" && call.outcome == "ok")
        );
        // The next paste restores from the saved token: no new permission request.
        assert_eq!(
            host.deliver(&target, &typed("again"), false),
            Ok(Delivered::InWindow)
        );
        assert_eq!(
            portal.calls(),
            [
                "open:none",
                "key:29:1",
                "key:47:1",
                "key:47:0",
                "key:29:0",
                "close",
                "open:token-1",
                "key:29:1",
                "key:47:1",
                "key:47:0",
                "key:29:0",
            ]
        );
        assert_eq!(portal.opens(), 2);
        // Each new restore token replaces the stored one.
        assert_eq!(
            std::fs::read_to_string(host.token_path.as_ref().unwrap())
                .ok()
                .as_deref(),
            Some("token-2")
        );
    }

    #[test]
    fn refused_revoked_missing_and_other_portal_failures_copy_nothing_and_say_why() {
        let cases: [(&str, PortalFailure, bool, &str); 4] = [
            (
                "refused",
                PortalFailure::Refused,
                true,
                "GNOME refused Thalvi's request to press keys.",
            ),
            (
                "missing portal",
                PortalFailure::Missing,
                true,
                "The desktop's remote-control portal is missing or too old, so Thalvi cannot press keys through it.",
            ),
            (
                "revoked",
                PortalFailure::Closed,
                false,
                "GNOME ended Thalvi's remote-control session.",
            ),
            (
                "generic error",
                PortalFailure::Other("The desktop portal failed: boom.".to_owned()),
                false,
                "The desktop portal failed: boom.",
            ),
        ];
        for (label, failure, sticky, sentence) in cases {
            let portal = FakePortal::default();
            let host = host_with_portal(
                FakeToolkit::default(),
                portal.clone(),
                FakeSleep::default(),
                |_, _| Ok(String::new()),
            );
            host.paste_keys(true).unwrap();
            let target = host.capture_target().unwrap();
            match &failure {
                PortalFailure::Closed => portal.fail_key(failure.clone()),
                other => portal.fail_open(other.clone()),
            }
            assert_eq!(
                host.deliver(&target, &typed("keep me"), false),
                Err(HostError::NothingTyped(sentence.to_owned())),
                "{label}"
            );
            assert_eq!(
                clipboard(&host),
                ["keep me"],
                "{label}: the text was set first"
            );
            assert_eq!(
                host.paste_keys_switch(),
                PasteKeys::Offered {
                    problem: Some(sentence.to_owned())
                },
                "{label}"
            );
            if sticky {
                assert_eq!(
                    host.capture_target(),
                    Ok(Target::Clipboard),
                    "{label}: sticky"
                );
                assert!(host.copies_only(), "{label}");
                // Turning the switch on again clears the refusal and asks GNOME again.
                host.paste_keys(true).unwrap();
                assert_eq!(host.capture_target(), Ok(Target::FocusedWindow), "{label}");
                assert_eq!(
                    host.paste_keys_switch(),
                    PasteKeys::Offered { problem: None },
                    "{label}"
                );
            } else {
                assert_eq!(
                    host.capture_target(),
                    Ok(Target::FocusedWindow),
                    "{label}: not sticky"
                );
                // The session was dropped, so the next paste reopens it.
                if matches!(failure, PortalFailure::Closed) {
                    assert_eq!(
                        host.deliver(&target, &typed("again"), false),
                        Ok(Delivered::InWindow),
                        "{label}: the next paste reopens"
                    );
                    assert_eq!(portal.opens(), 2, "{label}");
                }
            }
        }
    }

    #[test]
    fn a_key_failure_after_ctrl_went_down_releases_ctrl_and_reports_maybe_partial() {
        let portal = FakePortal::default();
        let host = host_with_portal(
            FakeToolkit::default(),
            portal.clone(),
            FakeSleep::default(),
            |_, _| Ok(String::new()),
        );
        host.paste_keys(true).unwrap();
        let target = host.capture_target().unwrap();
        let boom = PortalFailure::Other("The desktop portal failed: boom.".to_owned());
        // The second key (V down) fails, after Ctrl went down.
        portal.fail_key_on(2, boom.clone());
        assert_eq!(
            host.deliver(&target, &typed("hi"), false),
            Err(HostError::MaybePartial(boom.sentence())),
            "a key went out, so it is not known whether the paste landed"
        );
        assert_eq!(
            portal.calls(),
            ["open:none", "key:29:1", "key:47:1", "key:29:0"],
            "Ctrl is released after the failure"
        );
        assert_eq!(
            host.paste_keys_switch(),
            PasteKeys::Offered {
                problem: Some(boom.sentence())
            }
        );
        assert_eq!(
            host.capture_target(),
            Ok(Target::FocusedWindow),
            "a generic error is not sticky"
        );
    }

    #[test]
    fn a_restore_that_returns_no_new_token_keeps_the_stored_one() {
        let portal = FakePortal::default();
        let host = host_with_portal(
            FakeToolkit::default(),
            portal.clone(),
            FakeSleep::default(),
            |_, _| Ok(String::new()),
        );
        host.paste_keys(true).unwrap();
        let target = host.capture_target().unwrap();
        host.deliver(&target, &typed("hi"), false).unwrap();
        assert_eq!(
            std::fs::read_to_string(host.token_path.as_ref().unwrap())
                .ok()
                .as_deref(),
            Some("token-1")
        );
        host.release_keys().unwrap();
        // The next grant is not persisted: no restore_token in the answer.
        portal.without_token();
        assert_eq!(
            host.deliver(&target, &typed("again"), false),
            Ok(Delivered::InWindow)
        );
        assert_eq!(
            portal
                .calls()
                .iter()
                .filter(|call| call.starts_with("open:"))
                .collect::<Vec<_>>(),
            ["open:none", "open:token-1"],
            "the restore still passes the stored token"
        );
        assert_eq!(
            std::fs::read_to_string(host.token_path.as_ref().unwrap())
                .ok()
                .as_deref(),
            Some("token-1"),
            "an absent restore_token leaves the stored token unchanged"
        );
    }

    /// A host whose portal connects through `connect`, so a test can count the connections.
    fn lazy_host(
        connect: fn() -> Result<std::sync::Arc<dyn Portal>, PortalFailure>,
    ) -> Gnome<FakeRunner, FakeToolkit, LazyPortal, FakeSleep> {
        Gnome {
            run: FakeRunner::new(|_, _| Ok(String::new())),
            toolkit: FakeToolkit::default(),
            portal: LazyPortal::new(connect),
            sleep: FakeSleep::default(),
            token_path: None,
            switch: Mutex::default(),
            session: Mutex::default(),
            calls: Mutex::default(),
        }
    }

    /// A portal whose `open` waits, like a permission dialog nobody has answered yet.
    struct DialogPortal {
        opened: Mutex<std::sync::mpsc::Sender<()>>,
        answer: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl Portal for DialogPortal {
        fn open(&self, _restore_token: Option<&str>) -> Result<portal::Opened, PortalFailure> {
            self.opened.lock().unwrap().send(()).unwrap();
            self.answer.lock().unwrap().recv().unwrap();
            Err(PortalFailure::Refused)
        }

        fn key(
            &self,
            _session: &Session,
            _keycode: i32,
            _pressed: bool,
        ) -> Result<(), PortalFailure> {
            Ok(())
        }

        fn close(&self, _session: &Session) -> Result<(), PortalFailure> {
            Ok(())
        }
    }

    #[test]
    fn the_switch_answers_at_once_while_a_permission_dialog_waits() {
        // The runner reads `copies_only` at each wake and sets the switch on its own thread, and
        // Settings reads the row; none may wait out a dialog that can stay open for a minute.
        use std::sync::mpsc::channel;
        let (opened, dialog_shown) = channel();
        let (answer, answered) = channel();
        let host = std::sync::Arc::new(Gnome {
            run: FakeRunner::new(|_, _| Ok(String::new())),
            toolkit: FakeToolkit::default(),
            portal: DialogPortal {
                opened: Mutex::new(opened),
                answer: Mutex::new(answered),
            },
            sleep: FakeSleep::default(),
            token_path: None,
            switch: Mutex::default(),
            session: Mutex::default(),
            calls: Mutex::default(),
        });
        host.paste_keys(true).unwrap();
        let pasting = std::sync::Arc::clone(&host);
        let paste = std::thread::spawn(move || {
            pasting.deliver(&Target::FocusedWindow, &typed("hi"), false)
        });
        dialog_shown.recv_timeout(Duration::from_secs(5)).unwrap();
        let (done, read) = channel();
        let reading = std::sync::Arc::clone(&host);
        std::thread::spawn(move || {
            let copies = reading.copies_only();
            let switch = reading.paste_keys_switch();
            let set = reading.paste_keys(false);
            done.send((copies, switch, set)).unwrap();
        });
        assert_eq!(
            read.recv_timeout(Duration::from_secs(5)),
            Ok((false, PasteKeys::Offered { problem: None }, Ok(()))),
            "the switch waited for the dialog"
        );
        answer.send(()).unwrap();
        assert_eq!(
            paste.join().unwrap(),
            Err(HostError::NothingTyped(
                "GNOME refused Thalvi's request to press keys.".to_owned()
            ))
        );
    }

    #[test]
    fn the_portal_is_connected_lazily_only_when_a_paste_needs_it() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        static CONNECTS: AtomicUsize = AtomicUsize::new(0);
        fn counting() -> Result<std::sync::Arc<dyn Portal>, PortalFailure> {
            CONNECTS.fetch_add(1, AtomicOrdering::SeqCst);
            Ok(std::sync::Arc::new(FakePortal::default()))
        }
        let host = lazy_host(counting);
        // Switch off: the clipboard target, the switch and a release touch no portal.
        assert_eq!(host.paste_keys(false), Ok(()));
        assert_eq!(host.capture_target(), Ok(Target::Clipboard));
        assert_eq!(
            host.deliver(&Target::Clipboard, &typed("hi"), false),
            Ok(Delivered::OnClipboard)
        );
        assert_eq!(host.release_keys(), Ok(()));
        assert_eq!(
            CONNECTS.load(AtomicOrdering::SeqCst),
            0,
            "no connect while the switch is off"
        );
        // The first window paste connects; the next reuses the one connection.
        host.paste_keys(true).unwrap();
        let target = host.capture_target().unwrap();
        assert_eq!(
            host.deliver(&target, &typed("hi"), false),
            Ok(Delivered::InWindow)
        );
        assert_eq!(CONNECTS.load(AtomicOrdering::SeqCst), 1);
        assert_eq!(
            host.deliver(&target, &typed("again"), false),
            Ok(Delivered::InWindow)
        );
        assert_eq!(
            CONNECTS.load(AtomicOrdering::SeqCst),
            1,
            "one connection is kept alive"
        );
    }

    #[test]
    fn a_failed_connect_is_a_sticky_missing_portal_until_the_switch_is_turned_on_again() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        static CONNECTS: AtomicUsize = AtomicUsize::new(0);
        fn broken() -> Result<std::sync::Arc<dyn Portal>, PortalFailure> {
            CONNECTS.fetch_add(1, AtomicOrdering::SeqCst);
            Err(PortalFailure::Missing)
        }
        let host = lazy_host(broken);
        host.paste_keys(true).unwrap();
        let target = host.capture_target().unwrap();
        let missing = PortalFailure::Missing.sentence();
        assert_eq!(
            host.deliver(&target, &typed("hi"), false),
            Err(HostError::NothingTyped(missing.clone()))
        );
        assert_eq!(
            host.paste_keys_switch(),
            PasteKeys::Offered {
                problem: Some(missing.clone())
            }
        );
        assert_eq!(
            host.capture_target(),
            Ok(Target::Clipboard),
            "missing is sticky"
        );
        assert_eq!(
            CONNECTS.load(AtomicOrdering::SeqCst),
            1,
            "the failed connect is not retried while sticky"
        );
        // Turning the switch on again asks GNOME again: a second connect.
        host.paste_keys(true).unwrap();
        assert_eq!(host.capture_target(), Ok(Target::FocusedWindow));
        assert_eq!(
            host.deliver(&target, &typed("hi"), false),
            Err(HostError::NothingTyped(missing))
        );
        assert_eq!(
            CONNECTS.load(AtomicOrdering::SeqCst),
            2,
            "the switch toggle connects again"
        );
    }

    #[test]
    fn a_portal_that_answers_later_is_connected_after_the_switch_is_toggled() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        static CONNECTS: AtomicUsize = AtomicUsize::new(0);
        fn flaky() -> Result<std::sync::Arc<dyn Portal>, PortalFailure> {
            let n = CONNECTS.fetch_add(1, AtomicOrdering::SeqCst);
            if n == 0 {
                // The portal is not ready at the first paste.
                Err(PortalFailure::Missing)
            } else {
                Ok(std::sync::Arc::new(FakePortal::default()))
            }
        }
        let host = lazy_host(flaky);
        host.paste_keys(true).unwrap();
        let target = host.capture_target().unwrap();
        let missing = PortalFailure::Missing.sentence();
        assert_eq!(
            host.deliver(&target, &typed("hi"), false),
            Err(HostError::NothingTyped(missing.clone()))
        );
        assert_eq!(CONNECTS.load(AtomicOrdering::SeqCst), 1);
        assert_eq!(
            host.capture_target(),
            Ok(Target::Clipboard),
            "missing is sticky"
        );
        // Turning the switch off and on connects again; the portal answers now.
        host.paste_keys(false).unwrap();
        host.paste_keys(true).unwrap();
        assert_eq!(host.capture_target(), Ok(Target::FocusedWindow));
        assert_eq!(
            host.deliver(&target, &typed("hi"), false),
            Ok(Delivered::InWindow)
        );
        assert_eq!(
            CONNECTS.load(AtomicOrdering::SeqCst),
            2,
            "the toggle reconnects and the portal answers"
        );
        assert_eq!(
            host.paste_keys_switch(),
            PasteKeys::Offered { problem: None }
        );
    }
}
