// Pasting and switching apps, for Hyprland.
#include "clipboard_linux.h"
#include "desktop.h"
#include "hyprland.h"
#include <errno.h>
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <sys/un.h>
#include <unistd.h>
#include <xkbcommon/xkbcommon.h>

enum { PASTED = 0, COPIED = 1 };
enum { NOT_OPEN = 1, NOT_FOCUSED = 2, NO_SUCH_KEY = 3 };

static char reply[1 << 18];

int hyprland_connect(const char *socket_name) {
    const char *runtime = getenv("XDG_RUNTIME_DIR"), *instance = getenv("HYPRLAND_INSTANCE_SIGNATURE");
    struct sockaddr_un address = {.sun_family = AF_UNIX};
    if (!runtime || !instance) return -1;
    int length = snprintf(address.sun_path, sizeof address.sun_path, "%s/hypr/%s/%s", runtime, instance, socket_name);
    if (length >= (int)sizeof address.sun_path) return -1;
    int fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (fd >= 0 && connect(fd, (struct sockaddr *)&address, sizeof address) == 0) return fd;
    if (fd >= 0) close(fd);
    return -1;
}

bool hyprland_read(const char *request, char *out, size_t room) {
    int fd = hyprland_connect(".socket.sock");
    if (fd < 0) return false;
    const struct timeval second = {.tv_sec = 1};
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &second, sizeof second);
    size_t length = 0;
    ssize_t got = send(fd, request, strlen(request), MSG_NOSIGNAL);
    while (got > 0 && length < room - 1) {
        got = read(fd, out + length, room - 1 - length);
        if (got > 0) length += (size_t)got;
    }
    close(fd);
    out[length] = 0;
    return got == 0 && length > 0;
}

// Leaves Hyprland's whole answer in `reply`; false when it gave none within a second.
static bool ask(const char *request) {
    return hyprland_read(request, reply, sizeof reply);
}

bool hyprland_command(const char *request) {
    return ask(request) && strcmp(reply, "ok") == 0;
}

const char *hyprland_ask(const char *request) {
    return ask(request) ? reply : nullptr;
}

// Hyprland's address of the window in front, or 0.
uint64_t hyprland_window_front(void) {
    unsigned long long window = 0;
    return ask("activewindow") && sscanf(reply, "Window %llx", &window) == 1 ? window : 0;
}

// Whether the window `hyprland_window_front` just found is a terminal: those paste with Ctrl+Shift+V.
static bool front_is_terminal(void) {
    static const char *const TERMINALS[] = {"kitty", "foot", "footclient", "alacritty", "org.wezfurlong.wezterm",
        "com.mitchellh.ghostty", "org.gnome.console", "org.gnome.terminal", "gnome-terminal-server",
        "org.kde.konsole", "konsole", "xterm", "org.gnome.ptyxis", "ptyxis"};
    const char *class = strstr(reply, "\n\tclass: ");
    if (!class) return false;
    class += strlen("\n\tclass: ");
    size_t length = strcspn(class, "\n");
    for (size_t i = 0; i < sizeof TERMINALS / sizeof *TERMINALS; i++) {
        if (strlen(TERMINALS[i]) == length && strncasecmp(class, TERMINALS[i], length) == 0) return true;
    }
    return false;
}

// The text between the quotes that follow `name`, from `at` on; cuts `at` there.
static const char *quoted(char **at, const char *name) {
    char *start = *at ? strstr(*at, name) : nullptr, *end = start ? strchr(start + strlen(name), '"') : nullptr;
    *at = end ? end + 1 : nullptr;
    if (!end) return nullptr;
    *end = 0;
    return start + strlen(name);
}

