//! The Linux desktop host: picks Hyprland or GNOME Wayland at startup and forwards every call to it.

mod announce;
mod helper;
mod hyprland;
mod keyring;
mod layer;
mod lock;
mod place;
mod xwayland;

use std::fmt;
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub use super::gnome::APP_ID;
use super::gnome::{Gnome, Target as GnomeTarget};
use super::hyprland::{Hyprland, Window};
use super::{
    App, AppMatchLimit, AudioDelivery, CopyKind, Delivered, HoldReport, HoldSource, Host,
    HostError, InputCall, KeyReport, KeyRequest, Linking, OverlayEvent, OverlayFrame, PasteKeys,
    PasteText, Reference, RequestServer, Restored, WebUrl, WindowApp, channel,
};
use crate::hold::{HoldChange, KeyBind, KeyName, ListKey};
use crate::learn::{FieldLimit, FieldProbe};
pub use announce::status_announcer;
pub(crate) use helper::{memory_held, return_freed_memory, spawn_helper};

/// The desktop session Thalvi runs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Session {
    Hyprland,
    Gnome,
}

impl Session {
    /// # Errors
    /// [`HostError::Unsupported`] naming this desktop unless it is Hyprland or GNOME Wayland.
    pub fn detect() -> Result<Self, HostError> {
        let var = |name| std::env::var(name).ok();
        Self::of(
            var("HYPRLAND_INSTANCE_SIGNATURE").as_deref(),
            var("XDG_CURRENT_DESKTOP").as_deref(),
            var("XDG_SESSION_TYPE").as_deref(),
        )
    }

    fn of(
        signature: Option<&str>,
        desktop: Option<&str>,
        session_type: Option<&str>,
    ) -> Result<Self, HostError> {
        if present(signature).is_some() {
            return Ok(Self::Hyprland);
        }
        let name = present(desktop).unwrap_or("unknown");
        if name.contains("GNOME") {
            match present(session_type) {
                Some("wayland") => return Ok(Self::Gnome),
                // A GNOME session that is not Wayland must not read as supported.
                Some(other) => {
                    return Err(unsupported(&format!("{name} ({other})")));
                }
                None => {}
            }
        }
        Err(unsupported(name))
    }
}

fn present(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !value.is_empty())
}

fn unsupported(desktop: &str) -> HostError {
    HostError::Unsupported(format!(
        "Thalvi supports Hyprland, GNOME and Windows; this desktop is {desktop}."
    ))
}

/// The Linux desktop Thalvi runs on.
pub enum Desktop {
    Hyprland(Hyprland),
    Gnome(Gnome),
}

/// What a capture is bound to: the window on Hyprland, GNOME's clipboard or focused window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Window(Window),
    Gnome(GnomeTarget),
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Window(window) => window.fmt(f),
            Self::Gnome(target) => target.fmt(f),
        }
    }
}

/// Where Thalvi cannot use `XWayland` on GNOME, and so cannot open a window.
fn no_xwayland() -> HostError {
    HostError::Unsupported(
        "Thalvi opens its windows through XWayland on GNOME and could not reach it. Install XWayland (on Ubuntu, the xwayland package) and log in again, then start Thalvi."
            .to_owned(),
    )
}

/// `GDK_BACKEND` overrides the allowed backends, so one that leaves out X11 is named instead.
fn backend_excludes_x11(backend: &str) -> HostError {
    HostError::Unsupported(format!(
        "GDK_BACKEND={backend} keeps Thalvi off XWayland, which it needs on GNOME so its windows never take focus. Unset GDK_BACKEND for Thalvi, then start it."
    ))
}

/// On GNOME, GTK runs on the X11 backend, since Mutter hands a Wayland window focus when it
/// appears and takes no placement from it; `init` then proves `XWayland` answers.
fn prepare_toolkit_for(
    session: Option<Session>,
    backend: Option<&str>,
    allow_backends: impl FnOnce(&str),
    init: impl FnOnce() -> bool,
) -> Result<(), HostError> {
    match session {
        Some(Session::Gnome) => {
            if let Some(backend) = backend.filter(|backend| {
                !backend.is_empty() && !backend.split(',').any(|b| matches!(b.trim(), "x11" | "*"))
            }) {
                return Err(backend_excludes_x11(backend));
            }
            allow_backends("x11");
            init().then_some(()).ok_or_else(no_xwayland)
        }
        Some(Session::Hyprland) | None => Ok(()),
    }
}

