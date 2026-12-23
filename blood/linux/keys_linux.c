// The user's keys, as Hyprland binds that announce a press and a release on its event socket. Every call
// comes from the same thread.
#include "desktop.h"
#include "hyprland.h"
#include "overlay_linux.h"
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/wait.h>
#include <unistd.h>

enum { ROWS = 32, EVENTS = 64 };
enum { WORKS = 0, IN_USE = 1, IMPOSSIBLE = 2 };
enum { SCAN_F1 = 0x3B, SCAN_F10 = 0x44, SCAN_F11 = 0x57, SCAN_F12 = 0x58 };

typedef struct {
    uint32_t keycode;
    char name[4];  // As Hyprland names the key.
    bool hold;     // Its release matters too.
    int32_t refused;
    bool down;     // Its release was not reported yet.
} row_t;

static struct {
    row_t rows[ROWS];
    uint32_t count;
    int32_t queue[EVENTS];  // A row's number from 1 on when it went down, and minus that when it came up.
    uint32_t first, length;
    char prefix[32];    // What the binds announce, followed by the row, "-" and "down" or "up".
    int events, guard;  // Hyprland's event socket, and a pipe that is open for as long as the binds are wanted.
    pid_t guard_pid;
    char buffer[8192];
    size_t filled;
} keys = {.events = -1, .guard = -1};

// Who binds a key without modifiers, in any submap.
typedef struct {
    bool ours, others;
    // The same, among the binds that spell the key as a code and as a name.
    bool ours_by[2], others_by[2];
} owners_t;

enum { CODE, NAME };

static bool starts_with(const char *text, const char *start) {
    return strncmp(text, start, strlen(start)) == 0;
}

// Whether a bind announces something for this process, or for one that was killed together with its guard.
static bool is_ours(const char *arg) {
    int pid = 0;
    if (starts_with(arg, keys.prefix)) return true;
    return sscanf(arg, "thalvi-blood-%d-", &pid) == 1 && pid > 0 && kill(pid, 0) != 0 && errno == ESRCH;
}

static bool find_owners(const row_t *row, owners_t *out) {
    const char *binds = hyprland_ask("binds");
    if (!binds) return false;
    *out = (owners_t){};
    bool plain = false, by[2] = {};
    size_t name_length = strlen(row->name);
    for (const char *line = binds; *line;) {
        const char *end = line + strcspn(line, "\n");
        if (starts_with(line, "\tmodmask: ")) {
            plain = strtoul(line + strlen("\tmodmask: "), nullptr, 10) == 0;
            by[CODE] = by[NAME] = false;
        } else if (plain && starts_with(line, "\tkey: ")) {
            const char *name = line + strlen("\tkey: ");
            by[NAME] = (size_t)(end - name) == name_length && strncasecmp(name, row->name, name_length) == 0;
        } else if (plain && starts_with(line, "\tkeycode: ")) {
            by[CODE] = strtoul(line + strlen("\tkeycode: "), nullptr, 10) == row->keycode;
        } else if ((by[CODE] || by[NAME]) && starts_with(line, "\targ: ")) {
            bool ours = is_ours(line + strlen("\targ: "));
            for (int i = CODE; i <= NAME; i++) *(ours ? &out->ours_by[i] : &out->others_by[i]) |= by[i];
            *(ours ? &out->ours : &out->others) = true;
        }
        line = *end ? end + 1 : end;
    }
    return true;
}

// `unbind` removes every bind that spells the key the same, so ours stay when that would take another one.
static bool unbind(const row_t *row, const owners_t *owners) {
    char request[64];
    bool done = true;
    if (owners->ours_by[CODE]) {
        snprintf(request, sizeof request, "keyword unbind , code:%u", row->keycode);
        done = !owners->others_by[CODE] && hyprland_command(request);
    }
    // Leftovers of older versions.
    if (owners->ours_by[NAME]) {
        snprintf(request, sizeof request, "keyword unbind , %s", row->name);
        done = !owners->others_by[NAME] && hyprland_command(request) && done;
    }
    return done;
}

