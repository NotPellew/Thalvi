//! The screen lock as Hyprland and GNOME report it.

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::{Connection, Dispatch, QueueHandle};
use zbus::blocking::{Connection as Bus, Proxy};
use zbus::zvariant::OwnedObjectPath;

use self::protocol::hyprland_lock_notification_v1::{self, HyprlandLockNotificationV1};
use self::protocol::hyprland_lock_notifier_v1::{self, HyprlandLockNotifierV1};
use crate::host::HostError;

/// Generated from Hyprland's own description of the protocol, in the crate's `protocols` folder.
mod protocol {
    use wayland_client;

    mod interfaces {
        use wayland_client::backend as wayland_backend;

        wayland_scanner::generate_interfaces!("protocols/hyprland-lock-notify-v1.xml");
    }
    use self::interfaces::{
        HYPRLAND_LOCK_NOTIFICATION_V1_INTERFACE, HYPRLAND_LOCK_NOTIFIER_V1_INTERFACE,
    };

    wayland_scanner::generate_client_code!("protocols/hyprland-lock-notify-v1.xml");
}

fn unreported(cause: impl std::fmt::Display) -> HostError {
    HostError::Unsupported(format!(
        "The desktop does not report the screen lock: {cause}."
    ))
}

/// Calls `on_change` at each lock and unlock, and at once when the screen is locked already.
/// Returns why Hyprland does not report them, or no longer does.
pub(super) fn hyprland(on_change: &dyn Fn(bool)) -> HostError {
    let follow = || -> Result<(), Box<dyn std::error::Error>> {
        let conn = Connection::connect_to_env()?;
        let (globals, mut events) = registry_queue_init::<Changes>(&conn)?;
        let queue = events.handle();
        let notifier: HyprlandLockNotifierV1 = globals.bind(&queue, 1..=1, ())?;
        notifier.get_lock_notification(&queue, ());
        let mut changes = Changes(Vec::new());
        loop {
            events.blocking_dispatch(&mut changes)?;
            changes.0.drain(..).for_each(on_change);
        }
    };
    match follow() {
        Ok(()) => unreported("the session ended"),
        Err(cause) => unreported(cause),
    }
}

/// As [`hyprland`], from the lock state GNOME Shell gives its logind session.
pub(super) fn gnome(on_change: &dyn Fn(bool)) -> HostError {
    let follow = || -> zbus::Result<()> {
        let bus = Bus::system()?;
        let logind = "org.freedesktop.login1";
        let manager = Proxy::new(
            &bus,
            logind,
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
        )?;
        // The user's own graphical session, also for an app its service manager started.
        let session: OwnedObjectPath = manager.call("GetSession", &("auto",))?;
        let session = Proxy::new(&bus, logind, session, "org.freedesktop.login1.Session")?;
        let changes = session.receive_property_changed::<bool>("LockedHint");
        let mut locked = false;
        let mut follow = |now: bool| {
            if std::mem::replace(&mut locked, now) != now {
                on_change(now);
            }
        };
        follow(session.get_property("LockedHint")?);
        for change in changes {
            follow(change.get()?);
        }
        Ok(())
    };
    match follow() {
        Ok(()) => unreported("the session ended"),
        Err(cause) => unreported(cause),
    }
}

/// The locks and unlocks Hyprland reported and nobody was told of, oldest first.
struct Changes(Vec<bool>);

impl Dispatch<HyprlandLockNotificationV1, ()> for Changes {
    fn event(
        changes: &mut Self,
        _: &HyprlandLockNotificationV1,
        event: hyprland_lock_notification_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        changes.0.push(matches!(
            event,
            hyprland_lock_notification_v1::Event::Locked
        ));
    }
}

impl Dispatch<HyprlandLockNotifierV1, ()> for Changes {
    fn event(
        _: &mut Self,
        _: &HyprlandLockNotifierV1,
        _: hyprland_lock_notifier_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Changes {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
