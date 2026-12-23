// Pasting and switching apps, for Hyprland.
#include "clipboard_linux.h"
#include "hyprland.h"
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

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
uint64_t thalvi_window_front(void) {
    unsigned long long window = 0;
    return ask("activewindow") && sscanf(reply, "Window %llx", &window) == 1 ? window : 0;
}

// Whether the window `thalvi_window_front` just found is a terminal: those paste with Ctrl+Shift+V.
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

// Presses the paste keys in `window` if it is still in front.
static bool press_paste(uint64_t window) {
    if (window == 0 || thalvi_window_front() != window) return false;
    char request[128];
    // Hyprland sends this to the window itself, so a switch right now cannot misdirect it.
    snprintf(request, sizeof request, "dispatch sendshortcut %s, V, address:0x%llx",
        front_is_terminal() ? "CTRL SHIFT" : "CTRL", (unsigned long long)window);
    return hyprland_command(request);
}

// Copies UTF-8 `text`, then pastes it if `window` is still in front. Text that was not pasted stays on
// the clipboard for good.
int32_t thalvi_window_paste(uint64_t window, const char *text, size_t length) {
    if (!clipboard_take(text, length)) return -EIO;
    if (press_paste(window)) return PASTED;
    clipboard_keep();
    return COPIED;
}

// The same with the file at `path`, which stays on the clipboard either way.
int32_t thalvi_window_paste_file(uint64_t window, const char *path, size_t length) {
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
int32_t thalvi_window_enter(uint64_t window) {
    char request[96];
    if (window == 0 || thalvi_window_front() != window) return 1;
    snprintf(request, sizeof request, "dispatch sendshortcut , Return, address:0x%llx", (unsigned long long)window);
    return hyprland_command(request) ? 0 : 1;
}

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
    if (window == 0 || thalvi_window_front() != window) return 0;
    const char *value = window_field(reply, field, &length);
    if (!value) return 0;
    if (length > room) length = room;
    memcpy(out, value, length);
    return length;
}

// The class of `window`.
uint64_t thalvi_window_name(uint64_t window, char *out, size_t room) {
    return copy_field(window, "\n\tclass: ", out, room);
}

uint64_t thalvi_window_title(uint64_t window, char *out, size_t room) {
    return copy_field(window, "\n\ttitle: ", out, room);
}

// Whether `window` is a terminal; 0 when it is not in front any more.
int32_t thalvi_window_terminal(uint64_t window) {
    return window != 0 && thalvi_window_front() == window && front_is_terminal();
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
int32_t thalvi_app_focus(const char *classes, size_t classes_length, const char *, size_t, const char *keys, size_t keys_length) {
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
    if (!hyprland_command(request) || thalvi_window_front() != found) return NOT_FOCUSED;
    if (!*key_name) return 0;
    snprintf(request, sizeof request, "dispatch sendshortcut %s, %s, address:0x%llx", modifiers, key_name, found);
    return hyprland_command(request) ? 0 : NO_SUCH_KEY;
}

// Starts `program` with one argument, or none for a null one; nonzero when it cannot be started.
static int32_t start(const char *program, const char *argument) {
    int failure[2], reason = 0;
    if (pipe2(failure, O_CLOEXEC) != 0) return 1;
    pid_t child = fork();
    if (child == 0) {
        // A second process, so that the program is nobody's child and is never waited for.
        if (fork() != 0) _exit(0);
        setsid();
        close_range(STDERR_FILENO + 1, ~0U, CLOSE_RANGE_CLOEXEC);
        execlp(program, program, argument, nullptr);
        reason = errno;
        write(failure[1], &reason, sizeof reason);
        _exit(127);
    }
    close(failure[1]);
    while (child > 0 && waitpid(child, nullptr, 0) < 0 && errno == EINTR) {}
    // A started program closes the pipe without a word.
    while (read(failure[0], &reason, sizeof reason) < 0 && errno == EINTR) {}
    close(failure[0]);
    return child > 0 && reason == 0 ? 0 : 1;
}

// Starts the settings window, which is next to this program, or in `settings` where both are built.
int32_t thalvi_app_settings(void) {
    static const char *const PLACES[] = {"thalvi-settings", "settings/thalvi-settings"};
    char path[PATH_MAX + 32];
    ssize_t length = readlink("/proc/self/exe", path, PATH_MAX);
    if (length <= 0) return 1;
    path[length] = 0;
    char *name = strrchr(path, '/') + 1;
    for (size_t i = 0; i < sizeof PLACES / sizeof *PLACES; i++) {
        strcpy(name, PLACES[i]);
        if (access(path, X_OK) == 0) return start(path, nullptr);
    }
    return 1;
}

// Opens a web address in the default browser; nonzero when nothing can open it.
int32_t thalvi_url_open(const char *url, size_t length) {
    char address[4096];
    if (length >= sizeof address) return 1;
    memcpy(address, url, length);
    address[length] = 0;
    return start("xdg-open", address);
}
