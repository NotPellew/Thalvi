//! The xdg-desktop-portal client, and its `RemoteDesktop` interface behind a small seam: one
//! keyboard-only session that presses keys, kept across pastes and closed when they stop, restored
//! from a saved token.

use std::collections::HashMap;
use std::sync::mpsc;
use std::time::Duration;

use zbus::blocking::{Connection, MessageIterator, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

/// The portal's well-known bus name and object path.
pub(super) const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
pub(super) const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
/// The interface that presses keys; `Session` closes the session it opened.
const REMOTE_DESKTOP: &str = "org.freedesktop.portal.RemoteDesktop";
pub(super) const SESSION_IFACE: &str = "org.freedesktop.portal.Session";
/// Every Request's `Response` signal arrives on this interface at the request's own path.
const REQUEST_IFACE: &str = "org.freedesktop.portal.Request";

/// A permission dialog nobody answers must not hang delivery forever.
const RESPONSE_WAIT: Duration = Duration::from_secs(60);
const UNANSWERED: &str = "The desktop portal did not answer within a minute.";

/// evdev keycodes `NotifyKeyboardKeycode` takes as `i32`: `Ctrl` left, `V`, `Return`.
pub const CTRL_L: i32 = 29;
pub const V: i32 = 47;
pub const RETURN: i32 = 28;

/// `SelectDevices` `types`: keyboard only. `persist_mode` 2: the grant lasts until revoked.
const DEVICES_KEYBOARD: u32 = 1;
const PERSIST_UNTIL_REVOKED: u32 = 2;
/// `persist_mode` and `restore_token` need `RemoteDesktop` interface version 2.
const MIN_VERSION: u32 = 2;

/// Why a portal call failed; the sentence is shown to the user as written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PortalFailure {
    /// GNOME refused the request: the dialog's response was 1.
    Refused,
    /// The portal has no `RemoteDesktop` interface, or one older than `persist_mode` needs.
    Missing,
    /// No session bus, or no portal that answers on it yet; the next paste tries again.
    NotReady,
    /// The session was closed or revoked; drop it, the next paste reopens.
    Closed,
    /// Anything else, including an unanswered dialog past [`RESPONSE_WAIT`]; `0` is the sentence.
    Other(String),
}

impl PortalFailure {
    /// The plain sentence the notice and the Settings row show.
    #[must_use]
    pub fn sentence(&self) -> String {
        match self {
            Self::Refused => "GNOME refused Thalvi's request to press keys.".to_owned(),
            Self::Missing => "The desktop's remote-control portal is missing or too old, so Thalvi cannot press keys through it.".to_owned(),
            Self::NotReady => "The desktop's remote-control portal was not ready, so Thalvi could not press keys through it. The next paste tries again.".to_owned(),
            Self::Closed => "GNOME ended Thalvi's remote-control session.".to_owned(),
            Self::Other(sentence) => sentence.clone(),
        }
    }

    /// The outcome tag for the opt-in metrics.
    #[must_use]
    pub fn outcome(&self) -> &'static str {
        match self {
            Self::Refused => "refused",
            Self::Missing => "missing",
            Self::NotReady => "not_ready",
            Self::Closed => "closed",
            Self::Other(_) => "error",
        }
    }
}

/// An open remote-control session, as the portal names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session(pub OwnedObjectPath);

/// What opening (or restoring) a session came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opened {
    pub session: Session,
    /// Single-use; the caller saves each new one over the old. `None` when the grant is not
    /// persisted (the user did not tick the dialog's persist option), so the caller keeps any
    /// stored token unchanged.
    pub restore_token: Option<String>,
}

/// The portal seam: the live client, or the fake the host's tests drive.
pub trait Portal: Send + Sync {
    /// `CreateSession` → `SelectDevices` (keyboard, persist until revoked, `restore_token` when
    /// one is stored) → `Start`; `restore_token` is `Some` only when restoring a saved grant.
    ///
    /// # Errors
    /// Why no session could be opened or restored.
    fn open(&self, restore_token: Option<&str>) -> Result<Opened, PortalFailure>;

