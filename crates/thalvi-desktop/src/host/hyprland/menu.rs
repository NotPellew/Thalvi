//! Picks a pull request from an app's open menu over AT-SPI, only once the menu shows it selected.

use std::collections::HashMap;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use xkbcommon::xkb::Keysym;
use zbus::blocking::connection::Builder as ConnectionBuilder;
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use super::field::{HINT, belongs, connection_pid};
use super::{Hyprland, Window};
use crate::host::command::{CommandError, CommandRunner, tool};
use crate::host::{HostError, Linking, Reference, offered};

/// The app's accessibility tree could not be reached, so no menu can be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Unreadable;

/// Reads apps' menus.
pub(super) trait Menus: Send + Sync {
    /// The name of the selected item in the list named `list`, in the app that owns process `pid`,
    /// within `timeout`.
    ///
    /// # Errors
    /// [`Unreadable`] when the accessibility bus or the app's tree can't be reached in time.
    fn selected(
        &self,
        pid: u32,
        list: &str,
        timeout: Duration,
    ) -> Result<Option<String>, Unreadable>;
    /// Waits between two reads.
    fn pause(&self, pause: Duration);
}

const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const ROLE_LIST_ITEM: u32 = 32;
const STATE_SELECTED: u32 = 23;
const MATCH_ALL: i32 = 1;
const MATCH_ANY: i32 = 2;
const SORT_CANONICAL: u32 = 1;
/// How far above a selected item its list may sit; T3 Code wraps its items in a group.
const LIST_DEPTH: usize = 4;

/// An AT-SPI object: its bus name and path.
type Object = (String, OwnedObjectPath);
/// AT-SPI's `MatchRule`: states, attributes, roles and interfaces, each with how they match.
type MatchRule = (
    Vec<i32>,
    i32,
    HashMap<String, String>,
    i32,
    Vec<i32>,
    i32,
    Vec<String>,
    i32,
    bool,
);

/// The desktop's AT-SPI bus, opened on the first read and again after a read fails.
#[derive(Clone)]
pub(super) struct AtSpi {
    bus: Arc<Mutex<Option<Connection>>>,
}

impl AtSpi {
    pub(super) fn new() -> Self {
        Self {
            bus: Arc::new(Mutex::new(None)),
        }
    }

    fn bus(&self) -> Result<Connection, Unreadable> {
        let cached = self
            .bus
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(connection) = cached {
            return Ok(connection);
        }
        // Connect without the lock: a service that does not answer must not block `forget_bus`.
        let session = Connection::session().map_err(|_| Unreadable)?;
        let address: String = Proxy::new(&session, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus")
            .and_then(|a11y| a11y.call("GetAddress", &()))
            .map_err(|_| Unreadable)?;
        let connection = ConnectionBuilder::address(address.as_str())
            .and_then(ConnectionBuilder::build)
            .map_err(|_| Unreadable)?;
        *self.bus.lock().unwrap_or_else(PoisonError::into_inner) = Some(connection.clone());
        Ok(connection)
    }

    fn forget_bus(&self) {
        self.bus
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
    }
}

fn proxy<'a>(
    bus: &'a Connection,
    (name, path): &Object,
    interface: &'static str,
) -> Option<Proxy<'a>> {
    Proxy::new(bus, name.clone(), path.clone(), interface).ok()
}

fn property(bus: &Connection, object: &Object, name: &str) -> Option<OwnedValue> {
    proxy(bus, object, "org.freedesktop.DBus.Properties")?
        .call("Get", &(ACCESSIBLE, name))
        .ok()
}

fn name(bus: &Connection, object: &Object) -> Option<String> {
    String::try_from(property(bus, object, "Name")?).ok()
}

fn parent(bus: &Connection, object: &Object) -> Option<Object> {
    let value = property(bus, object, "Parent")?;
    let Value::Structure(parent) = &*value else {
        return None;
    };
    match parent.fields() {
        [Value::Str(name), Value::ObjectPath(path)] => {
            Some((name.to_string(), path.clone().into()))
        }
        _ => None,
    }
}

/// The application object on the bus whose process is `pid` or one of its children.
fn app_of(bus: &Connection, pid: u32) -> Option<Object> {
    let root = (
        "org.a11y.atspi.Registry".to_owned(),
        OwnedObjectPath::try_from("/org/a11y/atspi/accessible/root").ok()?,
    );
    let apps: Vec<Object> = proxy(bus, &root, ACCESSIBLE)?
        .call("GetChildren", &())
        .ok()?;
    apps.into_iter()
        .find(|(name, _)| connection_pid(bus, name).is_some_and(|process| belongs(process, pid)))
}

