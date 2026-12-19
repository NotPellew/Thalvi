//! Picks a pull request from an app's open menu over AT-SPI, only once the menu shows it selected.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use xkbcommon::xkb::Keysym;
use zbus::blocking::connection::Builder as ConnectionBuilder;
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use super::field::{HINT, belongs, connection_pid};
use super::{Hyprland, Window};
use crate::host::command::{CommandError, CommandRunner, tool};
use crate::host::{HostError, Linking, offered};

/// The app's accessibility tree could not be reached, so no menu can be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Unreadable;

/// Reads apps' menus.
pub(super) trait Menus: Send + Sync {
    /// The name of the selected item in the list named `list`, in the app that owns process `pid`.
    ///
    /// # Errors
    /// [`Unreadable`] when the accessibility bus or the app's tree can't be reached.
    fn selected(&self, pid: u32, list: &str) -> Result<Option<String>, Unreadable>;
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
type Reference = (String, OwnedObjectPath);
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
pub(super) struct AtSpi {
    bus: Mutex<Option<Connection>>,
}

impl AtSpi {
    pub(super) fn new() -> Self {
        Self {
            bus: Mutex::new(None),
        }
    }

    fn bus(&self) -> Result<Connection, Unreadable> {
        let mut bus = self.bus.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(connection) = bus.as_ref() {
            return Ok(connection.clone());
        }
        let session = Connection::session().map_err(|_| Unreadable)?;
        let address: String = Proxy::new(&session, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus")
            .and_then(|a11y| a11y.call("GetAddress", &()))
            .map_err(|_| Unreadable)?;
        let connection = ConnectionBuilder::address(address.as_str())
            .and_then(ConnectionBuilder::build)
            .map_err(|_| Unreadable)?;
        *bus = Some(connection.clone());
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
    (name, path): &Reference,
    interface: &'static str,
) -> Option<Proxy<'a>> {
    Proxy::new(bus, name.clone(), path.clone(), interface).ok()
}

fn property(bus: &Connection, object: &Reference, name: &str) -> Option<OwnedValue> {
    proxy(bus, object, "org.freedesktop.DBus.Properties")?
        .call("Get", &(ACCESSIBLE, name))
        .ok()
}

fn name(bus: &Connection, object: &Reference) -> Option<String> {
    String::try_from(property(bus, object, "Name")?).ok()
}

fn parent(bus: &Connection, object: &Reference) -> Option<Reference> {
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
fn app_of(bus: &Connection, pid: u32) -> Option<Reference> {
    let root = (
        "org.a11y.atspi.Registry".to_owned(),
        OwnedObjectPath::try_from("/org/a11y/atspi/accessible/root").ok()?,
    );
    let apps: Vec<Reference> = proxy(bus, &root, ACCESSIBLE)?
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

impl Menus for AtSpi {
    fn selected(&self, pid: u32, list: &str) -> Result<Option<String>, Unreadable> {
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
        let items: Vec<Reference> = proxy(&bus, &app, "org.a11y.atspi.Collection")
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

    fn pause(&self, pause: Duration) {
        std::thread::sleep(pause);
    }
}

impl<R: CommandRunner> Hyprland<R> {
    /// Waits for `target`'s pull request menu to select exactly #`number`, then presses Tab.
    pub(super) fn pick_reference(
        &self,
        target: &Window,
        number: u32,
    ) -> Result<Linking, HostError> {
        let found = offered(
            number,
            |list| self.menus.selected(target.pid, list),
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

/// A menu that selects `item` from read number `after` on, counting reads, or can't be read.
#[cfg(test)]
pub(super) struct FakeMenu {
    pub(super) shows: Result<Option<(usize, u32, &'static str)>, Unreadable>,
    pub(super) reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

#[cfg(test)]
impl Menus for FakeMenu {
    fn selected(&self, pid: u32, list: &str) -> Result<Option<String>, Unreadable> {
        let reads = self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        Ok(self.shows?.and_then(|(after, owner, item)| {
            (reads >= after && owner == pid && list == crate::host::PULL_REQUESTS)
                .then(|| item.to_owned())
        }))
    }

    fn pause(&self, _pause: Duration) {}
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::super::tests::{commands, desktop, row, window};
    use super::*;

    #[test]
    fn tab_picks_a_pull_request_only_once_its_menu_selects_exactly_that_one() {
        let tab = "hyprctl dispatch sendshortcut ,code:23,address:0x1";
        let unreadable = Err(HostError::Unsupported(format!(
            "Thalvi can't read this app's pull request menu, so the number stays as text. {HINT}"
        )));
        for (shows, active, linked, pressed, reads) in [
            (
                Ok(Some((3, 7, "Merged #1114 test(desktop): a bench"))),
                "0x1",
                Ok(Linking::Linked),
                true,
                3,
            ),
            (
                Ok(Some((1, 7, "Open #11140 other"))),
                "0x1",
                Ok(Linking::NotOffered),
                false,
                60,
            ),
            (
                Ok(Some((1, 8, "Open #1114 in another app"))),
                "0x1",
                Ok(Linking::NotOffered),
                false,
                60,
            ),
            (Ok(None), "0x1", Ok(Linking::NotOffered), false, 60),
            (Err(Unreadable), "0x1", unreadable, false, 1),
            (
                Ok(Some((1, 7, "Open #1114 title"))),
                "0x2",
                Err(HostError::NothingTyped(
                    "The window changed before Thalvi could link the pull request.".to_owned(),
                )),
                false,
                1,
            ),
        ] {
            let mut host = desktop(
                vec![row("0x1", 7, "t3", 0), row("0x2", 9, "other", 1)],
                active,
                active,
            );
            let counted = Arc::new(AtomicUsize::new(0));
            host.menus = Box::new(FakeMenu {
                shows,
                reads: Arc::clone(&counted),
            });
            let target = window("0x1", 7, "t3");
            assert_eq!(host.pick_reference(&target, 1114), linked, "{shows:?}");
            let commands = commands(&host);
            assert_eq!(
                commands.iter().any(|command| command == tab),
                pressed,
                "{commands:?}"
            );
            assert!(
                !commands.iter().any(|command| command.contains("Return")),
                "{commands:?}"
            );
            assert_eq!(counted.load(Ordering::SeqCst), reads, "{shows:?}");
        }
    }
}
