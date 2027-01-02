// GNOME on Wayland tells no app which window is in front and gives out no keys, so a text is copied for the user to paste.
// If the user allows it in the settings, the paste keys go to whatever has the focus, through the desktop portal's
// `RemoteDesktop`. Every call comes from the same thread. The portal may ask the user first, so nothing waits for that:
// `gnome_window_settled` moves it on.
#include "clipboard_linux.h"
#include "desktop.h"
#include "gnome.h"
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <systemd/sd-bus.h>
#include <time.h>
#include <unistd.h>

// The same numbers as in `dictate.blood`.
enum { PASTED = 0, COPIED = 1, COPIES_ONLY = 2, WAITING = 3, NOT_PASTED = 4 };
// Stands for the window that has the focus, whichever that is.
enum { FOCUSED = 1 };

enum {
    DIALOG_MS = 60000,  // How long the user has to answer.
    CALL_US = 1000000,  // How long the portal may take for a key.
    IDLE_MS = 15000,    // How long after the last key the session ends, and with it GNOME's sign that something controls it.
};

// The kernel's key codes, and what `SelectDevices` takes.
enum { KEY_CTRL = 29, KEY_V = 47, KEY_ENTER = 28 };
enum { DEVICE_KEYBOARD = 1, UNTIL_REVOKED = 2, OLDEST_VERSION = 2 };

#define PORTAL "org.freedesktop.portal.Desktop"
#define PORTAL_PATH "/org/freedesktop/portal/desktop"
#define REMOTE_DESKTOP "org.freedesktop.portal.RemoteDesktop"
#define NOT_READY "The desktop's remote-control portal was not ready, so Thalvi could not press keys through it. The next paste tries again."
#define MISSING "The desktop's remote-control portal is missing or too old, so Thalvi cannot press keys through it."

typedef enum { CLOSED, VERSION, CREATE, SELECT, START, OPEN } step_t;
typedef enum { NOTHING, PASTE, ENTER } keys_t;

static struct {
    bool allowed;  // By the user's settings.
    bool refused;  // The portal said no, or there is none: not asked again until the setting is switched off and on.
    step_t step;
    keys_t keys;   // What to press once the session is open.
    sd_bus *bus;
    char session[256], request[256];  // Object paths.
    uint32_t requests;
    int64_t since;  // When the opening began, or the last key was pressed.
    char why[400];  // Why the last keys were not pressed.
} portal;

