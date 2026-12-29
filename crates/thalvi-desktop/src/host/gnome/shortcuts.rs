//! Thalvi's keys on GNOME: one global shortcut per row through the `GlobalShortcuts` portal, whose
//! dialog lets the user accept the suggested keys or pick others.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use zbus::blocking::connection::Builder;
use zbus::blocking::{Connection, MessageIterator, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use super::super::command::CommandRunner;
use super::portal::{
    Client, Options, PORTAL_DEST, PORTAL_PATH, PortalFailure, SESSION_IFACE, classify, new_token,
    options,
};
use crate::hold::{HoldChange, KeyBind, KeyName};
use crate::host::{HoldReport, HoldWatch, HostError, InputCall, KeyGrant, KeyReport, KeyRequest};

/// The id GNOME files Thalvi's keys under. GNOME takes only the name of an app menu entry, and
/// shows the keys on that app's page in its Settings.
pub const APP_ID: &str = "thalvi";

const GLOBAL_SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";
const REGISTRY: &str = "org.freedesktop.host.portal.Registry";
/// The portal's GNOME half, a process of its own that holds the keys.
const GNOME_PORTAL: &str = "org.freedesktop.impl.portal.desktop.gnome";
const GNOME_SESSION: &str = "org.freedesktop.impl.portal.Session";

/// The portal answers each call at once; what the user decides comes in a signal of its own.
const CALL_WAIT: Duration = Duration::from_secs(10);
/// The user picks keys in GNOME's dialog, so it may stay open this long.
const DIALOG_WAIT: Duration = Duration::from_secs(600);
const UNANSWERED: &str = "GNOME's dialog was not answered within ten minutes.";

/// How far from its time a repeat may come and still count as one.
const REPEAT_JITTER: Duration = Duration::from_millis(150);
/// How long a repeat is overdue before a key with a modifier counts as let go.
const MODIFIED_QUIET: Duration = Duration::from_secs(1);
/// The same for a key without one. Longer, because any other key pressed during the hold stops the
/// repeats too, and then this ends a hold whose key is still down.
const PLAIN_QUIET: Duration = Duration::from_secs(3);
/// How often a key that is down is checked for that.
const QUIET_POLL: Duration = Duration::from_millis(250);

/// How GNOME repeats a key that is down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct KeyRepeat {
    /// From the press to the first repeat.
    delay: Duration,
    /// Between repeats.
    interval: Duration,
}

impl KeyRepeat {
    /// GNOME's own defaults.
    const DEFAULT: Self = Self {
        delay: Duration::from_millis(500),
        interval: Duration::from_millis(30),
    };

    /// What the user set in GNOME; `None` when they switched key repeat off.
    pub(super) fn read(run: &impl CommandRunner) -> Option<Self> {
        const SCHEMA: &str = "org.gnome.desktop.peripherals.keyboard";
        match run.run("gsettings", &["list-recursively", SCHEMA], None) {
            Ok(settings) => Self::parse(&settings),
            Err(error) => {
                tracing::warn!("could not read how GNOME repeats keys: {error}");
                Some(Self::DEFAULT)
            }
        }
    }

    /// Reads lines such as `org.gnome.desktop.peripherals.keyboard delay uint32 500`.
    fn parse(settings: &str) -> Option<Self> {
        let value = |name| {
            settings.lines().find_map(|line| {
                let mut words = line.split_whitespace().skip(1);
                (words.next() == Some(name)).then(|| words.last())?
            })
        };
        let time = |name, default| {
            value(name)
                .and_then(|ms| ms.parse().ok())
                .map_or(default, Duration::from_millis)
        };
        (value("repeat") != Some("false")).then(|| Self {
            delay: time("delay", Self::DEFAULT.delay),
            interval: time("repeat-interval", Self::DEFAULT.interval),
        })
    }
}

/// The rows the user has set up in GNOME, one id a line, in the app's data folder. GNOME shows its
/// dialog for any other row, so a start asks only for these.
pub(super) struct Record(Option<PathBuf>);

impl Record {
    pub(super) fn per_user() -> Self {
        Self(dirs::data_local_dir().map(|dir| dir.join("thalvi").join("gnome-keys")))
    }