static void give_back(const row_t *row) {
    owners_t owners;
    if (row->refused == WORKS && find_owners(row, &owners)) unbind(row, &owners);
}

static int32_t bind_row(uint32_t at) {
    const row_t *row = &keys.rows[at];
    owners_t owners;
    char press[96], release[96];
    if (!find_owners(row, &owners)) return IMPOSSIBLE;
    if (owners.others) return IN_USE;
    if (owners.ours && !unbind(row, &owners)) return IMPOSSIBLE;
    snprintf(press, sizeof press, "keyword bind , code:%u, event, %s%u-down", row->keycode, keys.prefix, at);
    // A plain release bind is lost while another key is held: `t` and `i` keep it.
    snprintf(release, sizeof release, "keyword bindrti , code:%u, event, %s%u-up", row->keycode, keys.prefix, at);
    if (hyprland_command(press) && (!row->hold || hyprland_command(release))) return WORKS;
    give_back(row);
    return IMPOSSIBLE;
}

// Hyprland keeps a bind after its program ends, however that happens, so a process that outlives this
// one removes them: it waits until this process closes the pipe or dies.
static bool start_guard(void) {
    int ends[2];
    if (pipe2(ends, O_CLOEXEC) != 0) return false;
    keys.guard_pid = fork();
    if (keys.guard_pid == 0) {
        setsid();
        // So that `pkill thalvi` leaves it alive to clean up.
        prctl(PR_SET_NAME, "blood-key-guard");
        signal(SIGHUP, SIG_IGN);
        signal(SIGINT, SIG_IGN);
        signal(SIGTERM, SIG_IGN);
        dup2(ends[0], STDIN_FILENO);
        close_range(STDOUT_FILENO, ~0U, 0);
        char byte;
        while (read(STDIN_FILENO, &byte, 1) < 0 && errno == EINTR) {}
        for (uint32_t i = 0; i < keys.count; i++) give_back(&keys.rows[i]);
        _exit(0);
    }
    close(ends[0]);
    keys.guard = ends[1];
    if (keys.guard_pid > 0) return true;
    close(keys.guard);
    keys.guard = -1;
    return false;
}

static void report(uint32_t row, bool down) {
    // Nobody asked for a long time, so the oldest matters least.
    if (keys.length == EVENTS) {
        keys.first = (keys.first + 1) % EVENTS;
        keys.length--;
    }
    keys.queue[(keys.first + keys.length++) % EVENTS] = down ? (int32_t)row + 1 : -(int32_t)row - 1;
}

// For when a release can no longer arrive.
static void release_all(void) {
    for (uint32_t i = 0; i < keys.count; i++) {
        if (keys.rows[i].down) report(i, false);
        keys.rows[i].down = false;
    }
}

static void handle(const char *event) {
    if (strcmp(event, "configreloaded>>") == 0) {
        release_all();
        // A key refused before stays so: the program that had it is binding it again right now.
        for (uint32_t i = 0; i < keys.count; i++) {
            row_t *row = &keys.rows[i];
            if (row->refused != WORKS) continue;
            row->refused = bind_row(i);
            if (row->refused != WORKS) fprintf(stderr, "%s stopped working when Hyprland reloaded its config.\n", row->name);
        }
        return;
    }
    uint32_t at;
    char what[8];
    if (!starts_with(event, "custom>>") || !starts_with(event + 8, keys.prefix)) return;
    if (sscanf(event + 8 + strlen(keys.prefix), "%u-%7s", &at, what) != 2 || at >= keys.count) return;
    row_t *row = &keys.rows[at];
    if (strcmp(what, "down") == 0) {
        if (!row->down) report(at, true);
        row->down = row->hold;
    } else if (row->down) {
        report(at, false);
        row->down = false;
    }
}