fn bit(index: u32, words: usize) -> Vec<i32> {
    let mut set = vec![0; words];
    set[(index / 32) as usize] = (1u32 << (index % 32)).cast_signed();
    set
}

/// Runs `read` on its own thread and gives up waiting after `timeout`; a read that never answers
/// blocks only its own thread, never the caller.
fn within<T: Send + 'static>(
    timeout: Duration,
    read: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(read());
    });
    rx.recv_timeout(timeout).ok()
}

impl Menus for AtSpi {
    fn selected(
        &self,
        pid: u32,
        list: &str,
        timeout: Duration,
    ) -> Result<Option<String>, Unreadable> {
        let this = self.clone();
        let list = list.to_owned();
        within(timeout, move || this.read_selected(pid, &list)).unwrap_or_else(|| {
            self.forget_bus();
            Err(Unreadable)
        })
    }

    fn pause(&self, pause: Duration) {
        std::thread::sleep(pause);
    }
}

impl AtSpi {
    fn read_selected(&self, pid: u32, list: &str) -> Result<Option<String>, Unreadable> {
        let bus = self.bus()?;
        let Some(app) = app_of(&bus, pid) else {
            self.forget_bus();
            return Err(Unreadable);
        };
        let rule: MatchRule = (
            bit(STATE_SELECTED, 2),
            MATCH_ALL,
            HashMap::new(),
            MATCH_ALL,
            bit(ROLE_LIST_ITEM, 4),
            MATCH_ANY,
            Vec::new(),
            MATCH_ALL,
            false,
        );
        let items: Vec<Object> = proxy(&bus, &app, "org.a11y.atspi.Collection")
            .ok_or(Unreadable)?
            .call("GetMatches", &(rule, SORT_CANONICAL, 0i32, true))
            .map_err(|_| Unreadable)?;
        Ok(items.iter().find_map(|item| {
            std::iter::successors(parent(&bus, item), |above| parent(&bus, above))
                .take(LIST_DEPTH)
                .any(|above| name(&bus, &above).as_deref() == Some(list))
                .then(|| name(&bus, item))?
        }))
    }
}

impl<R: CommandRunner> Hyprland<R> {
    /// Waits for `target`'s menu to select exactly `reference`, then presses Tab.
    pub(super) fn pick_reference(
        &self,
        target: &Window,
        reference: Reference,
    ) -> Result<Linking, HostError> {
        let found = offered(
            reference,
            |list, remaining| self.menus.selected(target.pid, list, remaining),
            |pause| self.menus.pause(pause),
        )
        .map_err(|Unreadable| {
            HostError::Unsupported(format!(
                "Thalvi can't read this app's pull request menu, so the number stays as text. {HINT}"
            ))
        })?;
        if !found {
            return Ok(Linking::NotOffered);
        }
        if self.active()? != *target {
            return Err(HostError::NothingTyped(
                "The window changed before Thalvi could link the pull request.".to_owned(),
            ));
        }
        let shortcut = format!(
            ",{},address:{}",
            self.key_named(Keysym::Tab, "Tab"),
            target.address
        );
        let reply = self
            .run
            .run("hyprctl", &["dispatch", "sendshortcut", &shortcut], None)
            .map_err(|error| match error {
                CommandError::NotInstalled(_) => tool(&error),
                CommandError::TimedOut(_) | CommandError::Failed { .. } => HostError::MaybePartial(
                    "Thalvi may or may not have picked the pull request. Check the window."
                        .to_owned(),
                ),
            })?;
        if reply.trim() != "ok" {
            return Err(HostError::NothingTyped(format!(
                "The desktop would not press Tab to link the pull request: {}.",
                reply.trim().trim_end_matches('.')
            )));
        }
        Ok(Linking::Linked)
    }
}