    /// Whether `request` may ask GNOME for `keys`.
    pub(super) fn allows(&self, request: KeyRequest, keys: &[KeyBind]) -> bool {
        if request == KeyRequest::SetUp {
            return true;
        }
        let Some(known) = self
            .0
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
        else {
            return false;
        };
        request == KeyRequest::Changed
            || keys
                .iter()
                .all(|bind| known.lines().any(|line| line == id(bind)))
    }

    fn save(&self, keys: &[KeyBind]) {
        let Some(path) = &self.0 else {
            return;
        };
        let ids: Vec<String> = keys.iter().map(id).collect();
        let saved = path
            .parent()
            .map_or(Ok(()), crate::private::create_dir)
            .and_then(|()| crate::private::write_atomically(path, ids.join("\n").as_bytes()));
        if let Err(error) = saved {
            tracing::warn!("could not save which keys GNOME granted: {error}");
        }
    }
}

/// A row's shortcut id. GNOME keeps the user's key and the description under it, so a row that
/// comes to do something else is a new shortcut.
fn id(bind: &KeyBind) -> String {
    format!("{}-{}-{}", bind.action.name(), bind.mode, bind.key)
}

/// `key` as the XDG shortcuts specification writes a trigger; `None` for `AltGr`, which GNOME takes
/// only as a modifier. The letter is the US layout's, and the user can change it in the dialog.
fn trigger(key: &KeyName) -> Option<String> {
    if key.is_altgr() {
        return None;
    }
    let parts: Vec<String> = key
        .to_string()
        .split('+')
        .map(|part| match part {
            "Ctrl" | "Shift" | "Alt" => part.to_uppercase(),
            "Win" => "LOGO".to_owned(),
            "Space" => "space".to_owned(),
            part => part.strip_prefix("Key").map_or_else(
                || part.trim_start_matches("Digit").to_owned(),
                str::to_lowercase,
            ),
        })
        .collect();
    Some(parts.join("+"))
}

/// What GNOME says about each shortcut, by id.
type Granted = Vec<(String, HashMap<String, OwnedValue>)>;

/// What to press for each of `keys`, in GNOME's words.
fn triggers(keys: &[KeyBind], granted: &Granted) -> Vec<Option<String>> {
    keys.iter()
        .map(|bind| {
            let id = id(bind);
            let (_, shortcut) = granted.iter().find(|(granted, _)| *granted == id)?;
            String::try_from(shortcut.get("trigger_description")?.clone()).ok()
        })
        .collect()
}

/// Why Thalvi has no keys, as Settings shows it.
fn reason(failure: PortalFailure) -> String {
    match failure {
        PortalFailure::Refused => {
            "GNOME gave Thalvi no keys, because its dialog was closed without Add.".to_owned()
        }
        PortalFailure::Missing => {
            "This desktop's portal cannot give Thalvi keys. GNOME can from version 48.".to_owned()
        }
        PortalFailure::NotReady => "The desktop portal did not answer.".to_owned(),
        PortalFailure::Closed => "GNOME stopped reporting Thalvi's keys.".to_owned(),
        PortalFailure::Other(sentence) => sentence,
    }
}

/// Connects to the session bus, which reports the keys for as long as the connection lives.
pub(super) fn connect() -> Result<Connection, PortalFailure> {
    Builder::session()
        .and_then(|session| session.method_timeout(CALL_WAIT).build())
        .map_err(|_| PortalFailure::NotReady)
}

/// What reaches the watching thread.
enum Event {
    /// Row `row`'s shortcut was activated or deactivated, at `at` on GNOME's clock.
    Key {
        row: usize,
        down: bool,
        at: Duration,
    },
    /// The user changed the keys in GNOME's Settings.
    Changed(Vec<Option<String>>),
    /// GNOME closed the session, or its portal went away.
    Lost,
    /// The watch was dropped.
    Stop,
}

/// The session as the watch's owner reaches it.
struct Link {
    client: Arc<Client>,
    session: OwnedObjectPath,
    /// The keys were granted; before, the watching thread waits for the user's answer.
    granted: bool,
}

#[derive(Default)]
struct Shared {
    stopped: AtomicBool,
    link: Mutex<Option<Link>>,
}