impl Desktop {
    /// Whether two spellings of a file name that differ only in case name the same file.
    pub const FILE_NAMES_IGNORE_CASE: bool = false;

    /// Chooses GTK's windowing backend for this desktop. Call before anything starts GTK,
    /// including [`Self::show_error`]; a desktop Thalvi does not support is reported by
    /// [`Self::detect`] instead.
    ///
    /// # Errors
    /// [`HostError::Unsupported`] when GNOME's `XWayland` cannot be reached.
    pub fn prepare_toolkit() -> Result<(), HostError> {
        prepare_toolkit_for(
            Session::detect().ok(),
            std::env::var("GDK_BACKEND").ok().as_deref(),
            gtk::gdk::set_allowed_backends,
            || gtk::init().is_ok(),
        )
    }

    /// Where the status overlay's surface goes. Call on the toolkit's thread.
    ///
    /// # Errors
    /// Why GNOME did not say where its top panel ends.
    pub fn overlay_plan(&self) -> Result<OverlayPlan, HostError> {
        match self {
            // The compositor keeps a layer surface clear of the bars.
            Self::Hyprland(_) => Ok(OverlayPlan::Layer),
            Self::Gnome(host) => Ok(OverlayPlan::Xwayland {
                top: host.overlay_top()?,
            }),
        }
    }

    /// # Errors
    /// [`HostError::Unsupported`] naming this desktop unless it is Hyprland or GNOME Wayland.
    pub fn detect() -> Result<Self, HostError> {
        Ok(match Session::detect()? {
            Session::Hyprland => Self::Hyprland(Hyprland::system()),
            Session::Gnome => Self::Gnome(Gnome::system()),
        })
    }

    /// Answers each request on a socket in the user's private runtime folder with `handler(line)`
    /// until the guard is dropped. Only the user's own programs are answered.
    ///
    /// # Errors
    /// [`HostError::Unsupported`] when no private folder is available or another app answers.
    pub fn serve_requests(
        handler: impl Fn(&str) -> String + Send + Sync + 'static,
    ) -> Result<RequestServer, HostError> {
        channel::serve(handler)
    }

    /// [`Self::serve_requests`] on a socket in `dir`, which only the user may open.
    ///
    /// # Errors
    /// As [`Self::serve_requests`], and when `dir` is open to other users.
    #[doc(hidden)]
    pub fn serve_requests_in(
        dir: &Path,
        handler: impl Fn(&str) -> String + Send + Sync + 'static,
    ) -> Result<RequestServer, HostError> {
        channel::serve_at(dir, handler)
    }

    /// [`Self::send_request`] to the socket in `dir`.
    ///
    /// # Errors
    /// As [`Self::send_request`].
    #[doc(hidden)]
    pub fn send_request_in(
        dir: &Path,
        request: &str,
        timeout: Duration,
    ) -> Result<Option<String>, HostError> {
        channel::ask_at(dir, request, timeout)
    }

    /// The keys a config without hold keys gets on this desktop: the dictate key, then the audio key.
    /// GNOME suggests Hyprland's keys to the user.
    #[must_use]
    pub fn default_hold_keys() -> (KeyName, KeyName) {
        Hyprland::default_hold_keys()
    }
    /// The shortcut used when Desktop control is enabled without an override.
    #[must_use]
    pub fn default_control_key() -> KeyName {
        KeyName::f11()
    }

    /// Refuses the keys this desktop can never bind, without binding anything; a key that is
    /// merely taken is found only when the keys are watched.
    ///
    /// # Errors
    /// [`HostError::Unsupported`] saying why a key cannot be used.
    pub fn check_hold_keys(keys: &[KeyBind]) -> Result<(), HostError> {
        match Session::detect() {
            Ok(Session::Hyprland) => Hyprland::check_hold_keys(keys),
            Ok(Session::Gnome) | Err(_) => Ok(()),
        }
    }

    /// Reports the hold keys as the desktop allows: through binds Thalvi adds to Hyprland, or the
    /// shortcuts GNOME's user granted. `on_enter` hears each press of Enter that reaches an app. What
    /// is found after this returns goes to `on_report`.
    ///
    /// # Errors
    /// [`HostError::Unsupported`] when this desktop cannot detect a key's release, or is none
    /// Thalvi supports.
    pub fn watch_hold_keys(
        keys: &[KeyBind],
        request: KeyRequest,
        on_change: impl Fn(usize, HoldChange) + Send + 'static,
        on_list_key: impl Fn(ListKey) + Send + 'static,
        on_enter: impl Fn() + Send + 'static,
        on_report: impl Fn(KeyReport) + Send + Sync + 'static,
    ) -> Result<HoldSource, HostError> {
        match Session::detect()? {
            Session::Hyprland => {
                Hyprland::watch_hold_keys(keys, on_change, on_list_key, on_enter, move |report| {
                    on_report(KeyReport::Hold(report));
                })
            }
            Session::Gnome => Gnome::watch_hold_keys(keys, request, on_change, on_report),
        }
    }