    /// Presses (`pressed`) or releases the evdev `keycode` on `session`.
    ///
    /// # Errors
    /// Why the key did not go out.
    fn key(&self, session: &Session, keycode: i32, pressed: bool) -> Result<(), PortalFailure>;

    /// Closes `session`, so the desktop's remote-control indicator goes off.
    ///
    /// # Errors
    /// Why the session could not be closed.
    fn close(&self, session: &Session) -> Result<(), PortalFailure>;
}

impl<P: Portal + ?Sized> Portal for std::sync::Arc<P> {
    fn open(&self, restore_token: Option<&str>) -> Result<Opened, PortalFailure> {
        (**self).open(restore_token)
    }

    fn key(&self, session: &Session, keycode: i32, pressed: bool) -> Result<(), PortalFailure> {
        (**self).key(session, keycode, pressed)
    }

    fn close(&self, session: &Session) -> Result<(), PortalFailure> {
        (**self).close(session)
    }
}

/// One of the portal's interfaces, called over one connection.
pub(super) struct Client {
    pub(super) connection: Connection,
    pub(super) interface: &'static str,
    /// How long a request may wait for the user's answer, shorter in tests.
    pub(super) response_wait: Duration,
    /// What is said when that time runs out.
    pub(super) unanswered: &'static str,
}

/// The live `RemoteDesktop` portal on the session bus.
pub struct RemoteDesktop(Client);

/// A portal method's `options` argument, an `a{sv}`.
pub(super) type Options<'a> = HashMap<String, Value<'a>>;

pub(super) fn options<'a>(entries: &[(&'a str, Value<'a>)]) -> Options<'a> {
    entries
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect()
}

/// D-Bus error names the portal answers with, matched by name, never by display text.
const ACCESS_DENIED: &str = "org.freedesktop.DBus.Error.AccessDenied";
const SERVICE_UNKNOWN: &str = "org.freedesktop.DBus.Error.ServiceUnknown";
const UNKNOWN_INTERFACE: &str = "org.freedesktop.DBus.Error.UnknownInterface";
pub(super) const UNKNOWN_METHOD: &str = "org.freedesktop.DBus.Error.UnknownMethod";
const INVALID_ARGS: &str = "org.freedesktop.DBus.Error.InvalidArgs";

/// Classifies a failed read of the `version` property. A running portal without `RemoteDesktop`
/// answers `InvalidArgs` ("No such interface"); `UnknownMethod` means it has not put its object
/// on the bus yet, so that and every other error is a portal that is not ready.
fn classify_version(error: &zbus::Error) -> PortalFailure {
    match error {
        zbus::Error::MethodError(name, _, _)
            if matches!(name.as_str(), INVALID_ARGS | UNKNOWN_INTERFACE) =>
        {
            PortalFailure::Missing
        }
        _ => PortalFailure::NotReady,
    }
}

/// Classifies a method-call error by its D-Bus error name: no portal on the bus is the portal
/// not ready, no `RemoteDesktop` interface is the portal missing, a denied key on a session is
/// the session closed or revoked, anything else is a plain failure.
pub(super) fn classify(error: &zbus::Error) -> PortalFailure {
    if let zbus::Error::MethodError(name, detail, _) = error {
        match name.as_str() {
            // A key on a closed or revoked session is denied (rig-verified).
            ACCESS_DENIED => return PortalFailure::Closed,
            // No portal owns the name: it stopped and may come back.
            SERVICE_UNKNOWN => return PortalFailure::NotReady,
            // The interface or method is not there: the portal is too old for `persist_mode`.
            UNKNOWN_INTERFACE | UNKNOWN_METHOD => return PortalFailure::Missing,
            other => {
                let detail = detail.as_deref().unwrap_or("no detail");
                return PortalFailure::Other(format!(
                    "The desktop portal failed with {other}: {detail}"
                ));
            }
        }
    }
    PortalFailure::Other(format!("The desktop portal failed: {error}"))
}