impl Shared {
    fn link(&self) -> std::sync::MutexGuard<'_, Option<Link>> {
        self.link.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Asks GNOME to open its dialog for the granted keys; GNOME 50 has none.
    fn configure(&self) -> bool {
        let granted = self
            .link()
            .as_ref()
            .filter(|link| link.granted)
            .map(|link| (Arc::clone(&link.client), link.session.clone()));
        granted.is_some_and(|(client, session)| {
            client.portal().is_ok_and(|portal| {
                portal
                    .call::<_, _, ()>("ConfigureShortcuts", &(session, "", options(&[])))
                    .is_ok()
            })
        })
    }
}

/// Stops the watching thread when dropped.
struct Stop {
    shared: Arc<Shared>,
    events: Sender<Event>,
}

impl Drop for Stop {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        let _ = self.events.send(Event::Stop);
        // A thread that waits for the user's answer sees only its connection end.
        if let Some(link) = self.shared.link().take()
            && !link.granted
        {
            hang_up(&link.client.connection);
        }
    }
}

/// Ends `connection` and the threads that listen on it; GNOME takes back what it gave over it.
fn hang_up(connection: &Connection) {
    if let Err(error) = connection.clone().close() {
        tracing::warn!("could not close the connection to the portal: {error}");
    }
}

/// Asks GNOME for `keys` and reports their presses, on a thread of its own, until the watch is
/// dropped. `connect` makes the connection to the portal, and `repeat` reads how keys repeat now.
///
/// # Errors
/// [`HostError::Unsupported`] when the thread cannot start.
pub(super) fn watch(
    keys: Vec<KeyBind>,
    request: KeyRequest,
    record: Record,
    connect: impl FnOnce() -> Result<Connection, PortalFailure> + Send + 'static,
    repeat: impl Fn() -> Option<KeyRepeat> + Send + 'static,
    on_change: impl Fn(usize, HoldChange) + Send + 'static,
    on_report: impl Fn(KeyReport) + Send + 'static,
) -> Result<HoldWatch, HostError> {
    let shared = Arc::new(Shared::default());
    let (sender, events) = mpsc::channel();
    let watching = Watching {
        keys,
        request,
        record,
        shared: Arc::clone(&shared),
        sender: sender.clone(),
        repeat,
        on_change,
        on_report,
    };
    std::thread::Builder::new()
        .name("thalvi-gnome-keys".to_owned())
        .spawn(move || watching.run(connect, &events))
        .map_err(|error| {
            HostError::Unsupported(format!("Thalvi could not start watching its keys: {error}"))
        })?;
    let stop = Stop {
        shared: Arc::clone(&shared),
        events: sender,
    };
    Ok(HoldWatch::configurable(stop, move || shared.configure()))
}

/// Why the watching thread stopped reporting presses.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ended {
    Lost,
    Stopped,
}

impl Ended {
    /// How the metrics name the end of a key that was still down.
    fn outcome(self) -> &'static str {
        match self {
            Self::Lost => "closed",
            Self::Stopped => "stopped",
        }
    }
}

struct Watching<K, C, R> {
    keys: Vec<KeyBind>,
    request: KeyRequest,
    record: Record,
    shared: Arc<Shared>,
    sender: Sender<Event>,
    repeat: K,
    on_change: C,
    on_report: R,
}