    /// Reports each press of the Control key `key` to `on_press` until the returned watch is
    /// dropped. On Hyprland the bind invokes the running program's `control-toggle` command,
    /// which reports the press to the running app. GNOME returns [`HoldSource::Unavailable`].
    ///
    /// # Errors
    /// As for [`Self::watch_hold_keys`].
    pub fn watch_control_key(
        key: &KeyName,
        on_press: impl Fn() + Send + Sync + 'static,
        on_problem: impl Fn(HoldReport) + Send + Sync + 'static,
    ) -> Result<HoldSource, HostError> {
        match Session::detect()? {
            Session::Hyprland => Hyprland::watch_control_key(key, on_press, on_problem),
            Session::Gnome => Ok(Gnome::control_key()),
        }
    }

    /// Calls `on_change` with whether the screen is locked at each lock and unlock, and at once
    /// when it is locked already. Blocks until the desktop stops reporting it, or returns at once
    /// where it never does.
    pub fn watch_screen_lock(on_change: &Rc<dyn Fn(bool)>) -> HostError {
        match Session::detect() {
            Ok(Session::Hyprland) => lock::hyprland(&**on_change),
            Ok(Session::Gnome) => lock::gnome(&**on_change),
            Err(error) => error,
        }
    }

    /// The running app's reply to `request`, waiting up to `timeout` for each step; `None` when no
    /// app answers.
    ///
    /// # Errors
    /// [`HostError::Unsupported`] when the answer could not be asked or read.
    pub fn send_request(request: &str, timeout: Duration) -> Result<Option<String>, HostError> {
        channel::ask(request, timeout)
    }

    /// Whether a command's output goes anywhere. A Linux process always has its terminal.
    pub fn attach_terminal() -> bool {
        true
    }

    /// Keeps a terminal ending this process on Ctrl+C. A Linux shell waits for it and leaves that alone.
    pub fn keep_terminal() {}

    /// Shows `message` in an error box titled `title` and waits until it is closed. Needs no
    /// detected desktop, so a failure to detect one can be shown. Does nothing without a display.
    pub fn show_error(title: &str, message: &str) {
        use gtk::prelude::Cast;

        if gtk::init().is_err() {
            return;
        }
        let dialog = gtk::MessageDialog::new(
            None::<&gtk::Window>,
            gtk::DialogFlags::MODAL,
            gtk::MessageType::Error,
            gtk::ButtonsType::Ok,
            message,
        );
        gtk::prelude::GtkWindowExt::set_title(&dialog, title);
        // So the user can copy the message, such as a path, out of the box.
        if let Ok(area) =
            gtk::prelude::MessageDialogExt::message_area(&dialog).downcast::<gtk::Container>()
        {
            for child in gtk::prelude::ContainerExt::children(&area) {
                if let Ok(label) = child.downcast::<gtk::Label>() {
                    gtk::prelude::LabelExt::set_selectable(&label, true);
                }
            }
        }
        gtk::prelude::DialogExt::run(&dialog);
    }
}