static int64_t now_ms(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (int64_t)now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

static void leave(void) {
    if (portal.bus && *portal.session) {
        sd_bus_call_method_async(portal.bus, nullptr, PORTAL, portal.session, "org.freedesktop.portal.Session", "Close", nullptr, nullptr, "");
    }
    portal.bus = sd_bus_flush_close_unref(portal.bus);
    portal.step = CLOSED;
    *portal.session = *portal.request = 0;
}

// Gives up what was to be pressed. `sure` is false once a key went out.
static void give_up(const char *why, bool sure) {
    snprintf(portal.why, sizeof portal.why, "%s %s", why, sure ? "Nothing was pasted." : "The text may or may not have been pasted.");
    portal.keys = NOTHING;
}

// What an error of the portal means, in plain words. `buffer` has room for one that means nothing special.
static const char *meaning(const sd_bus_error *error, int err, char buffer[200]) {
    static const char *const NONE[] = {"org.freedesktop.DBus.Error.UnknownInterface", "org.freedesktop.DBus.Error.UnknownProperty",
        "org.freedesktop.DBus.Error.InvalidArgs"};
    // The portal's answer to a key for a session that the user ended.
    if (sd_bus_error_has_name(error, "org.freedesktop.DBus.Error.AccessDenied")) return "GNOME ended Thalvi's remote-control session.";
    for (size_t i = 0; portal.step == VERSION && i < sizeof NONE / sizeof *NONE; i++) {
        if (sd_bus_error_has_name(error, NONE[i])) {
            portal.refused = true;
            return MISSING;
        }
    }
    // Right after a login it may not be there yet, or not have put its object on the bus.
    if (portal.step == VERSION) return NOT_READY;
    snprintf(buffer, 200, "The desktop portal failed: %s.", error && error->name ? error->name : strerror(-err));
    return buffer;
}

// --- The token with which GNOME lets Thalvi press keys again without asking. Each one works once.

static bool token_path(char out[PATH_MAX]) {
    const char *data = getenv("XDG_DATA_HOME"), *home = getenv("HOME");
    int length = data && *data == '/' ? snprintf(out, PATH_MAX, "%s/thalvi/blood-portal-token", data)
        : home && *home ? snprintf(out, PATH_MAX, "%s/.local/share/thalvi/blood-portal-token", home) : 0;
    return length > 0 && length < PATH_MAX - 8;
}

static bool read_token(char out[256]) {
    char path[PATH_MAX];
    int file = token_path(path) ? open(path, O_RDONLY | O_CLOEXEC) : -1;
    if (file < 0) return false;
    ssize_t length = read(file, out, 255);
    close(file);
    out[length > 0 ? length : 0] = 0;
    out[strcspn(out, "\n")] = 0;
    return *out;
}

// Without it GNOME only asks again the next time, so a failure is not told.
static void keep_token(const char *token) {
    char path[PATH_MAX], part[PATH_MAX + 8];
    if (!token_path(path)) return;
    snprintf(part, sizeof part, "%s.part", path);
    unlink(part);
    int file = open(part, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, S_IRUSR | S_IWUSR);
    if (file < 0) return;
    bool whole = write(file, token, strlen(token)) == (ssize_t)strlen(token) && fsync(file) == 0;
    close(file);
    if (!whole || rename(part, path) != 0) unlink(part);
}

// --- Opening a session. Each step is a call whose real answer is a signal that follows it.

static void ask(step_t step);

static int on_version(sd_bus_message *reply, void *, sd_bus_error *) {
    uint32_t version = 0;
    char buffer[200];
    if (sd_bus_message_is_method_error(reply, nullptr)) {
        give_up(meaning(sd_bus_message_get_error(reply), 0, buffer), true);
    } else if (sd_bus_message_read(reply, "v", "u", &version) < 0 || version < OLDEST_VERSION) {
        portal.refused = true;
        give_up(MISSING, true);
    } else {
        ask(CREATE);
    }
    return 0;
}

static int on_called(sd_bus_message *reply, void *step, sd_bus_error *) {
    const char *path;
    char buffer[200];
    // The answer can overtake this, and then the next step has begun.
    if (portal.step != (step_t)(uintptr_t)step) return 0;
    if (sd_bus_message_is_method_error(reply, nullptr)) give_up(meaning(sd_bus_message_get_error(reply), 0, buffer), true);
    // An older portal chooses the path itself.
    else if (sd_bus_message_read(reply, "o", &path) >= 0) snprintf(portal.request, sizeof portal.request, "%s", path);
    return 0;
}

static int on_response(sd_bus_message *signal, void *, sd_bus_error *) {
    uint32_t response;
    const char *path = sd_bus_message_get_path(signal), *key, *kind, *value;
    if (portal.step == OPEN || !path || strcmp(path, portal.request) != 0 || sd_bus_message_read(signal, "u", &response) < 0) return 0;
    if (response != 0) {
        portal.refused = true;
        give_up("GNOME refused Thalvi's request to press keys.", true);
        return 0;
    }
    sd_bus_message_enter_container(signal, 'a', "{sv}");
    while (sd_bus_message_enter_container(signal, 'e', "sv") > 0) {
        sd_bus_message_read(signal, "s", &key);
        sd_bus_message_peek_type(signal, nullptr, &kind);
        // The documentation says that the session is a string, and GNOME sends an object path.
        bool text = strcmp(kind, "s") == 0 || strcmp(kind, "o") == 0;
        if (text && sd_bus_message_read(signal, "v", kind, &value) >= 0) {
            if (portal.step == CREATE && strcmp(key, "session_handle") == 0) snprintf(portal.session, sizeof portal.session, "%s", value);
            if (portal.step == START && strcmp(key, "restore_token") == 0) keep_token(value);
        } else {
            sd_bus_message_skip(signal, "v");
        }
        sd_bus_message_exit_container(signal);
    }
    if (portal.step == CREATE && !sd_bus_object_path_is_valid(portal.session)) give_up("The desktop portal opened no session.", true);
    else if (portal.step == START) portal.step = OPEN;
    else ask(portal.step + 1);
    return 0;
}

// Sends the call of `step`. Its answer comes to `on_response`.
static void ask(step_t step) {
    static const char *const METHODS[] = {[CREATE] = "CreateSession", [SELECT] = "SelectDevices", [START] = "Start"};
    sd_bus_message *call = nullptr;
    const char *own = "";
    char token[32], sender[64], stored[256];
    portal.step = step;
    snprintf(token, sizeof token, "thalvi_blood_%u", portal.requests++);
    // Where the answer will come from, so that a fast one is not missed.
    sd_bus_get_unique_name(portal.bus, &own);
    snprintf(sender, sizeof sender, "%s", *own == ':' ? own + 1 : own);
    for (char *dot = sender; (dot = strchr(dot, '.'));) *dot = '_';
    snprintf(portal.request, sizeof portal.request, PORTAL_PATH "/request/%s/%s", sender, token);
    int err = sd_bus_message_new_method_call(portal.bus, &call, PORTAL, PORTAL_PATH, REMOTE_DESKTOP, METHODS[step]);
    if (err >= 0 && step != CREATE) err = sd_bus_message_append(call, "o", portal.session);
    // There is no window to put the dialog over.
    if (err >= 0 && step == START) err = sd_bus_message_append(call, "s", "");
    if (err >= 0) err = sd_bus_message_open_container(call, 'a', "{sv}");
    if (err >= 0) err = sd_bus_message_append(call, "{sv}", "handle_token", "s", token);
    if (err >= 0 && step == CREATE) err = sd_bus_message_append(call, "{sv}", "session_handle_token", "s", "thalvi_blood");
    if (err >= 0 && step == SELECT) {
        err = sd_bus_message_append(call, "{sv}{sv}", "types", "u", DEVICE_KEYBOARD, "persist_mode", "u", UNTIL_REVOKED);
        if (err >= 0 && read_token(stored)) err = sd_bus_message_append(call, "{sv}", "restore_token", "s", stored);
    }
    if (err >= 0) err = sd_bus_message_close_container(call);
    if (err >= 0) err = sd_bus_call_async(portal.bus, nullptr, call, on_called, (void *)(uintptr_t)step, (uint64_t)DIALOG_MS * 1000);
    sd_bus_message_unref(call);
    char buffer[200];
    if (err < 0) give_up(meaning(nullptr, err, buffer), true);
}

static void begin(void) {
    leave();
    portal.since = now_ms();
    portal.step = VERSION;
    int err = sd_bus_open_user(&portal.bus);
    if (err >= 0) err = sd_bus_match_signal_async(portal.bus, nullptr, PORTAL, nullptr, "org.freedesktop.portal.Request", "Response", on_response, nullptr, nullptr);
    if (err >= 0) err = sd_bus_call_method_async(portal.bus, nullptr, PORTAL, PORTAL_PATH, "org.freedesktop.DBus.Properties", "Get",
        on_version, nullptr, "ss", REMOTE_DESKTOP, "version");
    if (err >= 0) return;
    give_up(NOT_READY, true);
}

// --- Keys.

static int key(int32_t code, bool down, sd_bus_error *error) {
    sd_bus_message *call = nullptr;
    int err = sd_bus_message_new_method_call(portal.bus, &call, PORTAL, PORTAL_PATH, REMOTE_DESKTOP, "NotifyKeyboardKeycode");
    if (err >= 0) err = sd_bus_message_append(call, "oa{sv}iu", portal.session, 0, code, (uint32_t)down);
    if (err >= 0) err = sd_bus_call(portal.bus, call, CALL_US, error, nullptr);
    sd_bus_message_unref(call);
    return err;
}

// Presses what was asked for in the open session.
static int32_t press(void) {
    static const struct { int32_t code; bool down; } PASTE_KEYS[] = {{KEY_CTRL, true}, {KEY_V, true}, {KEY_V, false}, {KEY_CTRL, false}},
        ENTER_KEYS[] = {{KEY_ENTER, true}, {KEY_ENTER, false}};
    bool paste = portal.keys == PASTE;
    size_t count = paste ? sizeof PASTE_KEYS / sizeof *PASTE_KEYS : sizeof ENTER_KEYS / sizeof *ENTER_KEYS;
    sd_bus_error error = SD_BUS_ERROR_NULL;
    portal.keys = NOTHING;
    portal.since = now_ms();
    for (size_t i = 0; i < count; i++) {
        const typeof(*PASTE_KEYS) *next = paste ? &PASTE_KEYS[i] : &ENTER_KEYS[i];
        int err = key(next->code, next->down, &error);
        if (err >= 0) continue;
        char buffer[200];
        give_up(meaning(&error, err, buffer), i == 0);
        sd_bus_error_free(&error);
        // Closing the session also lets go of keys that are down. The next paste opens another one.
        leave();
        return NOT_PASTED;
    }
    return PASTED;
}

// Moves the opening on, and presses the keys once it is done.
int32_t gnome_window_settled(void) {
    char buffer[200];
    int err = 0;
    while (portal.keys != NOTHING && portal.step != OPEN && (err = sd_bus_process(portal.bus, nullptr)) > 0) {}
    if (portal.keys != NOTHING && portal.step == OPEN) return press();
    if (portal.keys != NOTHING && err < 0) give_up(meaning(nullptr, err, buffer), true);
    if (portal.keys != NOTHING && now_ms() - portal.since >= DIALOG_MS) give_up("The desktop portal did not answer within a minute.", true);
    if (portal.keys != NOTHING) return WAITING;
    // Without the keys there is no use for a dialog that is still open.
    leave();
    return NOT_PASTED;
}

static int32_t press_soon(keys_t keys) {
    portal.keys = keys;
    if (portal.step == OPEN) return press();
    begin();
    return portal.keys == NOTHING ? gnome_window_settled() : WAITING;
}

// Whether the keys may be pressed: only if the user said so, and GNOME did not say no since.
void gnome_window_paste_keys(int32_t on) {
    if (on && !portal.allowed) portal.refused = false;
    portal.allowed = on != 0;
    if (on) return;
    portal.keys = NOTHING;
    leave();
}

uint64_t gnome_window_front(void) {
    return portal.allowed && !portal.refused ? FOCUSED : 0;
}

// Copies the text, which stays on the clipboard, and pastes it if `window` is not 0.
int32_t gnome_window_paste(uint64_t window, const char *text, size_t length) {
    *portal.why = 0;
    if (!clipboard_take(text, length)) return -EIO;
    return window == FOCUSED ? press_soon(PASTE) : COPIES_ONLY;
}

int32_t gnome_window_enter(uint64_t window) {
    *portal.why = 0;
    if (window == FOCUSED) return press_soon(ENTER);
    snprintf(portal.why, sizeof portal.why, "Thalvi cannot press Enter on GNOME Wayland.");
    return NOT_PASTED;
}

// Nobody can tell whether the app in front is one that gets recordings only as a copy, so this never presses the paste keys.
int32_t gnome_window_paste_file(uint64_t, const char *path, size_t length) {
    char uri[FILE_URI];
    size_t used = file_uri(path, length, uri);
    if (used == 0) return -EINVAL;
    return clipboard_take_file(uri, used) ? COPIES_ONLY : -EIO;
}

uint64_t gnome_window_name(uint64_t, char *, size_t) {
    return 0;
}

uint64_t gnome_window_title(uint64_t, char *, size_t) {
    return 0;
}

int32_t gnome_window_terminal(uint64_t) {
    return 0;
}

// The text stays for the user to paste it, so nothing is to be put back.
int32_t gnome_clipboard_restore(uint64_t *, size_t) {
    return NOTHING_KEPT;
}

int32_t gnome_app_focus(const char *, size_t, const char *, size_t, const char *, size_t) {
    return 4;
}

// --- The user's keys. GNOME gives out none.

void gnome_key_add(uint32_t, uint32_t, uint32_t) {}

int32_t gnome_key_start(void) {
    return 1;
}

int32_t gnome_key_refused(uint32_t) {
    return 2;
}

// The program asks all the time, which is when an idle session ends.
int32_t gnome_key_next(void) {
    gnome_overlay_catch_up();
    if (portal.step == OPEN && now_ms() - portal.since >= IDLE_MS) leave();
    return 0;
}

int32_t gnome_key_age(void) {
    return -1;
}

int32_t gnome_key_list(int32_t) {
    return 1;
}

int32_t gnome_key_entered(uint64_t) {
    return -1;
}

void gnome_key_stop(void) {
    leave();
}

// --- Fields and menus. Nothing says which window they are in.

void gnome_field_listen(int32_t) {}
void gnome_field_arm(uint64_t) {}
void gnome_field_ask(int32_t) {}

int32_t gnome_field_answer(char *, size_t, uint64_t *, int32_t *) {
    return 5;
}

void gnome_menu_ask(uint64_t, const char *, size_t) {}

int32_t gnome_menu_answer(char *, size_t, uint64_t *) {
    return 3;
}

int32_t gnome_menu_pick(uint64_t) {
    return 1;
}

const char *gnome_lacks(int32_t what) {
    switch (what) {
    case LACKS_SUPPORT:
        return x11_works() ? "" : "Thalvi needs XWayland on GNOME, for its overlay and the clipboard, and could not reach it. "
            "Install XWayland (on Ubuntu, the xwayland package) and log in again, then start Thalvi.";
    case LACKS_KEYS:
        return "GNOME Wayland does not tell Thalvi when a key is let go, so keys do nothing here. The wake word still works.";
    case LACKS_APP_NAMES:
        return "GNOME doesn't say which app you're in, so Thalvi can't link pull requests here.";
    case LACKS_PASTE:
        return portal.why;
    default:
        return "";
    }
}