impl<K, C, R> Watching<K, C, R>
where
    K: Fn() -> Option<KeyRepeat>,
    C: Fn(usize, HoldChange),
    R: Fn(KeyReport),
{
    fn run(
        self,
        connect: impl FnOnce() -> Result<Connection, PortalFailure>,
        events: &Receiver<Event>,
    ) {
        /// GNOME gives a key to one session at a time, and a change of rows starts the new watch
        /// before it drops the old one.
        static TURN: Mutex<()> = Mutex::new(());
        let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
        if self.stopped() {
            return;
        }
        self.grant(KeyGrant::Asking);
        let ended = match self.timed("shortcuts_session", || self.open(connect)) {
            Ok((client, session)) => {
                let ended = self.hold(&client, &session, events);
                // A watch dropped while the dialog was up has ended the connection already.
                if ended.is_ok() || !self.stopped() {
                    client.abandon(&session, SESSION_IFACE);
                    hang_up(&client.connection);
                }
                ended
            }
            Err(failure) => Err(failure),
        };
        if let Err(failure) = ended
            && !self.stopped()
        {
            self.failed(failure, self.request == KeyRequest::Start);
        }
    }

    /// Binds the keys on `session` and reports them until the watch is dropped or GNOME ends it.
    fn hold(
        &self,
        client: &Client,
        session: &OwnedObjectPath,
        events: &Receiver<Event>,
    ) -> Result<(), PortalFailure> {
        let triggers = self.timed("shortcuts_bind", || self.bind(client, session))?;
        self.record.save(&self.keys);
        self.grant(KeyGrant::Granted {
            triggers: triggers.clone(),
        });
        (self.on_report)(KeyReport::Hold(HoldReport::Working));
        if self.follow(triggers, events) == Ended::Lost {
            free_keys(client, session);
            if !self.stopped() {
                self.failed(PortalFailure::Closed, true);
            }
        }
        Ok(())
    }

    fn stopped(&self) -> bool {
        self.shared.stopped.load(Ordering::SeqCst)
    }

    fn grant(&self, grant: KeyGrant) {
        (self.on_report)(KeyReport::Grant(grant));
    }

    /// Settings shows the failure; `unseen` tells it on the overlay too, since keys that worked
    /// before stopped without the user doing anything.
    fn failed(&self, failure: PortalFailure, unseen: bool) {
        let reason = reason(failure);
        if unseen {
            (self.on_report)(KeyReport::Hold(HoldReport::Problem(format!(
                "{reason} Set the keys up again in Settings → Listening & keys. The wake word still works."
            ))));
        }
        self.grant(KeyGrant::Failed { reason });
    }

    fn call(&self, name: &'static str, outcome: &'static str, latency: Duration) {
        (self.on_report)(KeyReport::Call(InputCall {
            name,
            outcome,
            latency,
        }));
    }

    fn timed<T>(
        &self,
        name: &'static str,
        call: impl FnOnce() -> Result<T, PortalFailure>,
    ) -> Result<T, PortalFailure> {
        let started = Instant::now();
        let result = call();
        let outcome = result
            .as_ref()
            .map_or_else(PortalFailure::outcome, |_| "ok");
        self.call(name, outcome, started.elapsed());
        result
    }

    /// Registers Thalvi, opens a session and listens to it.
    fn open(
        &self,
        connect: impl FnOnce() -> Result<Connection, PortalFailure>,
    ) -> Result<(Arc<Client>, OwnedObjectPath), PortalFailure> {
        let connection = connect()?;
        register(&connection)?;
        let client = Arc::new(Client {
            connection,
            interface: GLOBAL_SHORTCUTS,
            response_wait: DIALOG_WAIT,
            unanswered: UNANSWERED,
        });
        let session = client
            .create_session()
            .and_then(|session| self.listen(&client.connection, &session).map(|()| session))
            .inspect_err(|_| hang_up(&client.connection))?;
        *self.shared.link() = Some(Link {
            client: Arc::clone(&client),
            session: session.clone(),
            granted: false,
        });
        // A drop just before this found no connection to end.
        if self.stopped() {
            hang_up(&client.connection);
            return Err(PortalFailure::Closed);
        }
        Ok((client, session))
    }

    /// `BindShortcuts` with every row. GNOME shows its dialog when it does not know one of them.
    fn bind(
        &self,
        client: &Client,
        session: &OwnedObjectPath,
    ) -> Result<Vec<Option<String>>, PortalFailure> {
        let token = new_token("bind");
        let shortcuts: Vec<(String, Options<'_>)> = self
            .keys
            .iter()
            .map(|bind| {
                let description = format!("{}: {}", bind.action.label(), bind.mode.label());
                let mut shortcut = vec![("description", Value::new(description))];
                if let Some(trigger) = trigger(&bind.key) {
                    shortcut.push(("preferred_trigger", Value::new(trigger)));
                }
                (id(bind), options(&shortcut))
            })
            .collect();
        let results = client.request(
            "BindShortcuts",
            &(
                session,
                shortcuts,
                "",
                options(&[("handle_token", Value::new(token.as_str()))]),
            ),
            &token,
        )?;
        let granted = results
            .get("shortcuts")
            .and_then(|granted| Granted::try_from(granted.clone()).ok())
            .ok_or_else(|| {
                PortalFailure::Other("GNOME's answer named no keys for Thalvi.".to_owned())
            })?;
        if let Some(link) = self.shared.link().as_mut() {
            link.granted = true;
        }
        Ok(triggers(&self.keys, &granted))
    }

    /// Sends what the portal signals about `session` to the watching thread.
    fn listen(
        &self,
        connection: &Connection,
        session: &OwnedObjectPath,
    ) -> Result<(), PortalFailure> {
        let ours = session.clone();
        let keys = self.keys.clone();
        self.forward(
            connection,
            &format!("type='signal',interface='{GLOBAL_SHORTCUTS}',path='{PORTAL_PATH}'"),
            move |message| signal(message, &ours, &keys),
        )?;
        self.forward(
            connection,
            &format!("type='signal',interface='{SESSION_IFACE}',member='Closed',path='{session}'"),
            |_| Some(Event::Lost),
        )?;
        for name in [PORTAL_DEST, GNOME_PORTAL] {
            self.forward(
                connection,
                &format!(
                    "type='signal',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='{name}'"
                ),
                |_| Some(Event::Lost),
            )?;
        }
        Ok(())
    }

    /// Starts a thread that sends what `read` makes of each message matching `rule`.
    fn forward(
        &self,
        connection: &Connection,
        rule: &str,
        read: impl Fn(&zbus::Message) -> Option<Event> + Send + 'static,
    ) -> Result<(), PortalFailure> {
        let messages = MessageIterator::for_match_rule(rule, connection, None)
            .map_err(|error| classify(&error))?;
        let events = self.sender.clone();
        std::thread::Builder::new()
            .name("thalvi-gnome-signals".to_owned())
            .spawn(move || {
                for message in messages.map_while(Result::ok) {
                    if let Some(event) = read(&message)
                        && events.send(event).is_err()
                    {
                        return;
                    }
                }
                let _ = events.send(Event::Lost);
            })
            .map(drop)
            .map_err(|error| {
                PortalFailure::Other(format!("Thalvi could not listen to GNOME: {error}"))
            })
    }

    /// Reports presses until the watch is dropped or GNOME ends the session.
    fn follow(&self, mut triggers: Vec<Option<String>>, events: &Receiver<Event>) -> Ended {
        let mut down = DownKeys::default();
        let ended = loop {
            // GNOME reports no release when a modifier changed during the hold, or its overview opened.
            let event = if down.0.is_empty() {
                events.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                events.recv_timeout(QUIET_POLL)
            };
            match event {
                Ok(Event::Key {
                    row,
                    down: true,
                    at,
                }) => {
                    let now = Instant::now();
                    if !down.repeated(row, at, now) {
                        if let Some(key) = down.0.remove(&row) {
                            self.let_go(row, &key, "lost");
                        }
                        (self.on_change)(row, HoldChange::Down);
                        down.0.insert(row, DownKey::new(at, now, (self.repeat)()));
                    }
                }
                Ok(Event::Key {
                    row, down: false, ..
                }) => {
                    if let Some(key) = down.0.remove(&row) {
                        self.let_go(row, &key, "ok");
                    }
                }
                Ok(Event::Changed(changed)) => {
                    triggers.clone_from(&changed);
                    self.grant(KeyGrant::Granted { triggers: changed });
                }
                Ok(Event::Lost) => break Ended::Lost,
                Ok(Event::Stop) | Err(RecvTimeoutError::Disconnected) => break Ended::Stopped,
                Err(RecvTimeoutError::Timeout) => {}
            }
            let modified = |row: usize| {
                triggers
                    .get(row)
                    .and_then(Option::as_ref)
                    .is_some_and(|trigger| trigger.contains('<'))
            };
            for (row, key) in down.take_quiet(Instant::now(), modified) {
                self.let_go(row, &key, "lost");
            }
        };
        for (row, key) in down.0 {
            self.let_go(row, &key, ended.outcome());
        }
        ended
    }

    fn let_go(&self, row: usize, key: &DownKey, outcome: &'static str) {
        (self.on_change)(row, HoldChange::Up);
        self.call("shortcuts_key", outcome, key.since.elapsed());
    }
}

/// Closes a lost `session` in the portal's GNOME half. That half outlives a crash of the other one
/// and would keep the keys, so the next session would be granted them and never hear a press.
fn free_keys(client: &Client, session: &OwnedObjectPath) {
    let closed = Proxy::new(&client.connection, GNOME_PORTAL, session, GNOME_SESSION)
        .and_then(|session| session.call_noreply("Close", &()));
    if let Err(error) = closed {
        tracing::warn!("could not free the keys of a lost session: {error}");
    }
}

/// `Register`, before any other call on `connection`: GNOME keeps keys only for an app it can name.
fn register(connection: &Connection) -> Result<(), PortalFailure> {
    let registry = Proxy::new(connection, PORTAL_DEST, PORTAL_PATH, REGISTRY)
        .map_err(|error| classify(&error))?;
    registry
        .call::<_, _, ()>("Register", &(APP_ID, options(&[])))
        .map_err(|error| match classify(&error) {
            PortalFailure::Other(_) if matches!(error, zbus::Error::InputOutput(_)) => {
                PortalFailure::NotReady
            }
            PortalFailure::Other(detail) => {
                tracing::warn!("GNOME did not register Thalvi: {detail}");
                PortalFailure::Other(
                    "GNOME gives keys only to apps in its app menu. Turn on Show Thalvi in the app menu under App updates, then try again.".to_owned(),
                )
            }
            failure => failure,
        })
}

/// What a `GlobalShortcuts` signal says about the rows `keys` of `session`.
fn signal(message: &zbus::Message, session: &OwnedObjectPath, keys: &[KeyBind]) -> Option<Event> {
    let header = message.header();
    let body = message.body();
    match header.member()?.as_str() {
        "ShortcutsChanged" => {
            let (of, granted): (OwnedObjectPath, Granted) = body.deserialize().ok()?;
            (of == *session).then(|| Event::Changed(triggers(keys, &granted)))
        }
        member @ ("Activated" | "Deactivated") => {
            let (of, shortcut, at, _): (OwnedObjectPath, String, u64, HashMap<String, OwnedValue>) =
                body.deserialize().ok()?;
            let row = keys.iter().position(|bind| id(bind) == shortcut)?;
            (of == *session).then_some(Event::Key {
                row,
                down: member == "Activated",
                at: Duration::from_millis(at),
            })
        }
        _ => None,
    }
}

/// A key GNOME reported down and not up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DownKey {
    since: Instant,
    /// When GNOME last reported it down, on its clock and on ours.
    at: Duration,
    last: Instant,
    /// How it repeats; `None` when it does not.
    repeat: Option<KeyRepeat>,
    repeated: bool,
}

