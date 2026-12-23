// The dictation key and pasting, for Hyprland. Every key call comes from the thread that registered the key.
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <spawn.h>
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
enum { VK_F1 = 0x70, VK_F10 = 0x79, KEYCODE_F1 = 67 };

extern char **environ;

static struct {
    char name[4];      // As Hyprland names the key.
    char keycode[16];  // The line `binds` prints for a bind on the key's code.
    char event[32];    // What the binds announce, followed by "down" or "up".
    int events;        // Hyprland's event socket.
    int guard;         // Open for as long as the binds are wanted.
    pid_t guard_pid;
    bool pressed, held;
} key = {.events = -1, .guard = -1};

static char reply[1 << 18];

static int hypr_connect(const char *socket_name) {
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

// Leaves Hyprland's whole answer in `reply`; false when it gave none within a second.
static bool ask(const char *request) {
    int fd = hypr_connect(".socket.sock");
    if (fd < 0) return false;
    const struct timeval second = {.tv_sec = 1};
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &second, sizeof second);
    size_t length = 0;
    ssize_t got = send(fd, request, strlen(request), MSG_NOSIGNAL);
    while (got > 0 && length < sizeof reply - 1) {
        got = read(fd, reply + length, sizeof reply - 1 - length);
        if (got > 0) length += (size_t)got;
    }
    close(fd);
    reply[length] = 0;
    return got == 0 && length > 0;
}

static bool command(const char *request) {
    return ask(request) && strcmp(reply, "ok") == 0;
}

typedef enum { FREE, OURS, TAKEN, UNKNOWN } owner_t;

// Who has the key without modifiers, in any submap: unbinding it would remove those binds too.
static owner_t key_owner(void) {
    if (!ask("binds")) return UNKNOWN;
    owner_t owner = FREE;
    bool plain = false, on_key = false;
    char name[16];
    snprintf(name, sizeof name, "\tkey: %s", key.name);
    for (char *line = strtok(reply, "\n"); line; line = strtok(nullptr, "\n")) {
        if (strncmp(line, "\tmodmask: ", 10) == 0) {
            plain = strcmp(line + 10, "0") == 0;
        } else if (plain && (strcasecmp(line, name) == 0 || strcmp(line, key.keycode) == 0)) {
            on_key = true;
        } else if (on_key && strncmp(line, "\targ: ", 6) == 0) {
            // A process that was killed together with its guard leaves binds nobody listens to.
            int pid = 0;
            bool dead = sscanf(line + 6, "thalvi-blood-%d-", &pid) == 1 && pid > 0 && kill(pid, 0) != 0 && errno == ESRCH;
            if (!dead && strncmp(line + 6, key.event, strlen(key.event)) != 0) return TAKEN;
            owner = OURS;
            on_key = false;
        }
    }
    return owner;
}

static bool unbind(void) {
    char request[64];
    snprintf(request, sizeof request, "keyword unbind , %s", key.name);
    return key_owner() == OURS && command(request);
}

// 0, -EADDRINUSE when another bind has the key, or ENOTSUP when Hyprland does not take the binds.
static int32_t bind_key(void) {
    owner_t owner = key_owner();
    if (owner == TAKEN) return -EADDRINUSE;
    if (owner == UNKNOWN || (owner == OURS && !unbind())) return ENOTSUP;
    char press[96], release[96];
    snprintf(press, sizeof press, "keyword bind , %s, event, %sdown", key.name, key.event);
    // A plain release bind is lost while another key is held: `t` and `i` keep it.
    snprintf(release, sizeof release, "keyword bindrti , %s, event, %sup", key.name, key.event);
    if (command(press) && command(release)) return 0;
    unbind();
    return ENOTSUP;
}

// Hyprland keeps a bind after its program ends, however that happens, so a process that outlives this
// one removes it: it waits until this process closes the pipe or dies.
static bool start_guard(void) {
    int ends[2];
    if (pipe2(ends, O_CLOEXEC) != 0) return false;
    key.guard_pid = fork();
    if (key.guard_pid == 0) {
        setsid();
        signal(SIGHUP, SIG_IGN);
        signal(SIGINT, SIG_IGN);
        signal(SIGTERM, SIG_IGN);
        dup2(ends[0], STDIN_FILENO);
        close_range(STDOUT_FILENO, ~0U, 0);
        char byte;
        while (read(STDIN_FILENO, &byte, 1) < 0 && errno == EINTR) {}
        unbind();
        _exit(0);
    }
    close(ends[0]);
    key.guard = ends[1];
    if (key.guard_pid > 0) return true;
    close(key.guard);
    return false;
}

void thalvi_key_unregister(void) {
    if (key.events >= 0) close(key.events);
    close(key.guard);
    while (waitpid(key.guard_pid, nullptr, 0) < 0 && errno == EINTR) {}
    key.events = key.guard = -1;
}