/// A menu that selects `item` in the app with this process, or can't be read.
#[cfg(test)]
pub(super) struct FakeMenu(pub(super) Result<Option<(u32, &'static str)>, Unreadable>);

#[cfg(test)]
impl Menus for FakeMenu {
    fn selected(
        &self,
        pid: u32,
        list: &str,
        _timeout: Duration,
    ) -> Result<Option<String>, Unreadable> {
        Ok(self.0?.and_then(|(owner, item)| {
            (owner == pid && list == "Pull requests").then(|| item.to_owned())
        }))
    }

    fn pause(&self, _pause: Duration) {}
}

/// A menu whose app never answers its first read, as a frozen app's would, and answers the next.
#[cfg(test)]
pub(super) struct FrozenMenu(AtomicUsize);

#[cfg(test)]
impl FrozenMenu {
    pub(super) fn new() -> Self {
        Self(AtomicUsize::new(0))
    }
}

#[cfg(test)]
impl Menus for FrozenMenu {
    fn selected(
        &self,
        pid: u32,
        list: &str,
        timeout: Duration,
    ) -> Result<Option<String>, Unreadable> {
        if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
            within(timeout, || {
                loop {
                    std::thread::park();
                }
            })
            .unwrap_or(Err(Unreadable))
        } else {
            Ok((pid == 7 && list == "Pull requests").then(|| "Open #1114 title".to_owned()))
        }
    }

    fn pause(&self, _pause: Duration) {}
}

#[cfg(test)]
mod tests {
    use super::super::tests::{commands, desktop, row, window};
    use super::*;
    use crate::host::References;

    #[test]
    fn tab_picks_a_pull_request_only_once_its_window_selects_it_in_front() {
        let tab = "hyprctl dispatch sendshortcut ,code:23,address:0x1";
        let unreadable = Err(HostError::Unsupported(format!(
            "Thalvi can't read this app's pull request menu, so the number stays as text. {HINT}"
        )));
        for (shows, active, linked, pressed) in [
            (Ok(Some(7)), "0x1", Ok(Linking::Linked), true),
            (Ok(Some(8)), "0x1", Ok(Linking::NotOffered), false),
            (Err(Unreadable), "0x1", unreadable, false),
            (
                Ok(Some(7)),
                "0x2",
                Err(HostError::NothingTyped(
                    "The window changed before Thalvi could link the pull request.".to_owned(),
                )),
                false,
            ),
        ] {
            let mut host = desktop(
                vec![row("0x1", 7, "t3", 0), row("0x2", 9, "other", 1)],
                active,
                active,
            );
            host.menus = Box::new(FakeMenu(
                shows.map(|owner| owner.map(|pid| (pid, "Open #1114 title"))),
            ));
            let reference = Reference {
                kind: References::T3PullRequest,
                number: 1114,
            };
            let picked = host.pick_reference(&window("0x1", 7, "t3"), reference);
            assert_eq!(picked, linked, "{shows:?}");
            assert_eq!(
                commands(&host).iter().any(|c| c == tab),
                pressed,
                "{shows:?}"
            );
        }
    }

    /// Runs one paste on its own thread, failing when it does not end within `limit`; returns the
    /// host for the next paste.
    fn paste_within(
        host: Hyprland<super::super::super::command::fakes::FakeRunner>,
        target: Window,
        limit: Duration,
    ) -> (
        Hyprland<super::super::super::command::fakes::FakeRunner>,
        Result<Linking, HostError>,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let picked = host.pick_reference(
                &target,
                Reference {
                    kind: References::T3PullRequest,
                    number: 1114,
                },
            );
            let _ = tx.send((host, picked));
        });
        rx.recv_timeout(limit)
            .expect("paste did not end within the limit")
    }

    #[test]
    fn a_frozen_app_ends_the_paste_within_the_limit_and_the_next_paste_works() {
        let mut host = desktop(vec![row("0x1", 7, "t3", 0)], "0x1", "0x1");
        host.menus = Box::new(FrozenMenu::new());
        let target = window("0x1", 7, "t3");

        let started = std::time::Instant::now();
        let (back, picked) = paste_within(host, target.clone(), Duration::from_secs(4));
        let elapsed = started.elapsed();
        host = back;

        assert!(
            elapsed < Duration::from_secs(4),
            "paste took {elapsed:?}, past the 3 s limit"
        );
        assert_eq!(
            picked,
            Err(HostError::Unsupported(format!(
                "Thalvi can't read this app's pull request menu, so the number stays as text. {HINT}"
            )))
        );

        let (_back, picked) = paste_within(host, target, Duration::from_secs(4));
        assert_eq!(picked, Ok(Linking::Linked));
    }
}