/// The spec drops the leading `:` of the unique name and turns `.` into `_` (`:1.42` becomes `1_42`).
pub(super) fn request_path_of(unique: &str, token: &str) -> Result<OwnedObjectPath, PortalFailure> {
    let sender = unique.strip_prefix(':').unwrap_or(unique).replace('.', "_");
    OwnedObjectPath::try_from(format!("{PORTAL_PATH}/request/{sender}/{token}")).map_err(|_| {
        PortalFailure::Other("The portal's request path could not be built.".to_owned())
    })
}

impl RemoteDesktop {
    /// Connects to the session bus and proves the `RemoteDesktop` interface is there and new
    /// enough for a persistent grant.
    ///
    /// # Errors
    /// [`PortalFailure::NotReady`] when no portal answers, [`PortalFailure::Missing`] when it
    /// has no `RemoteDesktop` interface or one that is too old.
    pub fn connect() -> Result<Self, PortalFailure> {
        let connection = Connection::session().map_err(|_| PortalFailure::NotReady)?;
        let portal = Proxy::new(&connection, PORTAL_DEST, PORTAL_PATH, REMOTE_DESKTOP)
            .map_err(|_| PortalFailure::NotReady)?;
        let version: u32 = portal
            .get_property("version")
            .map_err(|error| classify_version(&error))?;
        if version < MIN_VERSION {
            return Err(PortalFailure::Missing);
        }
        Ok(Self(Client {
            connection,
            interface: REMOTE_DESKTOP,
            response_wait: RESPONSE_WAIT,
            unanswered: UNANSWERED,
        }))
    }

    /// `CreateSession` → `SelectDevices` → `Start`, in that order on one session. A session that
    /// fails to start is closed, or a late yes would leave a grant open that nothing closes.
    fn open(&self, restore_token: Option<&str>) -> Result<Opened, PortalFailure> {
        let session = self.0.create_session()?;
        let restore_token = self
            .start(&session, restore_token)
            .inspect_err(|_| self.0.abandon(&session, SESSION_IFACE))?;
        Ok(Opened {
            session: Session(session),
            restore_token,
        })
    }

    /// `SelectDevices` → `Start` on `session`; returns the new restore token, if the grant is
    /// persisted.
    fn start(
        &self,
        session: &OwnedObjectPath,
        restore_token: Option<&str>,
    ) -> Result<Option<String>, PortalFailure> {
        let select_token = new_token("select");
        let mut devices = vec![
            ("handle_token", Value::new(select_token.as_str())),
            ("types", Value::new(DEVICES_KEYBOARD)),
            ("persist_mode", Value::new(PERSIST_UNTIL_REVOKED)),
        ];
        if let Some(restore_token) = restore_token {
            devices.push(("restore_token", Value::new(restore_token)));
        }
        self.0.request(
            "SelectDevices",
            &(session, options(&devices)),
            &select_token,
        )?;
        let start_token = new_token("start");
        let results = self.0.request(
            "Start",
            &(
                session,
                String::new(),
                options(&[("handle_token", Value::new(start_token.as_str()))]),
            ),
            &start_token,
        )?;
        // `restore_token` is present only when the grant is persisted; when absent the caller
        // keeps any stored token unchanged.
        Ok(results
            .get("restore_token")
            .and_then(|token| String::try_from(token.clone()).ok()))
    }

    fn key(&self, session: &Session, keycode: i32, pressed: bool) -> Result<(), PortalFailure> {
        let state = u32::from(pressed);
        self.0
            .portal()?
            .call(
                "NotifyKeyboardKeycode",
                &(session.0.clone(), options(&[]), keycode, state),
            )
            .map_err(|error| classify(&error))
    }
}