/// Whether a process with `pid` is running now.
pub fn pid_running(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// A target from the other desktop, which the app never hands to this one.
fn foreign() -> HostError {
    HostError::NothingTyped("The target belongs to another desktop. Nothing was pasted.".to_owned())
}

impl Host for Desktop {
    type Target = Target;

    fn overlay_takes_clicks(&self) -> bool {
        match self {
            Self::Hyprland(host) => host.overlay_takes_clicks(),
            Self::Gnome(host) => host.overlay_takes_clicks(),
        }
    }

    fn copies_only(&self) -> bool {
        match self {
            Self::Hyprland(host) => host.copies_only(),
            Self::Gnome(host) => host.copies_only(),
        }
    }

    fn is_terminal(&self, target: &Target) -> bool {
        match (self, target) {
            (Self::Hyprland(host), Target::Window(window)) => host.is_terminal(window),
            (Self::Gnome(host), Target::Gnome(gnome)) => host.is_terminal(gnome),
            _ => false,
        }
    }

    fn watch_field(&self, target: &Target) -> Result<Box<dyn FieldProbe>, FieldLimit> {
        match (self, target) {
            (Self::Hyprland(host), Target::Window(window)) => host.watch_field(window),
            _ => Err(FieldLimit::Desktop(
                "Learning from corrections isn't available on this desktop yet.",
            )),
        }
    }

    fn learn_fields(&self, on: bool) -> Result<(), FieldLimit> {
        match self {
            Self::Hyprland(host) => host.learn_fields(on),
            Self::Gnome(_) => Err(FieldLimit::Desktop(
                "Learning from corrections isn't available on this desktop yet.",
            )),
        }
    }

    fn writing_target(&self, target: &Target) -> Result<WindowApp, AppMatchLimit> {
        match (self, target) {
            (Self::Hyprland(host), Target::Window(window)) => host.writing_target(window),
            (Self::Gnome(host), Target::Gnome(gnome)) => host.writing_target(gnome),
            _ => Err(AppMatchLimit::Gnome),
        }
    }

    fn recent_app(&self) -> Result<Option<WindowApp>, AppMatchLimit> {
        match self {
            Self::Hyprland(host) => host.recent_app(),
            Self::Gnome(host) => host.recent_app(),
        }
    }

    fn capture_target(&self) -> Result<Target, HostError> {
        match self {
            Self::Hyprland(host) => host.capture_target().map(Target::Window),
            Self::Gnome(host) => host.capture_target().map(Target::Gnome),
        }
    }

    fn deliver(
        &self,
        target: &Target,
        text: &PasteText,
        enter: bool,
    ) -> Result<Delivered, HostError> {
        match (self, target) {
            (Self::Hyprland(host), Target::Window(window)) => host.deliver(window, text, enter),
            (Self::Gnome(host), Target::Gnome(gnome)) => host.deliver(gnome, text, enter),
            _ => Err(foreign()),
        }
    }

    fn link_reference(
        &self,
        target: &Target,
        reference: Reference,
        locked: &dyn Fn() -> bool,
    ) -> Result<Linking, HostError> {
        match (self, target) {
            (Self::Hyprland(host), Target::Window(window)) => {
                host.link_reference(window, reference, locked)
            }
            (Self::Gnome(host), Target::Gnome(gnome)) => {
                host.link_reference(gnome, reference, locked)
            }
            _ => Err(foreign()),
        }
    }

    fn audio_target(&self) -> Result<Option<Target>, HostError> {
        match self {
            Self::Hyprland(host) => host.audio_target().map(|t| t.map(Target::Window)),
            Self::Gnome(host) => host.audio_target().map(|t| t.map(Target::Gnome)),
        }
    }

    fn copy_audio(&self, path: &Path, into: Option<&Target>) -> Result<AudioDelivery, HostError> {
        match (self, into) {
            (Self::Hyprland(host), Some(Target::Window(window))) => {
                host.copy_audio(path, Some(window))
            }
            (Self::Hyprland(host), _) => host.copy_audio(path, None),
            (Self::Gnome(host), _) => host.copy_audio(path, None),
        }
    }

    fn copy(&self, text: &str, kind: CopyKind) -> Result<(), HostError> {
        match self {
            Self::Hyprland(host) => host.copy(text, kind),
            Self::Gnome(host) => host.copy(text, kind),
        }
    }

    fn paste_keys(&self, on: bool) -> Result<(), HostError> {
        match self {
            Self::Hyprland(host) => host.paste_keys(on),
            Self::Gnome(host) => host.paste_keys(on),
        }
    }

    fn list_keys(&self, on: bool) -> Result<(), HostError> {
        match self {
            Self::Hyprland(host) => host.list_keys(on),
            Self::Gnome(host) => host.list_keys(on),
        }
    }

    fn paste_keys_switch(&self) -> PasteKeys {
        match self {
            Self::Hyprland(host) => host.paste_keys_switch(),
            Self::Gnome(host) => host.paste_keys_switch(),
        }
    }

    fn release_keys(&self) -> Result<(), HostError> {
        match self {
            Self::Hyprland(host) => host.release_keys(),
            Self::Gnome(host) => host.release_keys(),
        }
    }

    fn take_input_calls(&self) -> Vec<InputCall> {
        match self {
            Self::Hyprland(host) => host.take_input_calls(),
            Self::Gnome(host) => host.take_input_calls(),
        }
    }

    fn restore_clipboard(&self) -> Result<Restored, HostError> {
        match self {
            Self::Hyprland(host) => host.restore_clipboard(),
            Self::Gnome(host) => host.restore_clipboard(),
        }
    }

    fn focus_service(
        &self,
        _service: crate::control::Service,
        _permit: &crate::control::Permit,
    ) -> crate::control::Focus {
        crate::control::Focus::Unsupported
    }

    fn focus_app(&self, app: &App) -> Result<Target, HostError> {
        match self {
            Self::Hyprland(host) => host.focus_app(app).map(Target::Window),
            Self::Gnome(host) => host.focus_app(app).map(Target::Gnome),
        }
    }

    fn open_url(&self, url: &WebUrl) -> Result<(), HostError> {
        match self {
            Self::Hyprland(host) => host.open_url(url),
            Self::Gnome(host) => host.open_url(url),
        }
    }

    fn open_folder(&self, path: &Path) -> Result<(), HostError> {
        match self {
            Self::Hyprland(host) => host.open_folder(path),
            Self::Gnome(host) => host.open_folder(path),
        }
    }
}

/// Where the status overlay's surface goes: worked out on the toolkit's thread, opened on the
/// overlay's own.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OverlayPlan {
    /// A layer-shell surface on the overlay layer, hanging from the top edge.
    Layer,
    /// An override-redirect `XWayland` window `top` logical pixels below the screen's top edge.
    Xwayland { top: f64 },
}

