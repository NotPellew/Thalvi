// The screen lock, followed by a thread of its own: Hyprland tells a Wayland client, and GNOME Shell its logind session.
#include "desktop.h"
#include "generated/hyprland-lock-notify-v1.h"
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <string.h>
#include <systemd/sd-bus.h>

#define LOGIND "org.freedesktop.login1"
#define SESSION "org.freedesktop.login1.Session"

static atomic_uint changes;  // Odd while the screen is locked.

// Only one thread calls this.
static void set_locked(bool locked) {
    if ((atomic_load(&changes) % 2 != 0) != locked) atomic_fetch_add(&changes, 1);
}

uint32_t thalvi_screen_changes(void) {
    return atomic_load(&changes);
}

static void start(void *(*follow)(void *)) {
    pthread_t thread;
    sigset_t all, before;
    // The app takes the signals that end it (`tray_linux.c`).
    sigfillset(&all);
    pthread_sigmask(SIG_SETMASK, &all, &before);
    if (pthread_create(&thread, nullptr, follow, nullptr) == 0) pthread_detach(thread);
    pthread_sigmask(SIG_SETMASK, &before, nullptr);
}

// --- Hyprland. It tells at once when the screen is locked already.

static struct hyprland_lock_notifier_v1 *notifier;

static void on_locked(void *, struct hyprland_lock_notification_v1 *) {
    set_locked(true);
}

static void on_unlocked(void *, struct hyprland_lock_notification_v1 *) {
    set_locked(false);
}

static const struct hyprland_lock_notification_v1_listener LOCK = {.locked = on_locked, .unlocked = on_unlocked};

static void on_global(void *, struct wl_registry *registry, uint32_t name, const char *interface, uint32_t) {
    if (strcmp(interface, hyprland_lock_notifier_v1_interface.name) == 0)
        notifier = wl_registry_bind(registry, name, &hyprland_lock_notifier_v1_interface, 1);
}

static void on_global_remove(void *, struct wl_registry *, uint32_t) {}

static const struct wl_registry_listener REGISTRY = {.global = on_global, .global_remove = on_global_remove};

static void *follow_hyprland(void *) {
    struct wl_display *display = wl_display_connect(nullptr);
    if (!display) return nullptr;
    wl_registry_add_listener(wl_display_get_registry(display), &REGISTRY, nullptr);
    if (wl_display_roundtrip(display) >= 0 && notifier) {
        hyprland_lock_notification_v1_add_listener(hyprland_lock_notifier_v1_get_lock_notification(notifier), &LOCK, nullptr);
        while (wl_display_dispatch(display) >= 0) {}
    }
    wl_display_disconnect(display);
    return nullptr;
}

void hyprland_screen_watch(void) {
    start(follow_hyprland);
}

// --- GNOME.

static void ask(sd_bus *bus, const char *session) {
    int locked = 0;
    if (sd_bus_get_property_trivial(bus, LOGIND, session, SESSION, "LockedHint", nullptr, 'b', &locked) >= 0) set_locked(locked != 0);
}

// Whatever changed about the session, the lock is asked for.
static int on_session_changed(sd_bus_message *, void *stale, sd_bus_error *) {
    *(bool *)stale = true;
    return 0;
}

static void *follow_gnome(void *) {
    sd_bus *bus = nullptr;
    sd_bus_message *reply = nullptr;
    const char *path = nullptr;
    bool stale = true;
    // The user's own graphical session, also for an app that its service manager started.
    if (sd_bus_open_system(&bus) >= 0
        && sd_bus_call_method(bus, LOGIND, "/org/freedesktop/login1", LOGIND ".Manager", "GetSession", nullptr, &reply, "s", "auto") >= 0
        && sd_bus_message_read(reply, "o", &path) >= 0
        && sd_bus_match_signal(bus, nullptr, LOGIND, path, "org.freedesktop.DBus.Properties", "PropertiesChanged", on_session_changed, &stale) >= 0) {
        int err = 0;
        while (err >= 0) {
            if (stale) {
                stale = false;
                ask(bus, path);
            }
            err = sd_bus_process(bus, nullptr);
            if (err == 0 && !stale) err = sd_bus_wait(bus, UINT64_MAX);
        }
    }
    sd_bus_message_unref(reply);
    sd_bus_flush_close_unref(bus);
    return nullptr;
}

void gnome_screen_watch(void) {
    start(follow_gnome);
}