impl Client {
    pub(super) fn portal(&self) -> Result<Proxy<'_>, PortalFailure> {
        Proxy::new(&self.connection, PORTAL_DEST, PORTAL_PATH, self.interface)
            .map_err(|_| PortalFailure::Missing)
    }

    /// The path a Request's `Response` signal will arrive on: predicted from the connection's
    /// unique bus name and the `handle_token` the call carries, so the signal is subscribed
    /// before the call is made and a fast answer is not missed.
    fn request_path(&self, token: &str) -> Result<OwnedObjectPath, PortalFailure> {
        let unique = self
            .connection
            .unique_name()
            .map_or_else(|| ":1.0".to_owned(), ToString::to_string);
        request_path_of(&unique, token)
    }

    /// Calls a Request method (`method`, `body` ending in its `options` with `handle_token`) and
    /// waits boundedly for its `Response` signal; `0` is success, `1` or `2` a refusal. A request
    /// without an answer in time is closed; closing its session alone leaves GNOME's dialog up.
    pub(super) fn request<B: serde::Serialize + zbus::zvariant::DynamicType>(
        &self,
        method: &str,
        body: &B,
        token: &str,
    ) -> Result<HashMap<String, OwnedValue>, PortalFailure> {
        let predicted = self.request_path(token)?;
        let (answered, waiting) = mpsc::channel();
        let listen = |path: &OwnedObjectPath| -> Result<(), PortalFailure> {
            let rule = format!(
                "type='signal',interface='{REQUEST_IFACE}',member='Response',path='{}'",
                path.as_str()
            );
            let responses = MessageIterator::for_match_rule(rule.as_str(), &self.connection, None)
                .map_err(|_| PortalFailure::Missing)?;
            let answered = answered.clone();
            std::thread::Builder::new()
                .name("thalvi-portal-response".to_owned())
                .spawn(move || {
                    let _ = answered.send(responses.into_iter().next());
                })
                .map_err(|error| {
                    PortalFailure::Other(format!("The portal's wait could not start: {error}"))
                })?;
            Ok(())
        };
        // The Response signal is subscribed before the call, so a fast answer is not missed.
        listen(&predicted)?;
        // The reply carries the request's object path; per the portal spec the signal arrives on
        // it, so when it differs from the prediction, listen on the returned path as well.
        let returned: OwnedObjectPath = self
            .portal()?
            .call(method, body)
            .map_err(|error| classify(&error))?;
        if returned != predicted {
            listen(&returned)?;
        }
        let Ok(answer) = waiting.recv_timeout(self.response_wait) else {
            self.abandon(&returned, REQUEST_IFACE);
            return Err(PortalFailure::Other(self.unanswered.to_owned()));
        };
        let message = answer
            .transpose()
            .map_err(|error| classify(&error))?
            .ok_or_else(|| PortalFailure::Other("The portal's answer stream ended.".to_owned()))?;
        let (response, results): (u32, HashMap<String, OwnedValue>) =
            message.body().deserialize().map_err(|error| {
                PortalFailure::Other(format!("The portal's answer could not be read: {error}"))
            })?;
        match response {
            0 => Ok(results),
            // 1: the user refused; 2: the dialog was ended another way — both mean no.
            1 | 2 => Err(PortalFailure::Refused),
            other => Err(PortalFailure::Other(format!(
                "The desktop portal answered with response {other}."
            ))),
        }
    }

    /// `CreateSession`: the session the interface's other calls name.
    pub(super) fn create_session(&self) -> Result<OwnedObjectPath, PortalFailure> {
        let create_token = new_token("create");
        let results = self.request(
            "CreateSession",
            &options(&[
                ("handle_token", Value::new(create_token.as_str())),
                ("session_handle_token", Value::new("thalvi")),
            ]),
            &create_token,
        )?;
        // The spec types `session_handle` as `s`, but the live GNOME portal returns `o`.
        results
            .get("session_handle")
            .and_then(|handle| {
                OwnedObjectPath::try_from(handle.clone()).ok().or_else(|| {
                    String::try_from(handle.clone())
                        .ok()
                        .and_then(|path| OwnedObjectPath::try_from(path).ok())
                })
            })
            .ok_or_else(|| {
                PortalFailure::Other("The portal's session answer held no session.".to_owned())
            })
    }

    /// Closes a request or session that nobody waits for any more.
    pub(super) fn abandon(&self, path: &OwnedObjectPath, interface: &'static str) {
        if let Err(failure) = self.close(path, interface) {
            tracing::warn!("could not close {path}: {}", failure.sentence());
        }
    }

    /// Closes the request or session (`interface`) at `path`.
    fn close(&self, path: &OwnedObjectPath, interface: &'static str) -> Result<(), PortalFailure> {
        let proxy = Proxy::new(&self.connection, PORTAL_DEST, path, interface)
            .map_err(|_| PortalFailure::Missing)?;
        match proxy.call::<_, _, ()>("Close", &()) {
            Ok(()) => Ok(()),
            Err(error) => {
                // The object is already gone, so closing it succeeded in effect; this must not
                // read as a missing portal or set a problem.
                if let zbus::Error::MethodError(name, _, _) = &error
                    && name.as_str() == UNKNOWN_METHOD
                {
                    return Ok(());
                }
                Err(classify(&error))
            }
        }
    }
}

