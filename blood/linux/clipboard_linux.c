// The clipboard, for desktops with ext-data-control-v1. On Wayland the program that copied something
// serves it to whoever pastes, so a helper process owns the clipboard: it outlives this one for as long
// as what it offers is not replaced, and finishes a restore this one did not live to ask for.
#include "clipboard_linux.h"
#include "desktop.h"
#include "generated/ext-data-control-v1.h"
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

enum { MAX_FORMATS = 128, MAX_BYTES = 32 << 20, CHUNK = 1 << 16 };
// How long reading everything on the clipboard may take, and how long a paste has before its text goes.
enum { READ_MS = 1000, RESTORE_MS = 500 };
// How long the helper has to answer, and a program to take what it asked to paste.
enum { ANSWER_S = 3, WRITE_S = 10 };

typedef struct {
    struct { char *mime, *data; size_t size; } clips[MAX_FORMATS];
    size_t count, skipped;
    int64_t took;  // Milliseconds that reading it took.
    bool lost;     // There was something, and none of it could be read.
} contents_t;

// --- The helper process. Any failure of the Wayland connection ends it.

static struct wl_display *display;
static struct wl_seat *seat;
static struct ext_data_control_manager_v1 *manager;
static struct ext_data_control_device_v1 *device;
static struct ext_data_control_source_v1 *source;  // Ours, while it is the clipboard.
static struct ext_data_control_offer_v1 *found;    // What `look` found on the clipboard.
static contents_t served, before, announced;
static bool pending;  // `before` waits to be put back.
static int64_t taken_at;