// Takes the virtual key `vk`, F1 to F10, away from every other program. Negative when another bind has
// it, positive when this desktop cannot give out keys.
int32_t thalvi_key_register(uint32_t vk) {
    if (vk < VK_F1 || vk > VK_F10) return ENOTSUP;
    snprintf(key.name, sizeof key.name, "F%u", vk - VK_F1 + 1);
    snprintf(key.keycode, sizeof key.keycode, "\tkeycode: %u", vk - VK_F1 + KEYCODE_F1);
    snprintf(key.event, sizeof key.event, "thalvi-blood-%d-", getpid());
    key.pressed = key.held = false;
    key.events = hypr_connect(".socket2.sock");
    if (key.events < 0) return ENOTSUP;
    fcntl(key.events, F_SETFL, O_NONBLOCK);
    if (!start_guard()) {
        close(key.events);
        key.events = -1;
        return ENOTSUP;
    }
    int32_t result = bind_key();
    if (result != 0) thalvi_key_unregister();
    return result;
}

static void handle(const char *event) {
    if (strcmp(event, "configreloaded>>") == 0) {
        // A reload drops the binds, and with them the release of a key held right now.
        key.held = false;
        if (bind_key() != 0) fprintf(stderr, "%s stopped working when Hyprland reloaded its config.\n", key.name);
        return;
    }
    size_t length = strlen(key.event);
    if (strncmp(event, "custom>>", 8) != 0 || strncmp(event + 8, key.event, length) != 0) return;
    key.held = strcmp(event + 8 + length, "down") == 0;
    key.pressed |= key.held;
}

static void take_events(void) {
    static char buffer[8192];
    static size_t length;
    while (key.events >= 0) {
        // A line longer than the buffer is a window title, which nothing here needs.
        if (length == sizeof buffer - 1) length = 0;
        ssize_t got = read(key.events, buffer + length, sizeof buffer - 1 - length);
        if (got < 0 && errno == EINTR) continue;
        if (got < 0 && errno == EAGAIN) return;
        if (got <= 0) {
            close(key.events);
            key.events = -1;
            key.held = false;
            fprintf(stderr, "%s stopped working because Hyprland closed the connection.\n", key.name);
            return;
        }
        length += (size_t)got;
        buffer[length] = 0;
        char *line = buffer;
        for (char *end; (end = strchr(line, '\n')); line = end + 1) {
            *end = 0;
            handle(line);
        }
        length -= (size_t)(line - buffer);
        memmove(buffer, line, length);
    }
}

// Whether the key was pressed since the last call.
uint32_t thalvi_key_pressed(void) {
    take_events();
    bool pressed = key.pressed;
    key.pressed = false;
    return pressed;
}

uint32_t thalvi_key_held(uint32_t) {
    take_events();
    return key.held;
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

// Hands `text` to wl-copy, which stays behind to serve it after this process ends.
static bool copy(const char *text, size_t length) {
    int ends[2];
    if (pipe2(ends, O_CLOEXEC) != 0) return false;
    posix_spawn_file_actions_t files;
    posix_spawnattr_t attributes;
    posix_spawn_file_actions_init(&files);
    posix_spawn_file_actions_adddup2(&files, ends[0], STDIN_FILENO);
    posix_spawn_file_actions_addopen(&files, STDOUT_FILENO, "/dev/null", O_WRONLY, 0);
    posix_spawn_file_actions_addopen(&files, STDERR_FILENO, "/dev/null", O_WRONLY, 0);
    posix_spawnattr_init(&attributes);
    // Its own session, so Ctrl+C in this terminal does not take the clipboard along.
    posix_spawnattr_setflags(&attributes, POSIX_SPAWN_SETSID);
    char *const command[] = {"wl-copy", "--type", "text/plain;charset=utf-8", nullptr};
    pid_t child;
    bool ok = posix_spawnp(&child, command[0], &files, &attributes, command, environ) == 0;
    posix_spawnattr_destroy(&attributes);
    posix_spawn_file_actions_destroy(&files);
    close(ends[0]);
    if (ok) {
        void (*before)(int) = signal(SIGPIPE, SIG_IGN);
        while (length > 0) {
            ssize_t wrote = write(ends[1], text, length);
            if (wrote < 0 && errno == EINTR) continue;
            if (wrote <= 0) break;
            text += wrote;
            length -= (size_t)wrote;
        }
        signal(SIGPIPE, before);
    }
    close(ends[1]);
    int status = 0;
    while (ok && waitpid(child, &status, 0) < 0 && errno == EINTR) {}
    return ok && length == 0 && WIFEXITED(status) && WEXITSTATUS(status) == 0;
}

// Copies UTF-8 `text`, then pastes it if `window` is still in front.
int32_t thalvi_window_paste(uint64_t window, const char *text, size_t length) {
    if (!copy(text, length)) return -EIO;
    if (window == 0 || thalvi_window_front() != window) return COPIED;
    char request[128];
    // Hyprland sends this to the window itself, so a switch right now cannot misdirect it.
    snprintf(request, sizeof request, "dispatch sendshortcut %s, V, address:0x%llx",
        front_is_terminal() ? "CTRL SHIFT" : "CTRL", (unsigned long long)window);
    return command(request) ? PASTED : COPIED;
}
