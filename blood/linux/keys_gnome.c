// The user's keys on GNOME, through the desktop portal's `GlobalShortcuts`: GNOME asks the user once which keys to give, and then
// reports each press, its repeats and most releases. What those mean is up to `gnome_keys.blood`. A thread of its own talks to
// the portal, so that nothing there holds up the app and every event gets the time it came. All other calls come from one thread.
#include "desktop.h"
#include "gnome.h"
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/eventfd.h>
#include <sys/wait.h>
#include <systemd/sd-bus.h>
#include <time.h>
#include <unistd.h>

// The id GNOME files the keys under, which must be the name of a menu entry: the one that `package/linux/install` makes. The
// released Thalvi has "thalvi", so that GNOME keeps the keys of both apart.
#define APP_ID "thalvi-blood"

#define PORTAL "org.freedesktop.portal.Desktop"
#define PORTAL_PATH "/org/freedesktop/portal/desktop"
#define SHORTCUTS "org.freedesktop.portal.GlobalShortcuts"
// The portal's GNOME half, a process of its own that holds the keys.
#define GNOME_PORTAL "org.freedesktop.impl.portal.desktop.gnome"

enum { ROWS = 64, ID = 64, EVENTS = 8192, TEXT = 16384, NOTES = 131072, OTHERS = 32 };
// The portal answers each call at once; only what the user decides takes longer, and that has no limit here.
enum { CALL_MS = 10000 };

// How the keys stand, and the numbers of events that are no keys. The same as in `portal_keys.blood`.
typedef enum { IDLE = 1, ASKING, GRANTED, REFUSED, MISSING, NOT_READY, UNLISTED, GONE, CLOSED, FAILED } stand_t;
enum { STAND_CHANGED = 1001, NOTED = 1002, OTHER_LEFT = 1003 };

typedef struct {
    int32_t what;   // As `key_next` returns it.
    uint64_t clock; // GNOME's own time in milliseconds.
    int64_t came;
} event_t;

// What the thread has for the app.
static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static struct {
    event_t events[EVENTS];
    uint32_t first, length;
    stand_t stand;
    char text[TEXT];    // A line for each key that GNOME gave, or why it gave none.
    char keyboard[1024], notes[NOTES];  // What `look` found last about the keyboard alone, and about everything.
} shared = {.stand = IDLE};
static event_t last;

// The thread's own.
static pthread_t thread;
static bool running;
static atomic_bool stopping;
static int wake = -1;
static struct {
    sd_bus *bus;
    char rows[TEXT];  // An id, what the key does and the suggested key, with tabs between them, a line each.
    char ids[ROWS][ID];
    int64_t down_at[ROWS];  // When each key was last reported down; 0 when it came up since.
    uint32_t count;
    char session[256], request[256];
    stand_t stand;
    bool binding;      // The session is there, and the keys are asked for.
    int64_t deadline;  // When the portal must have answered; 0 while it is the user's turn.
    char others[OTHERS][32];  // Programs that had a session of the portal when the keys were given.
    uint32_t others_count;
    pid_t child;       // Reads GNOME's settings; 0 when none does.
    int child_out;
    bool child_all, all_wanted;
    char read[NOTES];
    size_t filled;
} ours;

