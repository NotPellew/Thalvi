// The session's bus, on a thread of its own so that nobody there can hold up the app: it serves the tray
// (`tray_linux.c`) and knows whether the desktop uses dark colours. A bus that goes away is joined again.
#include "bus_linux.h"
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdint.h>
#include <string.h>
#include <sys/eventfd.h>
#include <time.h>
#include <unistd.h>

enum { RETRY_MS = 5000, RETRY_AT_MOST_MS = 60000, CLOSE_S = 2 };
// What the desktop portal calls the colours a user prefers; 0 is no preference and 2 is light.
enum { PREFERS_DARK = 1 };

#define PORTAL "org.freedesktop.portal.Desktop"
#define PORTAL_PATH "/org/freedesktop/portal/desktop"
#define PORTAL_SETTINGS "org.freedesktop.portal.Settings"
#define COLORS "org.freedesktop.appearance"
#define COLOR_SCHEME "color-scheme"

static pthread_t thread;
static int wake = -1;
static atomic_bool closing;
// What the desktop said last, and dark until it says anything.
static atomic_int dark = 1;
// Right after a login the portal can fail for minutes, and it sends no signal once it works. So a failed question is asked again,
// at this time (0 for never) and after a pause that doubles. Only the bus's thread uses these.
static uint64_t ask_at_ms;
static int pause_ms;

static uint64_t now_ms(void) {
    struct timespec clock;
    clock_gettime(CLOCK_MONOTONIC, &clock);
    return (uint64_t)clock.tv_sec * 1000 + (uint64_t)clock.tv_nsec / 1000000;
}

static int on_colors(sd_bus_message *reply, void *, sd_bus_error *) {
    uint32_t scheme;
    // The portal wraps its answer twice.
    if (!sd_bus_message_is_method_error(reply, nullptr) && sd_bus_message_read(reply, "v", "v", "u", &scheme) > 0) {
        atomic_store(&dark, scheme == PREFERS_DARK);
        return 0;
    }
    ask_at_ms = now_ms() + (uint64_t)pause_ms;
    pause_ms = pause_ms * 2 < RETRY_AT_MOST_MS ? pause_ms * 2 : RETRY_AT_MOST_MS;
    return 0;
}

static int on_colors_changed(sd_bus_message *signal, void *, sd_bus_error *) {
    const char *group, *key;
    uint32_t scheme;
    if (sd_bus_message_read(signal, "ss", &group, &key) > 0 && strcmp(key, COLOR_SCHEME) == 0 && sd_bus_message_read(signal, "v", "u", &scheme) > 0)
        atomic_store(&dark, scheme == PREFERS_DARK);
    return 0;
}

static int ask_colors(sd_bus *bus) {
    ask_at_ms = 0;
    return sd_bus_call_method_async(bus, nullptr, PORTAL, PORTAL_PATH, PORTAL_SETTINGS, "Read", on_colors, nullptr,
        "ss", COLORS, COLOR_SCHEME);
}

static int follow_colors(sd_bus *bus) {
    pause_ms = RETRY_MS;
    int err = sd_bus_add_match_async(bus, nullptr, "type='signal',sender='" PORTAL "',path='" PORTAL_PATH "',"
        "interface='" PORTAL_SETTINGS "',member='SettingChanged',arg0='" COLORS "'", on_colors_changed, nullptr, nullptr);
    return err < 0 ? err : ask_colors(bus);
}

void bus_wait(sd_bus *bus, int bell, int idle_ms) {
    struct pollfd wanted[] = {{.fd = bell, .events = POLLIN}, {.fd = -1}};
    int timeout = idle_ms;
    uint64_t due;
    if (bus) {
        wanted[1] = (struct pollfd){.fd = sd_bus_get_fd(bus), .events = (short)sd_bus_get_events(bus)};
        if (sd_bus_get_timeout(bus, &due) >= 0 && due != UINT64_MAX) {
            struct timespec clock;
            clock_gettime(CLOCK_MONOTONIC, &clock);
            uint64_t now = (uint64_t)clock.tv_sec * 1000000 + (uint64_t)clock.tv_nsec / 1000;
            int left = due > now ? (int)((due - now) / 1000 + 1) : 0;
            if (timeout < 0 || left < timeout) timeout = left;
        }
    }
    eventfd_t rung;
    if (poll(wanted, 2, timeout) > 0 && wanted[0].revents) eventfd_read(bell, &rung);
}

static void *run(void *) {
    sd_bus *bus = nullptr;
    while (!atomic_load(&closing)) {
        bool fresh = !bus;
        int err = 0;
        if (fresh) {
            err = sd_bus_open_user(&bus);
            if (err >= 0) err = follow_colors(bus);
        } else if (ask_at_ms && now_ms() >= ask_at_ms) {
            err = ask_colors(bus);
        }
        if (err >= 0) err = tray_serve(bus, fresh);
        while (err >= 0 && (err = sd_bus_process(bus, nullptr)) > 0) {}
        if (err < 0) bus = sd_bus_close_unref(bus);
        // Until it is time to try the bus or the question again.
        int idle_ms = bus ? -1 : RETRY_MS;
        if (bus && ask_at_ms) {
            uint64_t now = now_ms();
            idle_ms = ask_at_ms > now ? (int)(ask_at_ms - now) : 0;
        }
        bus_wait(bus, wake, idle_ms);
    }
    // A panel drops the icon of a program that leaves the bus.
    sd_bus_close_unref(bus);
    return nullptr;
}

bool bus_start(void) {
    if (wake >= 0) return true;
    wake = eventfd(0, EFD_CLOEXEC | EFD_NONBLOCK);
    if (wake < 0) return false;
    // The app's signals are for its own threads.
    sigset_t all, before;
    sigfillset(&all);
    pthread_sigmask(SIG_SETMASK, &all, &before);
    int err = pthread_create(&thread, nullptr, run, nullptr);
    pthread_sigmask(SIG_SETMASK, &before, nullptr);
    if (err == 0) return true;
    close(wake);
    wake = -1;
    return false;
}

void bus_wake(void) {
    eventfd_write(wake, 1);
}

void bus_stop(void) {
    if (wake < 0) return;
    atomic_store(&closing, true);
    bus_wake();
    struct timespec end;
    clock_gettime(CLOCK_REALTIME, &end);
    end.tv_sec += CLOSE_S;
    pthread_timedjoin_np(thread, nullptr, &end);
}

// Whether the desktop uses dark colours: 1 or 0, as far as it said until now.
int32_t thalvi_overlay_dark(void) {
    return bus_start() && atomic_load(&dark);
}