// The keymap the main keyboard types with: the user's `kb_file`, else the one its layout names describe. Null when Hyprland does not
// say or it cannot be read.
static struct xkb_keymap *keymap_in_use(struct xkb_context *context) {
    char path[PATH_MAX], *set;
    if (!ask("getoption input:kb_file") || strncmp(reply, "str: ", 5) != 0 || !(set = strstr(reply, "\nset: "))) return nullptr;
    *set = 0;
    const char *file = reply + 5;
    if (strcmp(set + 6, "true") == 0 && *file && strcmp(file, "[[EMPTY]]") != 0) {
        const char *home = getenv("HOME");
        bool in_home = strncmp(file, "~/", 2) == 0;
        // Hyprland takes another path from its config's folder.
        if (in_home ? !home : *file != '/') return nullptr;
        snprintf(path, sizeof path, "%s%s", in_home ? home : "", in_home ? file + 1 : file);
        FILE *opened = fopen(path, "r");
        if (!opened) return nullptr;
        struct xkb_keymap *map = xkb_keymap_new_from_file(context, opened, XKB_KEYMAP_FORMAT_TEXT_V1, XKB_KEYMAP_COMPILE_NO_FLAGS);
        fclose(opened);
        return map;
    }
    if (!ask("devices")) return nullptr;
    char *at = strstr(reply, "\n\t\t\trules: r \"");
    for (char *next = at; next; next = strstr(next + 1, "\n\t\t\trules: r \"")) {
        char *main = strstr(next, "\n\t\t\tmain: ");
        if (!main || strncmp(main + 10, "yes", 3) != 0) continue;
        at = next;
        break;
    }
    struct xkb_rule_names names;
    names.rules = quoted(&at, " r \"");
    names.model = quoted(&at, " m \"");
    names.layout = quoted(&at, " l \"");
    names.variant = quoted(&at, " v \"");
    names.options = quoted(&at, " o \"");
    return at ? xkb_keymap_new_from_names(context, &names, XKB_KEYMAP_COMPILE_NO_FLAGS) : nullptr;
}

// How `sendshortcut` names the key that types `symbol`. By `name`, Hyprland finds none while Caps Lock is on, and after a layout
// change the old one. It sends the key in the first layout, and programs match shortcuts against the first Latin one.
static void name_key(xkb_keysym_t symbol, const char *name, char out[16]) {
    struct xkb_context *context = xkb_context_new(XKB_CONTEXT_NO_FLAGS);
    struct xkb_keymap *map = context ? keymap_in_use(context) : nullptr;
    snprintf(out, 16, "%s", name);
    for (xkb_layout_index_t layout = 0; map && layout < xkb_keymap_num_layouts(map); layout++) {
        for (xkb_keycode_t code = xkb_keymap_min_keycode(map); code <= xkb_keymap_max_keycode(map); code++) {
            const xkb_keysym_t *symbols;
            int count = xkb_keymap_key_get_syms_by_level(map, code, layout, 0, &symbols);
            for (int i = 0; i < count; i++) {
                if (symbols[i] != symbol) continue;
                snprintf(out, 16, "code:%u", code);
                goto found;
            }
        }
    }
found:
    xkb_keymap_unref(map);
    xkb_context_unref(context);
}

// Presses the paste keys in `window` if it is still in front.
static bool press_paste(uint64_t window) {
    char request[128], key[16];
    name_key(XKB_KEY_v, "V", key);
    if (window == 0 || hyprland_window_front() != window) return false;
    // Hyprland sends this to the window itself, so a switch right now cannot misdirect it.
    snprintf(request, sizeof request, "dispatch sendshortcut %s, %s, address:0x%llx",
        front_is_terminal() ? "CTRL SHIFT" : "CTRL", key, (unsigned long long)window);
    return hyprland_command(request);
}

// Copies UTF-8 `text`, then pastes it if `window` is still in front. Text that was not pasted stays on
// the clipboard for good.
int32_t hyprland_window_paste(uint64_t window, const char *text, size_t length) {
    if (!clipboard_take(text, length)) return -EIO;
    if (press_paste(window)) return PASTED;
    clipboard_keep();
    return COPIED;
}

// The same with the file at `path`, which stays on the clipboard either way.
int32_t hyprland_window_paste_file(uint64_t window, const char *path, size_t length) {
    static const char PLAIN[] = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~/";
    char uri[3 * PATH_MAX + 16] = "file://";
    size_t used = strlen(uri);
    if (length == 0 || length >= PATH_MAX || path[0] != '/') return -EINVAL;
    for (size_t i = 0; i < length; i++) {
        if (path[i] && strchr(PLAIN, path[i])) uri[used++] = path[i];
        else used += (size_t)sprintf(uri + used, "%%%02X", (unsigned char)path[i]);
    }
    used += (size_t)sprintf(uri + used, "\r\n");
    if (!clipboard_take_file(uri, used)) return -EIO;
    return press_paste(window) ? PASTED : COPIED;
}