static void take_events(void) {
    while (keys.events >= 0) {
        // A line longer than the buffer is a window title, which nothing here needs.
        if (keys.filled == sizeof keys.buffer - 1) keys.filled = 0;
        ssize_t got = read(keys.events, keys.buffer + keys.filled, sizeof keys.buffer - 1 - keys.filled);
        if (got < 0 && errno == EINTR) continue;
        if (got < 0 && errno == EAGAIN) return;
        if (got <= 0) {
            close(keys.events);
            keys.events = -1;
            release_all();
            fprintf(stderr, "The keys stopped working because Hyprland closed the connection.\n");
            return;
        }
        keys.filled += (size_t)got;
        keys.buffer[keys.filled] = 0;
        char *line = keys.buffer;
        for (char *end; (end = strchr(line, '\n')); line = end + 1) {
            *end = 0;
            handle(line);
        }
        keys.filled -= (size_t)(line - keys.buffer);
        memmove(keys.buffer, line, keys.filled);
    }
}

// Adds a key before `hyprland_key_start`: its place on the keyboard as a scan code, the modifiers it needs,
// and whether its release matters. The first key added is row 0.
void hyprland_key_add(uint32_t modifiers, uint32_t scan, uint32_t hold) {
    if (keys.count == ROWS) return;
    // Nothing works before the start.
    row_t *row = &keys.rows[keys.count++];
    *row = (row_t){.hold = hold != 0, .refused = IMPOSSIBLE};
    uint32_t number = scan >= SCAN_F1 && scan <= SCAN_F10 ? scan - SCAN_F1 + 1 : scan == SCAN_F11 ? 11 : scan == SCAN_F12 ? 12 : 0;
    // A modifier that is still held would join the paste.
    if (modifiers != 0 || number == 0) return;
    // For these keys the scan code is also the kernel's, and XKB counts from 8.
    row->keycode = scan + 8;
    snprintf(row->name, sizeof row->name, "F%u", number);
}

// Nonzero when this desktop gives out no keys.
int32_t hyprland_key_start(void) {
    snprintf(keys.prefix, sizeof keys.prefix, "thalvi-blood-%d-", getpid());
    keys.events = hyprland_connect(".socket2.sock");
    if (keys.events < 0) return 1;
    fcntl(keys.events, F_SETFL, O_NONBLOCK);
    // The guard starts before the binds, so it must try every key that may get one.
    for (uint32_t i = 0; i < keys.count; i++) keys.rows[i].refused = keys.rows[i].keycode ? WORKS : IMPOSSIBLE;
    if (!hyprland_ask("binds") || !start_guard()) {
        for (uint32_t i = 0; i < keys.count; i++) keys.rows[i].refused = IMPOSSIBLE;
        close(keys.events);
        keys.events = -1;
        return 1;
    }
    for (uint32_t i = 0; i < keys.count; i++) {
        row_t *row = &keys.rows[i];
        if (row->keycode == 0) continue;
        // Two rows on one key would unbind each other.
        for (uint32_t j = 0; j < i; j++) {
            if (keys.rows[j].keycode == row->keycode && keys.rows[j].refused == WORKS) row->refused = IN_USE;
        }
        if (row->refused == WORKS) row->refused = bind_row(i);
    }
    return 0;
}

// Why a row does not work: 0 when it does, 1 when another bind has the key, and 2 when Hyprland cannot
// give it out.
int32_t hyprland_key_refused(uint32_t row) {
    return row < keys.count ? keys.rows[row].refused : IMPOSSIBLE;
}

// What happened next: a row's number from 1 on when its key went down, minus that when it came up, and
// 0 for nothing. The app asks all the time, which is also when the overlay's last picture may still wait.
int32_t hyprland_key_next(void) {
    overlay_catch_up();
    take_events();
    if (keys.length == 0) return 0;
    int32_t event = keys.queue[keys.first];
    keys.first = (keys.first + 1) % EVENTS;
    keys.length--;
    return event;
}

// How many milliseconds ago the last event of `hyprland_key_next` happened; negative because Hyprland does
// not say, and its events wait unread while the app is busy.
int32_t hyprland_key_age(void) {
    return -1;
}

// Gives all keys back and forgets them.
void hyprland_key_stop(void) {
    if (keys.events >= 0) close(keys.events);
    if (keys.guard >= 0) {
        close(keys.guard);
        while (waitpid(keys.guard_pid, nullptr, 0) < 0 && errno == EINTR) {}
    }
    memset(&keys, 0, sizeof keys);
    keys.events = keys.guard = -1;
}