impl OverlayPlan {
    /// Opens the hidden surface, `width` × `height` points; the calling thread then owns it.
    ///
    /// # Errors
    /// Why the desktop gave no surface; the overlay then stays off.
    pub fn open(
        self,
        width: f32,
        height: f32,
        takes_clicks: bool,
    ) -> Result<OverlaySurface, HostError> {
        let (sender, events) = mpsc::channel();
        let backing = match self {
            Self::Layer => {
                Backing::Layer(Box::new(layer::Layer::open(width, height, sender.clone())?))
            }
            Self::Xwayland { top } => Backing::Xwayland(xwayland::Window::open(
                (width, height),
                top,
                takes_clicks,
                sender.clone(),
            )?),
        };
        Ok(OverlaySurface {
            backing,
            events,
            waker: OverlayWaker(sender),
        })
    }
}

/// Wakes the overlay's thread from any thread.
#[derive(Clone, Debug)]
pub struct OverlayWaker(mpsc::Sender<OverlayEvent>);

impl OverlayWaker {
    pub fn wake(&self) {
        let _ = self.0.send(OverlayEvent::Woken);
    }
}

/// The status overlay's surface: hidden until shown, never taking the keyboard.
pub struct OverlaySurface {
    backing: Backing,
    events: mpsc::Receiver<OverlayEvent>,
    waker: OverlayWaker,
}

enum Backing {
    Layer(Box<layer::Layer>),
    Xwayland(xwayland::Window),
}

impl OverlaySurface {
    #[must_use]
    pub fn waker(&self) -> OverlayWaker {
        self.waker.clone()
    }

    /// Physical pixels per point; frames are drawn at this scale.
    #[must_use]
    pub fn scale(&self) -> f32 {
        match &self.backing {
            Backing::Layer(layer) => layer.scale(),
            Backing::Xwayland(window) => window.scale(),
        }
    }

    /// Readies the hidden surface for its next show and returns the physical pixels per point
    /// that show's frame is drawn at. Hyprland selects the focused monitor's kept surface.
    /// `XWayland` cannot see the pointer over Wayland windows, so GNOME's stays on the primary monitor.
    ///
    /// # Errors
    /// Never fails here; Windows can.
    pub fn place(&mut self) -> Result<f32, HostError> {
        if let Backing::Layer(layer) = &mut self.backing {
            layer.place();
        }
        Ok(self.scale())
    }

    /// Shows `frame` on a surface that was hidden.
    ///
    /// # Errors
    /// Why the desktop did not show it.
    pub fn show(&mut self, frame: &OverlayFrame) -> Result<(), HostError> {
        match &mut self.backing {
            Backing::Layer(layer) => layer.show(frame),
            Backing::Xwayland(window) => window.show(frame),
        }
    }

    /// Replaces what a shown surface shows.
    ///
    /// # Errors
    /// Why the desktop did not take the frame.
    pub fn present(&mut self, frame: &OverlayFrame) -> Result<(), HostError> {
        match &mut self.backing {
            Backing::Layer(layer) => layer.present(frame),
            Backing::Xwayland(window) => window.present(frame),
        }
    }