static int64_t now_ms(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (int64_t)now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

static void report(int32_t what, uint64_t clock) {
    pthread_mutex_lock(&lock);
    if (shared.length == EVENTS) {
        shared.first = (shared.first + 1) % EVENTS;
        shared.length--;
    }
    shared.events[(shared.first + shared.length++) % EVENTS] = (event_t){what, clock, now_ms()};
    pthread_mutex_unlock(&lock);
}

static void tell(stand_t stand, const char *text) {
    ours.stand = stand;
    ours.deadline = 0;
    pthread_mutex_lock(&lock);
    shared.stand = stand;
    snprintf(shared.text, sizeof shared.text, "%s", text);
    pthread_mutex_unlock(&lock);
    report(STAND_CHANGED, 0);
}

static bool is_over(void) {
    return ours.stand != ASKING && ours.stand != GRANTED;
}

// --- GNOME's settings: how keys repeat, and what else has a key. GNOME itself gives one key to two apps without a word, and then
// only the first gets it.

#define KEYBOARD "org.gnome.desktop.peripherals.keyboard"
#define GIVEN "org.gnome.settings-daemon.global-shortcuts"
#define MEDIA "org.gnome.settings-daemon.plugins.media-keys"

static const char ALL[] =
    "set -f; words() { tr -d \"[],'\" | sed 's/^@as//'; }\n"
    "for s in " KEYBOARD " org.gnome.desktop.wm.keybindings org.gnome.mutter.keybindings org.gnome.mutter.wayland.keybindings"
    " org.gnome.shell.keybindings " MEDIA "; do gsettings list-recursively $s; done\n"
    "for p in $(gsettings get " MEDIA " custom-keybindings | words); do"
    " echo \"custom $(gsettings get " MEDIA ".custom-keybinding:$p binding)\"; done\n"
    "for a in $(gsettings get " GIVEN " applications | words); do"
    " echo \"app $a $(gsettings get " GIVEN ".application:/org/gnome/settings-daemon/global-shortcuts/$a/ shortcuts)\"; done";

static void look(bool all) {
    if (ours.child) {
        ours.all_wanted |= all && !ours.child_all;
        return;
    }
    int ends[2];
    if (pipe2(ends, O_CLOEXEC) != 0) return;
    // Only this end: `gsettings` loses what it writes into a full pipe that does not block.
    fcntl(ends[0], F_SETFL, O_NONBLOCK);
    char *whole[] = {"sh", "-c", (char *)ALL, nullptr}, *keyboard[] = {"gsettings", "list-recursively", KEYBOARD, nullptr};
    posix_spawn_file_actions_t files;
    posix_spawnattr_t how;
    sigset_t none;
    sigemptyset(&none);
    posix_spawn_file_actions_init(&files);
    posix_spawn_file_actions_addopen(&files, STDIN_FILENO, "/dev/null", O_RDONLY, 0);
    posix_spawn_file_actions_adddup2(&files, ends[1], STDOUT_FILENO);
    posix_spawn_file_actions_addopen(&files, STDERR_FILENO, "/dev/null", O_WRONLY, 0);
    posix_spawnattr_init(&how);
    posix_spawnattr_setsigmask(&how, &none);
    posix_spawnattr_setpgroup(&how, 0);
    posix_spawnattr_setflags(&how, POSIX_SPAWN_SETSIGMASK | POSIX_SPAWN_SETPGROUP);
    char **command = all ? whole : keyboard;
    if (posix_spawnp(&ours.child, command[0], &files, &how, command, environ) != 0) ours.child = 0;
    posix_spawnattr_destroy(&how);
    posix_spawn_file_actions_destroy(&files);
    close(ends[1]);
    ours.child_out = ends[0];
    ours.child_all = all;
    ours.filled = all ? (size_t)sprintf(ours.read, "others %u\n", ours.others_count) : 0;
    if (!ours.child) close(ends[0]);
}

static void end_child(void) {
    if (!ours.child) return;
    close(ours.child_out);
    kill(-ours.child, SIGKILL);
    while (waitpid(ours.child, nullptr, 0) < 0 && errno == EINTR) {}
    ours.child = 0;
}

static void read_child(void) {
    while (ours.child) {
        ssize_t got = read(ours.child_out, ours.read + ours.filled, sizeof ours.read - 1 - ours.filled);
        if (got < 0 && (errno == EINTR)) continue;
        if (got < 0 && errno == EAGAIN) return;
        if (got > 0) {
            ours.filled += (size_t)got;
            continue;
        }
        ours.read[ours.filled] = 0;
        end_child();
        pthread_mutex_lock(&lock);
        // Everything has the keyboard in it.
        if (ours.child_all) *shared.keyboard = 0;
        if (ours.child_all) memcpy(shared.notes, ours.read, ours.filled + 1);
        else snprintf(shared.keyboard, sizeof shared.keyboard, "%s", ours.read);
        pthread_mutex_unlock(&lock);
        report(NOTED, 0);
        if (ours.all_wanted) {
            ours.all_wanted = false;
            look(true);
        }
    }
}

// --- The portal.

// Ends the session. `lost`: the portal ended it, or is gone itself. Its GNOME half may live on and keep the keys then, so that the
// next session would be granted them and never hear a press.
static void leave(bool lost) {
    if (*ours.session) {
        sd_bus_message *call = nullptr;
        if (sd_bus_message_new_method_call(ours.bus, &call, lost ? GNOME_PORTAL : PORTAL, ours.session,
                lost ? "org.freedesktop.impl.portal.Session" : "org.freedesktop.portal.Session", "Close") >= 0) {
            // Nobody is to be started for this.
            sd_bus_message_set_auto_start(call, false);
            sd_bus_message_set_expect_reply(call, false);
            sd_bus_send(ours.bus, call, nullptr);
        }
        sd_bus_message_unref(call);
    }
    *ours.session = *ours.request = 0;
}

// Why a call failed. `registering`: it was the one that names this app.
static void fail(const sd_bus_error *error, bool registering) {
    static const char *const NONE[] = {SD_BUS_ERROR_UNKNOWN_INTERFACE, SD_BUS_ERROR_UNKNOWN_METHOD, SD_BUS_ERROR_SERVICE_UNKNOWN, SD_BUS_ERROR_NAME_HAS_NO_OWNER};
    static const char *const LATE[] = {SD_BUS_ERROR_NO_REPLY, SD_BUS_ERROR_TIMEOUT, SD_BUS_ERROR_DISCONNECTED, SD_BUS_ERROR_UNKNOWN_OBJECT,
        "org.freedesktop.DBus.Error.TimedOut"};
    const char *message = error && error->message ? error->message : "";
    char text[300];
    snprintf(text, sizeof text, "%s", *message ? message : error && error->name ? error->name : "it did not say why");
    // Right after a login its object may not be on the bus yet.
    if (strncmp(message, "Object does not exist", 21) == 0) return tell(NOT_READY, "");
    for (size_t i = 0; i < sizeof LATE / sizeof *LATE; i++) {
        if (sd_bus_error_has_name(error, LATE[i])) return tell(NOT_READY, "");
    }
    for (size_t i = 0; i < sizeof NONE / sizeof *NONE; i++) {
        if (sd_bus_error_has_name(error, NONE[i])) return tell(MISSING, "");
    }
    tell(registering ? UNLISTED : FAILED, text);
}

// Begins a call whose real answer is a signal that follows it. To be finished with `send_request`.
static sd_bus_message *new_request(const char *method) {
    static unsigned int requests;
    sd_bus_message *call = nullptr;
    const char *own = "";
    char sender[64];
    sd_bus_get_unique_name(ours.bus, &own);
    snprintf(sender, sizeof sender, "%s", *own == ':' ? own + 1 : own);
    for (char *dot = sender; (dot = strchr(dot, '.'));) *dot = '_';
    snprintf(ours.request, sizeof ours.request, PORTAL_PATH "/request/%s/thalvi_blood_%u", sender, requests++);
    sd_bus_message_new_method_call(ours.bus, &call, PORTAL, PORTAL_PATH, SHORTCUTS, method);
    return call;
}

static int on_called(sd_bus_message *reply, void *, sd_bus_error *) {
    if (!is_over() && sd_bus_message_is_method_error(reply, nullptr)) fail(sd_bus_message_get_error(reply), false);
    return 0;
}

static void send_request(sd_bus_message *call, int err) {
    if (err >= 0) err = sd_bus_call_async(ours.bus, nullptr, call, on_called, nullptr, (uint64_t)CALL_MS * 1000);
    sd_bus_message_unref(call);
    if (err < 0) tell(FAILED, strerror(-err));
}

static void create_session(void) {
    sd_bus_message *call = new_request("CreateSession");
    ours.deadline = now_ms() + CALL_MS;
    send_request(call, sd_bus_message_append(call, "a{sv}", 2, "handle_token", "s", strrchr(ours.request, '/') + 1,
        "session_handle_token", "s", "thalvi_blood_keys"));
}

static void bind_keys(void) {
    sd_bus_message *call = new_request("BindShortcuts");
    char rows[TEXT], *rest = rows;
    strcpy(rows, ours.rows);
    ours.binding = true;
    ours.deadline = 0;
    int err = sd_bus_message_append(call, "o", ours.session);
    if (err >= 0) err = sd_bus_message_open_container(call, 'a', "(sa{sv})");
    for (char *line; err >= 0 && (line = strsep(&rest, "\n"));) {
        const char *id = strsep(&line, "\t"), *what = strsep(&line, "\t"), *key = line;
        if (!what || !key) continue;
        err = *key ? sd_bus_message_append(call, "(sa{sv})", id, 2, "description", "s", what, "preferred_trigger", "s", key)
            : sd_bus_message_append(call, "(sa{sv})", id, 1, "description", "s", what);
    }
    if (err >= 0) err = sd_bus_message_close_container(call);
    // There is no window to put the dialog over.
    if (err >= 0) err = sd_bus_message_append(call, "sa{sv}", "", 1, "handle_token", "s", strrchr(ours.request, '/') + 1);
    send_request(call, err);
}

// Reads `a(sa{sv})` into `out`, a line for each: the id, a tab, and what to press in the user's language.
static void read_granted(sd_bus_message *m, char out[TEXT]) {
    size_t used = 0;
    *out = 0;
    sd_bus_message_enter_container(m, 'a', "(sa{sv})");
    while (sd_bus_message_enter_container(m, 'r', "sa{sv}") > 0) {
        const char *id = "", *key, *trigger = "";
        sd_bus_message_read(m, "s", &id);
        sd_bus_message_enter_container(m, 'a', "{sv}");
        while (sd_bus_message_enter_container(m, 'e', "sv") > 0) {
            sd_bus_message_read(m, "s", &key);
            if (strcmp(key, "trigger_description") != 0 || sd_bus_message_read(m, "v", "s", &trigger) < 0) sd_bus_message_skip(m, "v");
            sd_bus_message_exit_container(m);
        }
        sd_bus_message_exit_container(m);
        sd_bus_message_exit_container(m);
        int length = snprintf(out + used, TEXT - used, "%s\t%s\n", id, trigger);
        if (length < 0 || (size_t)length >= TEXT - used) break;
        used += (size_t)length;
    }
    sd_bus_message_exit_container(m);
}

// Notes who else has a session of the portal: one of them may hold a key of ours, which is free once it ends.
static int on_sessions(sd_bus_message *reply, void *, sd_bus_error *) {
    const char *xml = "", *own = "";
    sd_bus_get_unique_name(ours.bus, &own);
    sd_bus_message_read(reply, "s", &xml);
    ours.others_count = 0;
    for (const char *at = xml; (at = strstr(at, "<node name=\"")) && ours.others_count < OTHERS;) {
        char *name = ours.others[ours.others_count];
        sd_bus_creds *creds = nullptr;
        pid_t pid = 0;
        at += strlen("<node name=\"");
        snprintf(name, sizeof *ours.others, ":%.*s", (int)strcspn(at, "\""), at);
        for (char *dash = name; (dash = strchr(dash, '_'));) *dash = '.';
        // Pasting has a session of its own (`desktop_gnome.c`).
        if (strcmp(name, own) == 0 || sd_bus_get_name_creds(ours.bus, name, SD_BUS_CREDS_PID, &creds) < 0) continue;
        sd_bus_creds_get_pid(creds, &pid);
        sd_bus_creds_unref(creds);
        if (pid != getpid()) ours.others_count++;
    }
    look(true);
    return 0;
}

static void granted(sd_bus_message *m) {
    char text[TEXT];
    read_granted(m, text);
    tell(GRANTED, text);
    sd_bus_call_method_async(ours.bus, nullptr, PORTAL, PORTAL_PATH "/session", "org.freedesktop.DBus.Introspectable", "Introspect",
        on_sessions, nullptr, "");
}

static int on_response(sd_bus_message *signal, void *, sd_bus_error *) {
    uint32_t response;
    const char *path = sd_bus_message_get_path(signal), *key, *kind, *value;
    if (is_over() || !path || strcmp(path, ours.request) != 0 || sd_bus_message_read(signal, "u", &response) < 0) return 0;
    *ours.request = 0;
    if (response != 0) {
        tell(ours.binding ? REFUSED : NOT_READY, "");
        return 0;
    }
    sd_bus_message_enter_container(signal, 'a', "{sv}");
    while (sd_bus_message_enter_container(signal, 'e', "sv") > 0) {
        sd_bus_message_read(signal, "s", &key);
        sd_bus_message_peek_type(signal, nullptr, &kind);
        if (ours.binding && strcmp(key, "shortcuts") == 0 && sd_bus_message_enter_container(signal, 'v', "a(sa{sv})") > 0) {
            granted(signal);
            return 0;
        }
        // The documentation says that the session is a string, and an object path would do as well.
        bool text = strcmp(kind, "s") == 0 || strcmp(kind, "o") == 0;
        if (!ours.binding && text && strcmp(key, "session_handle") == 0 && sd_bus_message_read(signal, "v", kind, &value) >= 0)
            snprintf(ours.session, sizeof ours.session, "%s", value);
        else sd_bus_message_skip(signal, "v");
        sd_bus_message_exit_container(signal);
    }
    if (ours.binding) tell(FAILED, "its answer named no keys");
    else if (!sd_bus_object_path_is_valid(ours.session)) tell(FAILED, "it opened no session");
    else bind_keys();
    return 0;
}

static int on_registered(sd_bus_message *reply, void *, sd_bus_error *) {
    if (is_over()) return 0;
    if (sd_bus_message_is_method_error(reply, nullptr)) fail(sd_bus_message_get_error(reply), true);
    else create_session();
    return 0;
}

static int on_shortcut(sd_bus_message *signal, void *, sd_bus_error *) {
    const char *session, *id;
    uint64_t clock;
    bool down = sd_bus_message_is_signal(signal, SHORTCUTS, "Activated");
    if (ours.stand != GRANTED || sd_bus_message_read(signal, "o", &session) < 0 || strcmp(session, ours.session) != 0) return 0;
    if (sd_bus_message_is_signal(signal, SHORTCUTS, "ShortcutsChanged")) {
        granted(signal);
        return 0;
    }
    if ((!down && !sd_bus_message_is_signal(signal, SHORTCUTS, "Deactivated")) || sd_bus_message_read(signal, "st", &id, &clock) < 0) return 0;
    for (uint32_t i = 0; i < ours.count; i++) {
        if (strcmp(ours.ids[i], id) != 0) continue;
        report(down ? (int32_t)i + 1 : -(int32_t)i - 1, clock);
        // A press and no repeat. This is done before the first repeat comes.
        int64_t now = now_ms();
        if (down && now - ours.down_at[i] > 1000) look(false);
        ours.down_at[i] = down ? now : 0;
    }
    return 0;
}

static int on_closed(sd_bus_message *signal, void *, sd_bus_error *) {
    if (is_over() || strcmp(sd_bus_message_get_path(signal), ours.session) != 0) return 0;
    leave(true);
    tell(CLOSED, "");
    return 0;
}

static int on_owner(sd_bus_message *signal, void *, sd_bus_error *) {
    const char *name, *before, *after;
    if (is_over() || sd_bus_message_read(signal, "sss", &name, &before, &after) < 0 || !*before || *after) return 0;
    if (strcmp(name, PORTAL) == 0 || strcmp(name, GNOME_PORTAL) == 0) {
        leave(true);
        tell(GONE, "");
        return 0;
    }
    for (uint32_t i = 0; i < ours.others_count; i++) {
        if (strcmp(ours.others[i], name) == 0) report(OTHER_LEFT, 0);
    }
    return 0;
}

static void *run(void *) {
    ours.stand = ASKING;
    ours.deadline = now_ms() + CALL_MS;
    int err = sd_bus_open_user(&ours.bus);
    if (err >= 0) err = sd_bus_set_method_call_timeout(ours.bus, (uint64_t)CALL_MS * 1000);
    if (err >= 0) err = sd_bus_match_signal_async(ours.bus, nullptr, PORTAL, nullptr, "org.freedesktop.portal.Request", "Response", on_response, nullptr, nullptr);
    if (err >= 0) err = sd_bus_match_signal_async(ours.bus, nullptr, PORTAL, PORTAL_PATH, SHORTCUTS, nullptr, on_shortcut, nullptr, nullptr);
    if (err >= 0) err = sd_bus_match_signal_async(ours.bus, nullptr, PORTAL, nullptr, "org.freedesktop.portal.Session", "Closed", on_closed, nullptr, nullptr);
    if (err >= 0) err = sd_bus_match_signal_async(ours.bus, nullptr, "org.freedesktop.DBus", nullptr, "org.freedesktop.DBus", "NameOwnerChanged", on_owner, nullptr, nullptr);
    // Before any other call: GNOME keeps keys only for an app that it can name.
    if (err >= 0) err = sd_bus_call_method_async(ours.bus, nullptr, PORTAL, PORTAL_PATH, "org.freedesktop.host.portal.Registry", "Register",
        on_registered, nullptr, "sa{sv}", APP_ID, 0);
    if (err < 0) tell(NOT_READY, "");
    while (!atomic_load(&stopping) && !is_over()) {
        while ((err = sd_bus_process(ours.bus, nullptr)) > 0 && !is_over()) {}
        if (is_over()) break;
        if (err < 0) {
            tell(GONE, "");
            break;
        }
        if (ours.deadline && now_ms() >= ours.deadline) {
            tell(NOT_READY, "");
            break;
        }
        uint64_t due = UINT64_MAX;
        sd_bus_get_timeout(ours.bus, &due);
        int64_t until = due == UINT64_MAX ? INT64_MAX : (int64_t)(due / 1000) + 1, now = now_ms();
        if (ours.deadline && ours.deadline < until) until = ours.deadline;
        int left = until == INT64_MAX ? -1 : until > now ? (int)(until - now) : 0;
        struct pollfd ready[] = {{.fd = wake, .events = POLLIN}, {.fd = sd_bus_get_fd(ours.bus), .events = (short)sd_bus_get_events(ours.bus)},
            {.fd = ours.child ? ours.child_out : -1, .events = POLLIN}};
        poll(ready, 3, left);
        if (ready[2].revents) read_child();
    }
    end_child();
    if (ours.bus) {
        leave(false);
        sd_bus_flush_close_unref(ours.bus);
    }
    return nullptr;
}

static void stop(void) {
    if (running) {
        atomic_store(&stopping, true);
        eventfd_write(wake, 1);
        pthread_join(thread, nullptr);
        close(wake);
    }
    running = false;
    shared.first = shared.length = 0;
    shared.stand = IDLE;
    *shared.text = *shared.keyboard = *shared.notes = 0;
}

// Asks GNOME for the keys of `rows`, in place of those it gave before. What comes of it is an event.
void gnome_key_ask(const char *rows, size_t length) {
    stop();
    memset(&ours, 0, sizeof ours);
    if (length >= sizeof ours.rows) length = sizeof ours.rows - 1;
    memcpy(ours.rows, rows, length);
    for (const char *line = ours.rows; *line && ours.count < ROWS;) {
        snprintf(ours.ids[ours.count++], ID, "%.*s", (int)strcspn(line, "\t"), line);
        line += strcspn(line, "\n");
        line += *line == '\n';
    }
    shared.stand = ASKING;
    atomic_store(&stopping, false);
    wake = eventfd(0, EFD_CLOEXEC | EFD_NONBLOCK);
    // The app's signals are for its own threads.
    sigset_t all, before;
    sigfillset(&all);
    pthread_sigmask(SIG_SETMASK, &all, &before);
    running = wake >= 0 && pthread_create(&thread, nullptr, run, nullptr) == 0;
    pthread_sigmask(SIG_SETMASK, &before, nullptr);
    if (running) return;
    if (wake >= 0) close(wake);
    tell(FAILED, "no thread could be started for it");
}

static uint64_t copy(const char *text, char *out, size_t room) {
    size_t length = strlen(text);
    if (length > room) length = room;
    memcpy(out, text, length);
    return length;
}

// How the keys stand, and the lines or the reason that belong to it.
int32_t gnome_key_grant(char *out, size_t room, uint64_t *length) {
    pthread_mutex_lock(&lock);
    *length = copy(shared.text, out, room);
    int32_t stand = (int32_t)shared.stand;
    pthread_mutex_unlock(&lock);
    return stand;
}

// What GNOME's settings say about its keyboard, the newest first, and about everything that has a key.
uint64_t gnome_key_notes(char *out, size_t room) {
    pthread_mutex_lock(&lock);
    uint64_t length = copy(shared.keyboard, out, room);
    length += copy(shared.notes, out + length, room - length);
    pthread_mutex_unlock(&lock);
    return length;
}

int32_t gnome_key_next(void) {
    // The program asks all the time.
    gnome_overlay_catch_up();
    gnome_paste_rest();
    last = (event_t){};
    pthread_mutex_lock(&lock);
    if (shared.length > 0) {
        last = shared.events[shared.first];
        shared.first = (shared.first + 1) % EVENTS;
        shared.length--;
    }
    pthread_mutex_unlock(&lock);
    return last.what;
}

int32_t gnome_key_age(void) {
    return (int32_t)(now_ms() - last.came);
}

// When the last event of `gnome_key_next` happened on GNOME's own clock, in milliseconds: it may have been on its way for a while.
uint64_t gnome_key_clock(void) {
    return last.clock;
}

void gnome_key_stop(void) {
    stop();
    gnome_paste_leave();
}

// What no portal offers.

void gnome_key_add(uint32_t, uint32_t, uint32_t) {}

int32_t gnome_key_start(void) {
    return 1;
}

int32_t gnome_key_refused(uint32_t) {
    return 2;
}

// The arrow keys, Enter and Escape stay with the app in front.
int32_t gnome_key_list(int32_t) {
    return 1;
}

int32_t gnome_key_entered(uint64_t) {
    return -1;
}