// Presses Enter in `window` if it is still in front.
int32_t hyprland_window_enter(uint64_t window) {
    char request[96], key[16];
    name_key(XKB_KEY_Return, "Return", key);
    if (window == 0 || hyprland_window_front() != window) return 1;
    snprintf(request, sizeof request, "dispatch sendshortcut , %s, address:0x%llx", key, (unsigned long long)window);
    return hyprland_command(request) ? 0 : 1;
}

// Whatever the last paste or Enter did, it did at once.
int32_t hyprland_window_settled(void) {
    return PASTED;
}

// Hyprland asks nobody before a key is pressed.
void hyprland_window_paste_keys(int32_t) {}

// The value of `field` in the window description that starts at `from`, up to the line's end.
static const char *window_field(const char *from, const char *field, size_t *length) {
    const char *next = strstr(from, "\n\n");
    const char *at = strstr(from, field);
    if (!at || (next && at > next)) return nullptr;
    at += strlen(field);
    *length = strcspn(at, "\n");
    return at;
}

// Writes a field of `window` and returns its length; 0 when it is not in front any more.
static uint64_t copy_field(uint64_t window, const char *field, char *out, size_t room) {
    size_t length;
    if (window == 0 || hyprland_window_front() != window) return 0;
    const char *value = window_field(reply, field, &length);
    if (!value) return 0;
    if (length > room) length = room;
    memcpy(out, value, length);
    return length;
}

// The class of `window`.
uint64_t hyprland_window_name(uint64_t window, char *out, size_t room) {
    return copy_field(window, "\n\tclass: ", out, room);
}

uint64_t hyprland_window_title(uint64_t window, char *out, size_t room) {
    return copy_field(window, "\n\ttitle: ", out, room);
}

// Whether `window` is a terminal; 0 when it is not in front any more.
int32_t hyprland_window_terminal(uint64_t window) {
    return window != 0 && hyprland_window_front() == window && front_is_terminal();
}

static bool in_lines(const char *lines, size_t total, const char *wanted, size_t length) {
    for (size_t at = 0; at < total;) {
        const char *end = memchr(lines + at, '\n', total - at);
        size_t line = end ? (size_t)(end - lines) - at : total - at;
        if (line == length && strncasecmp(lines + at, wanted, length) == 0) return true;
        at += line + 1;
    }
    return false;
}

// Brings the most recently used window with one of these classes to the front, then presses the app's
// shortcut. All lists are lines.
int32_t hyprland_app_focus(const char *classes, size_t classes_length, const char *, size_t, const char *keys, size_t keys_length) {
    char modifiers[64] = "", key_name[32] = "", request[256];
    for (size_t at = 0; at < keys_length;) {
        const char *end = memchr(keys + at, '\n', keys_length - at);
        size_t length = end ? (size_t)(end - keys) - at : keys_length - at;
        bool last = at + length + 1 >= keys_length;
        if (length >= sizeof key_name || strlen(modifiers) + length + 2 > sizeof modifiers) return NO_SUCH_KEY;
        if (last) {
            snprintf(key_name, sizeof key_name, "%.*s", (int)length, keys + at);
        } else {
            strncat(modifiers, strncasecmp(keys + at, "logo", length) == 0 ? "SUPER" : keys + at, strncasecmp(keys + at, "logo", length) == 0 ? 5 : length);
            strcat(modifiers, " ");
        }
        at += length + 1;
    }
    if (!ask("clients")) return NOT_OPEN;
    unsigned long long found = 0;
    long best = -1;
    for (const char *window = reply; window && strncmp(window, "Window ", 7) == 0;) {
        size_t length, digits;
        unsigned long long address = strtoull(window + 7, nullptr, 16);
        const char *class = window_field(window, "\n\tclass: ", &length);
        const char *order = window_field(window, "\n\tfocusHistoryID: ", &digits);
        long age = order ? strtol(order, nullptr, 10) : -1;
        if (class && age >= 0 && (best < 0 || age < best) && in_lines(classes, classes_length, class, length)) {
            found = address;
            best = age;
        }
        window = strstr(window, "\n\n");
        while (window && *window == '\n') window++;
    }
    if (!found) return NOT_OPEN;
    snprintf(request, sizeof request, "dispatch focuswindow address:0x%llx", found);
    if (!hyprland_command(request) || hyprland_window_front() != found) return NOT_FOCUSED;
    if (!*key_name) return 0;
    snprintf(request, sizeof request, "dispatch sendshortcut %s, %s, address:0x%llx", modifiers, key_name, found);
    return hyprland_command(request) ? 0 : NO_SUCH_KEY;
}