impl DownKey {
    fn new(at: Duration, now: Instant, repeat: Option<KeyRepeat>) -> Self {
        Self {
            since: now,
            at,
            last: now,
            repeat,
            repeated: false,
        }
    }
}

/// The keys that are down, by row.
#[derive(Default)]
struct DownKeys(HashMap<usize, DownKey>);

impl DownKeys {
    /// Whether row `row` going down `at` only repeats the press already known. A key that comes at
    /// any other time was let go unseen and pressed again.
    fn repeated(&mut self, row: usize, at: Duration, now: Instant) -> bool {
        let Some(key) = self.0.get_mut(&row) else {
            return false;
        };
        let gap = at.saturating_sub(key.at);
        let repeats = key.repeat.is_some_and(|repeat| {
            if key.repeated {
                gap <= repeat.interval + REPEAT_JITTER
            } else {
                gap.abs_diff(repeat.delay) <= REPEAT_JITTER
            }
        });
        if repeats {
            key.at = at;
            key.last = now;
            key.repeated = true;
        }
        repeats
    }

    /// Takes the keys whose next repeat is long overdue; `modified` names those with a modifier.
    /// A key that does not repeat gives no such sign.
    fn take_quiet(
        &mut self,
        now: Instant,
        modified: impl Fn(usize) -> bool,
    ) -> Vec<(usize, DownKey)> {
        self.0
            .extract_if(|row, key| {
                key.repeat.is_some_and(|repeat| {
                    let next = if key.repeated {
                        repeat.interval
                    } else {
                        repeat.delay
                    };
                    let quiet = if modified(*row) {
                        MODIFIED_QUIET
                    } else {
                        PLAIN_QUIET
                    };
                    now.duration_since(key.last) >= next + quiet
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