static int64_t now_ms(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (int64_t)now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

static void clear(contents_t *contents) {
    for (size_t i = 0; i < contents->count; i++) {
        free(contents->clips[i].mime);
        free(contents->clips[i].data);
    }
    *contents = (contents_t){};
}

static void move(contents_t *to, contents_t *from) {
    clear(to);
    *to = *from;
    *from = (contents_t){};
}

// Sees every event the desktop sent up to now, such as that something newer was copied.
static void sync_events(void) {
    if (wl_display_roundtrip(display) < 0) _exit(1);
}

// Writes in a process of its own: the program that pastes may be slow, or never read.
static void on_send(void *, struct ext_data_control_source_v1 *asked, const char *mime, int32_t fd) {
    for (size_t i = 0; asked == source && i < served.count; i++) {
        if (strcmp(served.clips[i].mime, mime) != 0) continue;
        if (fork() == 0) {
            signal(SIGPIPE, SIG_DFL);
            signal(SIGALRM, SIG_DFL);
            close(STDIN_FILENO);
            fcntl(fd, F_SETFL, 0);
            const char *data = served.clips[i].data;
            for (size_t left = served.clips[i].size; left > 0;) {
                // Counts anew for each piece, so that a slow program gets everything as long as it reads.
                alarm(WRITE_S);
                ssize_t wrote = write(fd, data, left < CHUNK ? left : CHUNK);
                if (wrote < 0) break;
                data += wrote;
                left -= (size_t)wrote;
            }
            _exit(0);
        }
        break;
    }
    close(fd);
}

static void on_cancelled(void *, struct ext_data_control_source_v1 *replaced) {
    ext_data_control_source_v1_destroy(replaced);
    if (replaced == source) source = nullptr;
}

static const struct ext_data_control_source_v1_listener SOURCE = {.send = on_send, .cancelled = on_cancelled};

// X11 targets that describe the clipboard or ask its owner to act; some owners never answer them.
static bool is_meta_target(const char *mime) {
    static const char *const TARGETS[] = {
        "SAVE_TARGETS", "TARGETS", "MULTIPLE", "TIMESTAMP", "DELETE", "INSERT_SELECTION", "INSERT_PROPERTY"};
    for (size_t i = 0; i < sizeof TARGETS / sizeof *TARGETS; i++) {
        if (strcmp(mime, TARGETS[i]) == 0) return true;
    }
    return false;
}

static void on_mime(void *, struct ext_data_control_offer_v1 *, const char *mime) {
    if (is_meta_target(mime) || announced.count == MAX_FORMATS) return;
    announced.clips[announced.count++].mime = strdup(mime);
}

static const struct ext_data_control_offer_v1_listener OFFER = {.offer = on_mime};

// `looking` is set for the device that `look` makes; the other one only owns what we offer.
static void on_offer(void *looking, struct ext_data_control_device_v1 *, struct ext_data_control_offer_v1 *offer) {
    if (!looking) return;
    clear(&announced);
    ext_data_control_offer_v1_add_listener(offer, &OFFER, nullptr);
}

static void on_selection(void *looking, struct ext_data_control_device_v1 *, struct ext_data_control_offer_v1 *offer) {
    if (!looking) {
        if (offer) ext_data_control_offer_v1_destroy(offer);
        return;
    }
    if (found) ext_data_control_offer_v1_destroy(found);
    found = offer;
    if (offer) move(&before, &announced);
}

static void on_primary(void *, struct ext_data_control_device_v1 *, struct ext_data_control_offer_v1 *offer) {
    if (offer) ext_data_control_offer_v1_destroy(offer);
}

static void on_finished(void *, struct ext_data_control_device_v1 *) {
    _exit(1);
}

static const struct ext_data_control_device_v1_listener DEVICE = {
    .data_offer = on_offer, .selection = on_selection, .finished = on_finished, .primary_selection = on_primary};

// Finds what is on the clipboard now: Hyprland does not tell an older device when the owner exits.
static void look(void) {
    struct ext_data_control_device_v1 *viewer = ext_data_control_manager_v1_get_data_device(manager, seat);
    clear(&before);
    ext_data_control_device_v1_add_listener(viewer, &DEVICE, viewer);
    sync_events();
    ext_data_control_device_v1_destroy(viewer);
}

// Plain text first, then other text, then PNG: what a paste most needs, should the time or room run out.
static int rank(const char *mime) {
    static const char *const PLAIN[] = {"text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "STRING", "TEXT"};
    for (size_t i = 0; i < sizeof PLAIN / sizeof *PLAIN; i++) {
        if (strcmp(mime, PLAIN[i]) == 0) return 0;
    }
    return strncmp(mime, "text/", 5) == 0 ? 1 : strcmp(mime, "image/png") == 0 ? 2 : 3;
}

// Reads one format of at most `room` bytes; null when it did not fit or did not come in time.
static char *read_format(const char *mime, size_t room, int64_t deadline, size_t *size) {
    int ends[2];
    if (pipe2(ends, O_CLOEXEC) != 0) return nullptr;
    ext_data_control_offer_v1_receive(found, mime, ends[1]);
    wl_display_flush(display);
    close(ends[1]);
    char *data = nullptr;
    size_t capacity = 0;
    ssize_t got = -1;
    for (*size = 0; *size <= room; *size += (size_t)got) {
        if (capacity - *size < CHUNK) {
            char *larger = realloc(data, capacity = capacity * 2 + CHUNK);
            if (!larger) break;
            data = larger;
        }
        struct pollfd ready = {.fd = ends[0], .events = POLLIN};
        int64_t left = deadline - now_ms();
        got = left > 0 && poll(&ready, 1, (int)left) > 0 ? read(ends[0], data + *size, capacity - *size) : -1;
        if (got <= 0) break;
    }
    close(ends[0]);
    if (got == 0) return data;
    free(data);
    return nullptr;
}

// Fills `before` with everything on the clipboard that can be read.
static void remember(void) {
    if (source) {
        move(&before, &served);
        return;
    }
    look();
    int64_t begun = now_ms(), deadline = begun + READ_MS;
    size_t room = MAX_BYTES, offered = before.count;
    for (int turn = 0; turn < 4; turn++) {
        for (size_t i = 0; i < before.count; i++) {
            if (rank(before.clips[i].mime) != turn) continue;
            before.clips[i].data = read_format(before.clips[i].mime, room, deadline, &before.clips[i].size);
            if (before.clips[i].data) room -= before.clips[i].size;
        }
    }
    size_t kept = 0;
    for (size_t i = 0; i < before.count; i++) {
        if (before.clips[i].data) before.clips[kept++] = before.clips[i];
        else free(before.clips[i].mime);
    }
    before.count = kept;
    before.skipped = offered - kept;
    before.took = now_ms() - begun;
    before.lost = offered > 0 && kept == 0;
    if (found) ext_data_control_offer_v1_destroy(found);
    found = nullptr;
}

// Makes `contents` the clipboard. The source it replaces is destroyed once the desktop cancels it.
static void offer(contents_t *contents) {
    move(&served, contents);
    source = nullptr;
    if (served.count > 0) {
        source = ext_data_control_manager_v1_create_data_source(manager);
        ext_data_control_source_v1_add_listener(source, &SOURCE, nullptr);
        for (size_t i = 0; i < served.count; i++) ext_data_control_source_v1_offer(source, served.clips[i].mime);
    }
    ext_data_control_device_v1_set_selection(device, source);
    sync_events();
}

// Takes ownership of `text`. Clipboard histories leave out what carries KDE's hint for passwords.
static bool take(char *text, size_t length) {
    sync_events();
    // The dictation before this one may still be there, waiting for what it replaced.
    if (!pending || !source) remember();
    contents_t dictation = {.clips = {{strdup("text/plain;charset=utf-8"), text, length},
        {strdup("x-kde-passwordManagerHint"), strdup("secret"), strlen("secret")}}, .count = 2};
    offer(&dictation);
    pending = true;
    taken_at = now_ms();
    return source;
}

// Takes ownership of `uris`. What it replaces is gone: the file stays until something else is copied.
static bool take_file(char *uris, size_t length) {
    contents_t file = {.clips = {{strdup("text/uri-list"), uris, length}}, .count = 1};
    pending = false;
    clear(&before);
    offer(&file);
    return source;
}

static answer_t restore(void) {
    answer_t answer = {.result = NOTHING_KEPT, .told = {before.count, 0, before.skipped, (uint64_t)before.took * 1000}};
    if (!pending) return answer;
    for (size_t i = 0; i < before.count; i++) answer.told[1] += before.clips[i].size;
    pending = false;
    sync_events();
    answer.result = !source ? NEWER : before.lost ? LOST : PUT_BACK;
    if (answer.result == PUT_BACK) offer(&before);
    if (answer.result != LOST) clear(&before);
    return answer;
}

static void on_global(void *, struct wl_registry *registry, uint32_t name, const char *interface, uint32_t) {
    if (strcmp(interface, wl_seat_interface.name) == 0 && !seat) {
        seat = wl_registry_bind(registry, name, &wl_seat_interface, 1);
    } else if (strcmp(interface, ext_data_control_manager_v1_interface.name) == 0) {
        manager = wl_registry_bind(registry, name, &ext_data_control_manager_v1_interface, 1);
    }
}

static void on_global_remove(void *, struct wl_registry *, uint32_t) {}

static const struct wl_registry_listener REGISTRY = {.global = on_global, .global_remove = on_global_remove};

// Does what the app asks on standard input; false once the app is gone.
static bool obey(void) {
    command_t command;
    if (!clipboard_receive(STDIN_FILENO, &command, sizeof command)) return false;
    if (command.op == KEEP) {
        pending = false;
        clear(&before);
        return true;
    }
    answer_t answer = {};
    if (command.op == TAKE || command.op == TAKE_FILE) {
        char *data = malloc(command.length);
        if (!data || !clipboard_receive(STDIN_FILENO, data, command.length)) return false;
        answer.ok = command.op == TAKE ? take(data, command.length) : take_file(data, command.length);
    } else {
        answer = restore();
        answer.ok = true;
    }
    // If the app is gone, the next read finds out.
    send(STDIN_FILENO, &answer, sizeof answer, MSG_NOSIGNAL);
    return true;
}

void hyprland_clipboard_serve(void) {
    display = wl_display_connect(nullptr);
    if (!display) _exit(1);
    wl_registry_add_listener(wl_display_get_registry(display), &REGISTRY, nullptr);
    sync_events();
    if (!seat || !manager) _exit(1);
    device = ext_data_control_manager_v1_get_data_device(manager, seat);
    ext_data_control_device_v1_add_listener(device, &DEVICE, nullptr);
    bool app = true;
    while (app || source) {
        while (wl_display_prepare_read(display) != 0) wl_display_dispatch_pending(display);
        wl_display_flush(display);
        int64_t left = taken_at + RESTORE_MS - now_ms();
        int wait = app || !pending ? -1 : left > 0 ? (int)left : 0;
        struct pollfd ready[] = {{.fd = wl_display_get_fd(display), .events = POLLIN},
            {.fd = app ? STDIN_FILENO : -1, .events = POLLIN}};
        int woken = poll(ready, 2, wait);
        if (woken > 0 && ready[0].revents) wl_display_read_events(display);
        else wl_display_cancel_read(display);
        if (wl_display_dispatch_pending(display) < 0) _exit(1);
        if (woken > 0 && ready[1].revents) app = obey();
        // The app died after a paste: the window has had its time, so finish for it.
        if (woken == 0) restore();
    }
    _exit(0);
}

// --- What every desktop shares.

bool clipboard_receive(int fd, void *data, size_t length) {
    for (char *at = data; length > 0;) {
        ssize_t got = read(fd, at, length);
        if (got < 0 && errno == EINTR) continue;
        if (got <= 0) return false;
        at += got;
        length -= (size_t)got;
    }
    return true;
}

size_t file_uri(const char *path, size_t length, char out[FILE_URI]) {
    static const char PLAIN[] = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~/";
    if (length == 0 || length >= PATH_MAX || path[0] != '/') return 0;
    size_t used = (size_t)sprintf(out, "file://");
    for (size_t i = 0; i < length; i++) {
        if (path[i] && strchr(PLAIN, path[i])) out[used++] = path[i];
        else used += (size_t)sprintf(out + used, "%%%02X", (unsigned char)path[i]);
    }
    return used + (size_t)sprintf(out + used, "\r\n");
}

// --- The app's side.

static int helper = -1;

static bool start_helper(void) {
    int ends[2];
    if (socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, ends) != 0) return false;
    pid_t pid = fork();
    if (pid == 0) {
        // Its own session, so Ctrl+C in this terminal does not take the clipboard along. Files of the app
        // must close with the app.
        setsid();
        sigset_t none;
        sigemptyset(&none);
        sigprocmask(SIG_SETMASK, &none, nullptr);
        signal(SIGCHLD, SIG_IGN);
        // The app takes these as a wish to quit (`tray_linux.c`).
        signal(SIGINT, SIG_DFL);
        signal(SIGTERM, SIG_DFL);
        prctl(PR_SET_NAME, CLIPBOARD_NAME);
        dup2(ends[1], STDIN_FILENO);
        close_range(STDOUT_FILENO, ~0U, 0);
        open("/dev/null", O_RDWR);
        dup(STDOUT_FILENO);
        if (chdir("/") != 0) _exit(1);
        helper_begin(CLIPBOARD_NAME);
        desktop()->clipboard_serve();
    }
    close(ends[1]);
    helper = ends[0];
    const struct timeval wait = {.tv_sec = ANSWER_S};
    setsockopt(helper, SOL_SOCKET, SO_RCVTIMEO, &wait, sizeof wait);
    setsockopt(helper, SOL_SOCKET, SO_SNDTIMEO, &wait, sizeof wait);
    return pid > 0;
}

static bool send_all(const void *data, size_t length) {
    for (const char *at = data; length > 0;) {
        ssize_t sent = send(helper, at, length, MSG_NOSIGNAL);
        if (sent < 0 && errno == EINTR) continue;
        if (sent <= 0) return false;
        at += sent;
        length -= (size_t)sent;
    }
    return true;
}

// Whether the helper did it. One that does not answer is left alone; the next text starts another.
static bool request(op_t op, const char *data, size_t length, answer_t *answer) {
    const command_t command = {.op = op, .length = length};
    if (send_all(&command, sizeof command) && send_all(data, length) && (op == KEEP || clipboard_receive(helper, answer, sizeof *answer)))
        return op == KEEP || answer->ok;
    close(helper);
    helper = -1;
    return false;
}

bool clipboard_take(const char *text, size_t length) {
    answer_t answer;
    return (helper >= 0 || start_helper()) && request(TAKE, text, length, &answer);
}

bool clipboard_take_file(const char *uris, size_t length) {
    answer_t answer;
    return (helper >= 0 || start_helper()) && request(TAKE_FILE, uris, length, &answer);
}

void clipboard_keep(void) {
    if (helper >= 0) request(KEEP, nullptr, 0, nullptr);
}

// Puts back what the last paste replaced, unless something newer was copied since.
int32_t hyprland_clipboard_restore(uint64_t *told, size_t room) {
    answer_t answer = {};
    if (helper < 0) return NOTHING_KEPT;
    if (!request(RESTORE, nullptr, 0, &answer)) return LOST;
    for (size_t i = 0; i < room && i < sizeof answer.told / sizeof *answer.told; i++) told[i] = answer.told[i];
    return answer.result;
}