/// A `handle_token` the portal echoes back in the request path; unique per call.
pub(super) fn new_token(what: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!("thalvi_{what}_{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

impl Portal for RemoteDesktop {
    fn open(&self, restore_token: Option<&str>) -> Result<Opened, PortalFailure> {
        RemoteDesktop::open(self, restore_token)
    }

    fn key(&self, session: &Session, keycode: i32, pressed: bool) -> Result<(), PortalFailure> {
        RemoteDesktop::key(self, session, keycode, pressed)
    }

    fn close(&self, session: &Session) -> Result<(), PortalFailure> {
        self.0.close(&session.0, SESSION_IFACE)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::collections::BTreeSet;
    use std::os::unix::net::UnixStream;
    use std::sync::{Arc, Mutex};

    use zbus::blocking::connection::Builder;

    use super::*;

    /// Thalvi's end of a private connection, and the end a fake portal answers on.
    pub fn connected() -> (Connection, Connection) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let serving = std::thread::spawn(|| {
            Builder::async_io_unix_stream(theirs)
                .server(zbus::Guid::generate())
                .unwrap()
                .p2p()
                .build()
                .unwrap()
        });
        let connection = Builder::async_io_unix_stream(ours).p2p().build().unwrap();
        (connection, serving.join().unwrap())
    }

    /// Answers the request `token` names, as the user or GNOME would.
    pub fn respond(bus: &Connection, token: &str, response: u32, results: Options<'_>) {
        let request = request_path_of(":1.0", token).unwrap();
        bus.emit_signal(
            None::<&str>,
            &request,
            REQUEST_IFACE,
            "Response",
            &(response, results),
        )
        .unwrap();
    }

    fn method_error(name: &str) -> zbus::Error {
        let message = zbus::Message::method_call("/", "Call")
            .and_then(|builder| builder.build(&()))
            .unwrap();
        zbus::Error::MethodError(
            zbus::names::OwnedErrorName::try_from(name).unwrap(),
            Some("detail".to_owned()),
            message,
        )
    }

    #[test]
    fn a_request_path_follows_the_spec_and_errors_are_classified_by_their_dbus_name() {
        assert_eq!(
            request_path_of(":1.42", "thalvi_create_0")
                .unwrap()
                .as_str(),
            "/org/freedesktop/portal/desktop/request/1_42/thalvi_create_0"
        );
        for (name, expected) in [
            // A key on a closed or revoked session is denied.
            (ACCESS_DENIED, PortalFailure::Closed),
            (SERVICE_UNKNOWN, PortalFailure::NotReady),
            (UNKNOWN_INTERFACE, PortalFailure::Missing),
            (UNKNOWN_METHOD, PortalFailure::Missing),
        ] {
            assert_eq!(classify(&method_error(name)), expected, "{name}");
        }
        assert!(matches!(
            classify(&method_error("org.freedesktop.DBus.Error.Failed")),
            PortalFailure::Other(_)
        ));
        for (name, expected) in [
            (INVALID_ARGS, PortalFailure::Missing),
            (UNKNOWN_INTERFACE, PortalFailure::Missing),
            (UNKNOWN_METHOD, PortalFailure::NotReady),
            (SERVICE_UNKNOWN, PortalFailure::NotReady),
            (
                "org.freedesktop.DBus.Error.NoReply",
                PortalFailure::NotReady,
            ),
            (
                "org.freedesktop.DBus.Error.TimedOut",
                PortalFailure::NotReady,
            ),
        ] {
            assert_eq!(classify_version(&method_error(name)), expected, "{name}");
        }
    }

    /// A portal on a private connection that leaves the first `Start` unanswered, like a
    /// permission dialog nobody clicks, and grants everything else. The set holds the paths of
    /// the requests and sessions that are open.
    fn portal_with_an_unanswered_dialog() -> (RemoteDesktop, Arc<Mutex<BTreeSet<String>>>) {
        let (connection, bus) = connected();
        let calls = MessageIterator::from(&bus);
        let open = Arc::new(Mutex::new(BTreeSet::new()));
        let objects = Arc::clone(&open);
        std::thread::spawn(move || {
            let mut dialog_ignored = false;
            for message in calls {
                let message = message.unwrap();
                let header = message.header();
                let method = header.member().unwrap().to_string();
                let mut open = objects.lock().unwrap();
                if method == "Close" {
                    if open.remove(header.path().unwrap().as_str()) {
                        bus.reply(&header, &()).unwrap();
                    } else {
                        bus.reply_error(&header, UNKNOWN_METHOD, &"gone").unwrap();
                    }
                    continue;
                }
                let body = message.body();
                let options: HashMap<String, OwnedValue> = match method.as_str() {
                    "CreateSession" => body.deserialize().unwrap(),
                    "SelectDevices" => {
                        let (_, options): (OwnedObjectPath, _) = body.deserialize().unwrap();
                        options
                    }
                    "Start" => {
                        let (_, _, options): (OwnedObjectPath, String, _) =
                            body.deserialize().unwrap();
                        options
                    }
                    other => panic!("unexpected call {other}"),
                };
                let option = |name: &str| String::try_from(options[name].clone()).unwrap();
                let mut results = Options::new();
                if method == "CreateSession" {
                    let session = format!(
                        "{PORTAL_PATH}/session/1_0/{}",
                        option("session_handle_token")
                    );
                    open.insert(session.clone());
                    results.insert("session_handle".to_owned(), Value::from(session));
                }
                let request = request_path_of(":1.0", &option("handle_token")).unwrap();
                bus.reply(&header, &request).unwrap();
                if method == "Start" && !dialog_ignored {
                    dialog_ignored = true;
                    open.insert(request.to_string());
                    continue;
                }
                respond(&bus, &option("handle_token"), 0, results);
            }
        });
        let portal = RemoteDesktop(Client {
            connection,
            interface: REMOTE_DESKTOP,
            response_wait: Duration::from_secs(1),
            unanswered: UNANSWERED,
        });
        (portal, open)
    }

    #[test]
    fn an_unanswered_dialog_is_closed_with_its_session_and_the_next_paste_gets_a_new_one() {
        let (portal, open) = portal_with_an_unanswered_dialog();
        assert_eq!(
            portal.open(None),
            Err(PortalFailure::Other(
                "The desktop portal did not answer within a minute.".to_owned()
            ))
        );
        assert_eq!(*open.lock().unwrap(), BTreeSet::new(), "left open");
        let opened = portal.open(None).unwrap();
        assert_eq!(
            *open.lock().unwrap(),
            BTreeSet::from([opened.session.0.to_string()])
        );
    }
}