    pub fn hide(&mut self) {
        match &mut self.backing {
            Backing::Layer(layer) => layer.hide(),
            Backing::Xwayland(window) => window.hide(),
        }
    }

    /// Waits for a press, a wake or `deadline`; with no deadline, for one of the first two.
    pub fn wait(&mut self, deadline: Option<Instant>) -> OverlayEvent {
        match deadline {
            Some(at) => self
                .events
                .recv_timeout(at.saturating_duration_since(Instant::now()))
                .unwrap_or(OverlayEvent::Due),
            None => self.events.recv().unwrap_or(OverlayEvent::Due),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_is_hyprland_or_gnome_wayland_and_other_desktops_are_named() {
        let says = |desktop: &str| {
            Err(HostError::Unsupported(format!(
                "Thalvi supports Hyprland, GNOME and Windows; this desktop is {desktop}."
            )))
        };
        for (signature, desktop, session_type, expected) in [
            (Some("abc"), None, None, Ok(Session::Hyprland)),
            (
                Some("abc"),
                Some("ubuntu:GNOME"),
                Some("wayland"),
                Ok(Session::Hyprland),
            ),
            (
                None,
                Some("ubuntu:GNOME"),
                Some("wayland"),
                Ok(Session::Gnome),
            ),
            (Some(""), Some("GNOME"), Some("wayland"), Ok(Session::Gnome)),
            (
                None,
                Some("ubuntu:GNOME"),
                Some("x11"),
                says("ubuntu:GNOME (x11)"),
            ),
            (None, Some("ubuntu:GNOME"), None, says("ubuntu:GNOME")),
            (None, Some("KDE"), Some("wayland"), says("KDE")),
            (Some(""), None, None, says("unknown")),
        ] {
            assert_eq!(
                Session::of(signature, desktop, session_type),
                expected,
                "{signature:?} {desktop:?} {session_type:?}"
            );
        }
    }

    #[test]
    fn only_gnome_runs_gtk_on_x11_and_a_missing_xwayland_is_a_plain_error() {
        // (session, GDK_BACKEND, whether XWayland answers, backends allowed, result)
        for (session, backend, xwayland, allowed, result) in [
            (Some(Session::Gnome), None, true, Some("x11"), Ok(())),
            (
                Some(Session::Gnome),
                Some("x11,wayland"),
                true,
                Some("x11"),
                Ok(()),
            ),
            (Some(Session::Gnome), Some(""), true, Some("x11"), Ok(())),
            (
                Some(Session::Gnome),
                None,
                false,
                Some("x11"),
                Err(no_xwayland()),
            ),
            (
                Some(Session::Gnome),
                Some("wayland"),
                true,
                None,
                Err(backend_excludes_x11("wayland")),
            ),
            (
                Some(Session::Hyprland),
                Some("wayland"),
                false,
                None,
                Ok(()),
            ),
            (None, None, false, None, Ok(())),
        ] {
            let mut chosen = None;
            let outcome = prepare_toolkit_for(
                session,
                backend,
                |backends| chosen = Some(backends.to_owned()),
                || xwayland,
            );
            assert_eq!(chosen.as_deref(), allowed, "{session:?} {backend:?}");
            assert_eq!(outcome, result, "{session:?} {backend:?} {xwayland}");
        }
    }

    #[test]
    fn a_target_names_its_window_or_the_clipboard_and_belongs_to_one_desktop() {
        let desktop = Desktop::Hyprland(Hyprland::system());
        let text = PasteText::new("hi").unwrap();
        assert_eq!(
            Target::Gnome(GnomeTarget::Clipboard).to_string(),
            "the clipboard"
        );
        assert_eq!(
            desktop.deliver(&Target::Gnome(GnomeTarget::Clipboard), &text, false),
            Err(foreign())
        );
        let desktop = Desktop::Gnome(Gnome::system());
        assert_eq!(
            desktop.capture_target(),
            Ok(Target::Gnome(GnomeTarget::Clipboard))
        );
        assert_eq!(desktop.recent_app(), Err(AppMatchLimit::Gnome));
        assert_eq!(
            desktop.writing_target(&Target::Gnome(GnomeTarget::Clipboard)),
            Err(AppMatchLimit::Gnome)
        );
        assert_eq!(
            desktop.paste_keys_switch(),
            PasteKeys::Offered { problem: None }
        );
        assert_eq!(desktop.take_input_calls(), Vec::<InputCall>::new());
        assert!(matches!(desktop.paste_keys(false), Ok(())));
        assert!(matches!(desktop.release_keys(), Ok(())));
    }
}
