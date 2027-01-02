// The user's keys, as Hyprland binds that announce a press and a release on its event socket. Every call
// comes from the same thread.
#include "clipboard_linux.h"
#include "desktop.h"
#include "hyprland.h"
#include "overlay_linux.h"
#include <ctype.h>
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { ROWS = 32, EVENTS = 64, ENTERS = 2, ENTERED = 16, ARROWS = 3 };
// What `hyprland_key_next` counts the keys of the open list from, above every row.
enum { LIST_KEYS = 100 };
// How long the guard tries to give the keys back.
enum { GUARD_MS = 10000 };
// The submap whose binds take the keys of the open list, and what they announce, in the order of those numbers.
#define LIST_MAP "thalvi-blood"
static const char *const LISTED[] = {"up", "down", "enter", "escape"};
enum { LIST_ESCAPE = 3 };
enum { WORKS = 0, IN_USE = 1, IMPOSSIBLE = 2 };
enum { SCAN_F1 = 0x3B, SCAN_F10 = 0x44, SCAN_F11 = 0x57, SCAN_F12 = 0x58 };

typedef struct {
    uint32_t keycode;
    char name[12]; // As Hyprland names the key.
    bool hold;     // Its release matters too.
    bool lists;    // Held, it opens the list.
    int32_t refused;
    bool down;     // Its release was not reported yet.
} row_t;

static struct {
    row_t rows[ROWS];
    uint32_t count;
    row_t enters[ENTERS];  // Both Enter keys, which the app in front gets too.
    row_t arrows[ARROWS];  // The list's keys besides Enter.
    bool lists, list_open; // Whether a key can open the list, and whether the list's keys are taken from the app.
    uint64_t front;        // The window in front when the event being handled came.
    struct {
        int32_t event;  // A row's number from 1 on when it went down, and minus that when it came up.
        int64_t time;
    } queue[EVENTS];
    uint32_t first, length;
    char prefix[32];    // What the binds announce, followed by the row, "-" and "down" or "up".
    int64_t now, last;  // When the event being handled arrived, and the last one of `hyprland_key_next`.
    int socket;         // Hyprland's events, which `listener` reads.
    pthread_t listener;
    int events, guard;  // What `listener` passes on, and a pipe that is open for as long as the binds are wanted.
    pid_t guard_pid;
    char buffer[8192];
    size_t filled;
} keys = {.socket = -1, .events = -1, .guard = -1};

// Where Enter was pressed lately, and when. It outlives a change of the keys.
static struct {
    uint64_t window;
    int64_t time;
} entered[ENTERED];

// How a bind can spell a key. `unbind` removes every bind with one spelling, so ours get one that no other bind has: the
// user's own bind on the key then works beside ours and stays when ours goes.
enum { CODE, UPPER, LOWER, SPELLINGS };

// Who binds a key without modifiers, in any submap.
typedef struct {
    // Thalvi, or a Blood that runs: one press would start two dictations.
    bool thalvi;
    bool ours[SPELLINGS], others[SPELLINGS];
} owners_t;

static const char *spelling(const row_t *row, int as, char out[16]) {
    if (as == CODE) snprintf(out, 16, "code:%u", row->keycode);
    else snprintf(out, 16, "%s", row->name);
    for (char *c = out; as == LOWER && *c; c++) *c = (char)tolower((unsigned char)*c);
    return out;
}

static int64_t now_ms(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (int64_t)now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

static bool starts_with(const char *text, const char *start) {
    return strncmp(text, start, strlen(start)) == 0;
}

// Whether a bind announces something for this process, or for one that was killed together with its guard.
static bool is_ours(const char *arg) {
    int pid = 0;
    if (starts_with(arg, keys.prefix)) return true;
    return sscanf(arg, "thalvi-blood-%d-", &pid) == 1 && pid > 0 && kill(pid, 0) != 0 && errno == ESRCH;
}

// Whether the bind that runs `arg`, up to its line's end, starts dictations: one of a Blood that runs, or of Thalvi, which binds
// commands such as `'/usr/bin/thalvi-desktop' key 0 down`.
static bool is_thalvis(const char *arg) {
    static const char *const LAST[] = {"down", "up", "hold-start", "hold-end", "write-start", "write-end", "control-toggle"};
    char line[1024];
    if (starts_with(arg, "thalvi-blood-")) return true;
    snprintf(line, sizeof line, "%.*s", (int)strcspn(arg, "\n"), arg);
    const char *last = strrchr(line, ' ');
    if (!last || !strcasestr(line, "thalvi")) return false;
    for (size_t i = 0; i < sizeof LAST / sizeof *LAST; i++) {
        if (strcmp(last + 1, LAST[i]) == 0) return true;
    }
    return false;
}

static bool find_owners(const row_t *row, owners_t *out) {
    const char *binds = hyprland_ask("binds");
    if (!binds) return false;
    *out = (owners_t){};
    bool plain = false, in_list = false;
    int as = SPELLINGS;  // How this bind spells the key, or none of the ways.
    char name[2][16];
    spelling(row, UPPER, name[0]);
    spelling(row, LOWER, name[1]);
    size_t name_length = strlen(row->name);
    for (const char *line = binds; *line;) {
        const char *end = line + strcspn(line, "\n");
        if (starts_with(line, "\tmodmask: ")) {
            plain = strtoul(line + strlen("\tmodmask: "), nullptr, 10) == 0;
            as = SPELLINGS;
        } else if (starts_with(line, "\tsubmap: ")) {
            in_list = starts_with(line, "\tsubmap: " LIST_MAP "\n");
        } else if (plain && starts_with(line, "\tkey: ")) {
            const char *key = line + strlen("\tkey: ");
            if ((size_t)(end - key) == name_length && strncmp(key, name[0], name_length) == 0) as = UPPER;
            if ((size_t)(end - key) == name_length && strncmp(key, name[1], name_length) == 0) as = LOWER;
        } else if (plain && starts_with(line, "\tkeycode: ")) {
            if (strtoul(line + strlen("\tkeycode: "), nullptr, 10) == row->keycode) as = CODE;
        } else if (as != SPELLINGS && starts_with(line, "\targ: ")) {
            const char *arg = line + strlen("\targ: ");
            // The bind that leaves the list's submap names no process. Another Blood that runs has others on the same key.
            if (is_ours(arg) || (in_list && starts_with(arg, "reset"))) out->ours[as] = true;
            else {
                out->others[as] = true;
                out->thalvi |= is_thalvis(arg);
            }
        }
        line = *end ? end + 1 : end;
    }
    return true;
}

// Removes our binds. One stays when the user added a bind with the same spelling since: it does nothing once we are gone.
static bool unbind(const row_t *row, const owners_t *owners) {
    char request[64], key[16];
    bool done = true;
    for (int as = 0; as < SPELLINGS; as++) {
        if (!owners->ours[as]) continue;
        snprintf(request, sizeof request, "keyword unbind , %s", spelling(row, as, key));
        done = !owners->others[as] && hyprland_command(request) && done;
    }
    return done;
}

// Whether no bind of ours was left on the key that could go.
static bool give_back(const row_t *row) {
    owners_t owners;
    bool clean = true;
    if (row->refused != WORKS) return true;
    if (!find_owners(row, &owners)) return false;
    for (int as = 0; as < SPELLINGS; as++) clean = clean && (!owners.ours[as] || owners.others[as]);
    unbind(row, &owners);
    return clean;
}

// Adds the binds of `then`, which end with a semicolon, to the list's submap. In one request: other programs bind keys too.
static bool bind_in_list(const char *then) {
    char request[384];
    snprintf(request, sizeof request, "[[BATCH]]keyword submap " LIST_MAP ";%skeyword submap reset", then);
    const char *answer = hyprland_ask(request);
    size_t done = 0;
    for (; answer && *answer; answer += strspn(answer, " \n")) {
        if (!starts_with(answer, "ok")) return false;
        answer += 2;
        done++;
    }
    return done >= 3;
}

static int32_t bind_row(uint32_t at) {
    const row_t *row = &keys.rows[at];
    owners_t owners;
    char press[96], release[96], key[16];
    int as = 0;
    if (!find_owners(row, &owners)) return IMPOSSIBLE;
    if (owners.thalvi) return IN_USE;
    unbind(row, &owners);
    while (as < SPELLINGS && owners.others[as]) as++;
    if (as == SPELLINGS) return IN_USE;
    spelling(row, as, key);
    snprintf(press, sizeof press, "keyword bind , %s, event, %s%u-down", key, keys.prefix, at);
    // A plain release bind is lost while another key is held: `t` and `i` keep it.
    snprintf(release, sizeof release, "keyword bindrti , %s, event, %s%u-up", key, keys.prefix, at);
    if (hyprland_command(press) && (!row->hold || hyprland_command(release))) {
        char listed[256];
        // While the list is open, Hyprland runs no bind of another submap. The second one leaves the submap at once, also when
        // this program is gone, so it comes last.
        snprintf(listed, sizeof listed, "keyword bindrti , %s, event, %s%u-out;keyword bindrti , %s, submap, reset;", key, keys.prefix, at, key);
        if (row->lists && bind_in_list(listed)) keys.lists = true;
        return WORKS;
    }
    give_back(row);
    return IMPOSSIBLE;
}

// Has Hyprland announce an Enter key whichever modifiers are held, and still give it to the app in front.
static void bind_enter(row_t *row) {
    owners_t owners;
    char request[96], key[16];
    int as = 0;
    row->refused = IMPOSSIBLE;
    if (find_owners(row, &owners)) {
        unbind(row, &owners);
        while (as < SPELLINGS && owners.others[as]) as++;
        if (as < SPELLINGS) {
            snprintf(request, sizeof request, "keyword bindni , %s, event, %senter", spelling(row, as, key), keys.prefix);
            if (hyprland_command(request)) row->refused = WORKS;
            snprintf(request, sizeof request, "keyword bind , %s, event, %slist-enter;", key, keys.prefix);
            if (row->refused == WORKS && keys.lists) bind_in_list(request);
        }
    }
    if (row->refused != WORKS) fprintf(stderr, "Hyprland does not report %s, so a dictation after it may start with a space.\n", row->name);
}

// Binds the list's keys besides Enter, in its submap only.
static void bind_arrows(void) {
    static const char *const WHAT[ARROWS] = {"up", "down", "escape"};
    for (uint32_t i = 0; keys.lists && i < ARROWS; i++) {
        row_t *row = &keys.arrows[i];
        owners_t owners;
        char binds[96], key[16];
        int as = 0;
        if (!find_owners(row, &owners)) continue;
        unbind(row, &owners);
        while (as < SPELLINGS && owners.others[as]) as++;
        if (as == SPELLINGS) continue;
        snprintf(binds, sizeof binds, "keyword bind , %s, event, %slist-%s;", spelling(row, as, key), keys.prefix, WHAT[i]);
        bind_in_list(binds);
    }
}

// Gives the keys of the list back to the app, and whether they were its already. The user's own submaps stay.
static bool leave_list(void) {
    const char *now = hyprland_ask("submap");
    bool open = now && starts_with(now, LIST_MAP);
    if (open) hyprland_command("dispatch submap reset");
    return now && !open;
}

static bool give_all_back(void) {
    bool clean = leave_list();
    for (uint32_t i = 0; i < keys.count; i++) clean = give_back(&keys.rows[i]) && clean;
    for (uint32_t i = 0; i < ARROWS; i++) clean = give_back(&keys.arrows[i]) && clean;
    for (uint32_t i = 0; i < ENTERS; i++) clean = give_back(&keys.enters[i]) && clean;
    return clean;
}

// Notes that Enter was pressed in the window in front, in place of the oldest press.
static void note_enter(void) {
    uint32_t at = 0;
    for (uint32_t i = 0; i < ENTERED; i++) {
        if (entered[i].window == keys.front) {
            at = i;
            break;
        }
        if (entered[i].time < entered[at].time) at = i;
    }
    entered[at].window = keys.front;
    entered[at].time = keys.now;
}

void hyprland_key_guard(void) {
    // What `start_guard` sends first. Without it the app died before it bound a key.
    if (!clipboard_receive(STDIN_FILENO, &keys, sizeof keys)) _exit(1);
    char byte;
    while (read(STDIN_FILENO, &byte, 1) < 0 && errno == EINTR) {}
    // Hyprland can be busy for seconds, such as after a window was killed, so this goes on until nothing is left. When Hyprland has
    // ended, there is nobody to ask.
    for (int64_t begun = now_ms(); !give_all_back() && now_ms() - begun < GUARD_MS;) {
        int alive = hyprland_connect(".socket.sock");
        if (alive < 0) break;
        close(alive);
        usleep(10000);
    }
    _exit(0);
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
        prctl(PR_SET_NAME, KEY_GUARD_NAME);
        signal(SIGHUP, SIG_IGN);
        signal(SIGINT, SIG_IGN);
        signal(SIGTERM, SIG_IGN);
        dup2(ends[0], STDIN_FILENO);
        close_range(STDOUT_FILENO, ~0U, 0);
        open("/dev/null", O_RDWR);
        dup(STDOUT_FILENO);
        helper_begin(KEY_GUARD_NAME);
        hyprland_key_guard();
    }
    close(ends[0]);
    keys.guard = ends[1];
    // The pipe has room for all of it.
    if (keys.guard_pid > 0 && write(keys.guard, &keys, sizeof keys) == (ssize_t)sizeof keys) return true;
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
    uint32_t place = (keys.first + keys.length++) % EVENTS;
    keys.queue[place].event = down ? (int32_t)row + 1 : -(int32_t)row - 1;
    keys.queue[place].time = keys.now;
}

// For when a release can no longer arrive.
static void release_all(void) {
    for (uint32_t i = 0; i < keys.count; i++) {
        if (keys.rows[i].down) report(i, false);
        keys.rows[i].down = false;
    }
}

// How Hyprland announces that another window is in front, followed by its address.
static const char FRONT[] = "activewindowv2>>";

static void handle(const char *event) {
    if (strcmp(event, "configreloaded>>") == 0) {
        // The release that comes now is not the user's choice from the open list.
        if (keys.list_open) report(LIST_KEYS + LIST_ESCAPE, true);
        release_all();
        // A key refused before stays so: the program that had it is binding it again right now.
        for (uint32_t i = 0; i < keys.count; i++) {
            row_t *row = &keys.rows[i];
            if (row->refused != WORKS) continue;
            row->refused = bind_row(i);
            if (row->refused != WORKS) fprintf(stderr, "%s stopped working when Hyprland reloaded its config.\n", row->name);
        }
        for (uint32_t i = 0; i < ENTERS; i++) bind_enter(&keys.enters[i]);
        bind_arrows();
        return;
    }
    if (starts_with(event, FRONT)) {
        keys.front = strtoull(event + strlen(FRONT), nullptr, 16);
        return;
    }
    uint32_t at;
    char what[8];
    if (!starts_with(event, "custom>>") || !starts_with(event + 8, keys.prefix)) return;
    if (strcmp(event + 8 + strlen(keys.prefix), "enter") == 0) {
        note_enter();
        return;
    }
    if (starts_with(event + 8 + strlen(keys.prefix), "list-")) {
        const char *key = event + 8 + strlen(keys.prefix) + strlen("list-");
        for (uint32_t i = 0; keys.list_open && i < sizeof LISTED / sizeof *LISTED; i++) {
            if (strcmp(key, LISTED[i]) == 0) report(LIST_KEYS + i, true);
        }
        return;
    }
    if (sscanf(event + 8 + strlen(keys.prefix), "%u-%7s", &at, what) != 2 || at >= keys.count) return;
    row_t *row = &keys.rows[at];
    if (strcmp(what, "down") == 0) {
        // Hyprland keeps back a release while the screen is locked, so the key may still count as down.
        if (row->down) report(at, false);
        report(at, true);
        row->down = row->hold;
    } else if (row->down) {
        report(at, false);
        row->down = false;
    }
}

// Reads Hyprland's events as they come and passes on those about the keys and the window in front, each behind the time it
// came: Hyprland does not say when a key moved, and the app may be busy for a second, such as while it connects to a server.
static void *listen_to_hyprland(void *out) {
    int pipe_end = (int)(intptr_t)out;
    static char buffer[8192];
    size_t filled = 0;
    for (;;) {
        // A line longer than the buffer is a window title, which nothing here needs.
        if (filled == sizeof buffer - 1) filled = 0;
        ssize_t got = read(keys.socket, buffer + filled, sizeof buffer - 1 - filled);
        if (got < 0 && errno == EINTR) continue;
        if (got <= 0) break;
        int64_t now = now_ms();
        filled += (size_t)got;
        buffer[filled] = 0;
        char *line = buffer;
        for (char *end; (end = strchr(line, '\n')); line = end + 1) {
            *end = 0;
            if (strcmp(line, "configreloaded>>") == 0 || starts_with(line, FRONT)
                || (starts_with(line, "custom>>") && starts_with(line + 8, keys.prefix)))
                dprintf(pipe_end, "%" PRId64 " %s\n", now, line);
        }
        filled -= (size_t)(line - buffer);
        memmove(buffer, line, filled);
    }
    close(pipe_end);
    return nullptr;
}

static bool start_listener(void) {
    int ends[2];
    if (pipe2(ends, O_CLOEXEC) != 0) return false;
    fcntl(ends[0], F_SETFL, O_NONBLOCK);
    // The app's signals are for its own threads, and a write to a closed pipe only fails.
    sigset_t all, before;
    sigfillset(&all);
    pthread_sigmask(SIG_SETMASK, &all, &before);
    int err = pthread_create(&keys.listener, nullptr, listen_to_hyprland, (void *)(intptr_t)ends[1]);
    pthread_sigmask(SIG_SETMASK, &before, nullptr);
    if (err != 0) {
        close(ends[0]);
        close(ends[1]);
        return false;
    }
    keys.events = ends[0];
    return true;
}

static void stop_listener(void) {
    if (keys.events < 0) return;
    close(keys.events);
    keys.events = -1;
    shutdown(keys.socket, SHUT_RDWR);
    pthread_join(keys.listener, nullptr);
}

static void take_events(void) {
    while (keys.events >= 0) {
        ssize_t got = read(keys.events, keys.buffer + keys.filled, sizeof keys.buffer - 1 - keys.filled);
        if (got < 0 && errno == EINTR) continue;
        if (got < 0 && errno == EAGAIN) return;
        if (got <= 0) {
            stop_listener();
            keys.now = now_ms();
            release_all();
            fprintf(stderr, "The keys stopped working because Hyprland closed the connection.\n");
            return;
        }
        keys.filled += (size_t)got;
        keys.buffer[keys.filled] = 0;
        char *line = keys.buffer;
        for (char *end; (end = strchr(line, '\n')); line = end + 1) {
            *end = 0;
            char *event;
            keys.now = strtoll(line, &event, 10);
            handle(event + 1);
        }
        keys.filled -= (size_t)(line - keys.buffer);
        memmove(keys.buffer, line, keys.filled);
    }
}

// Adds a key before `hyprland_key_start`: its place on the keyboard as a scan code, the modifiers it needs,
// and whether its release matters (1) and, held, it opens the list (2). The first key added is row 0.
void hyprland_key_add(uint32_t modifiers, uint32_t scan, uint32_t hold) {
    if (keys.count == ROWS) return;
    // Nothing works before the start.
    row_t *row = &keys.rows[keys.count++];
    *row = (row_t){.hold = hold != 0, .lists = hold == 2, .refused = IMPOSSIBLE};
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
    keys.socket = hyprland_connect(".socket2.sock");
    if (keys.socket < 0) return 1;
    keys.enters[0] = (row_t){.keycode = 36, .name = "Return"};
    keys.enters[1] = (row_t){.keycode = 104, .name = "KP_Enter"};
    keys.arrows[0] = (row_t){.keycode = 111, .name = "Up"};
    keys.arrows[1] = (row_t){.keycode = 116, .name = "Down"};
    keys.arrows[2] = (row_t){.keycode = 9, .name = "Escape"};
    // Changes from here on arrive as events.
    keys.front = hyprland_window_front();
    // The guard starts before the binds, so it must try every key that may get one.
    for (uint32_t i = 0; i < keys.count; i++) keys.rows[i].refused = keys.rows[i].keycode ? WORKS : IMPOSSIBLE;
    if (!hyprland_ask("binds") || !start_guard() || !start_listener()) {
        for (uint32_t i = 0; i < keys.count; i++) keys.rows[i].refused = IMPOSSIBLE;
        close(keys.socket);
        keys.socket = -1;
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
    for (uint32_t i = 0; i < ENTERS; i++) bind_enter(&keys.enters[i]);
    bind_arrows();
    return 0;
}

// Why a row does not work: 0 when it does, 1 when another bind has the key, and 2 when Hyprland cannot
// give it out.
int32_t hyprland_key_refused(uint32_t row) {
    return row < keys.count ? keys.rows[row].refused : IMPOSSIBLE;
}

// What happened next: a row's number from 1 on when its key went down, minus that when it came up, and
// 0 for nothing. The keys of the open list are 101 to 104. The app asks all the time, which is also when the overlay's last picture may still wait.
int32_t hyprland_key_next(void) {
    overlay_catch_up();
    take_events();
    if (keys.length == 0) return 0;
    int32_t event = keys.queue[keys.first].event;
    keys.last = keys.queue[keys.first].time;
    keys.first = (keys.first + 1) % EVENTS;
    keys.length--;
    return event;
}

// Has Up, Down, Enter and Escape work the list of recent dictations and not the app, or no longer. Nonzero when that cannot be.
int32_t hyprland_key_list(int32_t on) {
    if (on && !keys.lists) return 1;
    // The key's release has left the submap already, unless it came before the list opened.
    if (on) keys.list_open = hyprland_command("dispatch submap " LIST_MAP);
    else {
        leave_list();
        keys.list_open = false;
    }
    return on && !keys.list_open;
}

// How many milliseconds ago the last event of `hyprland_key_next` happened.
int32_t hyprland_key_age(void) {
    return (int32_t)(now_ms() - keys.last);
}

// How many milliseconds ago Enter was last pressed in `window`; negative when nobody saw it.
int32_t hyprland_key_entered(uint64_t window) {
    take_events();
    for (uint32_t i = 0; i < ENTERED; i++) {
        if (window != 0 && entered[i].window == window) return (int32_t)(now_ms() - entered[i].time);
    }
    return -1;
}

// Gives all keys back and forgets them.
void hyprland_key_stop(void) {
    stop_listener();
    if (keys.socket >= 0) close(keys.socket);
    if (keys.guard >= 0) {
        close(keys.guard);
        while (waitpid(keys.guard_pid, nullptr, 0) < 0 && errno == EINTR) {}
    }
    memset(&keys, 0, sizeof keys);
    keys.socket = keys.events = keys.guard = -1;
}

// Hyprland gives a key without asking the user.

void hyprland_key_ask(const char *, size_t) {}

int32_t hyprland_key_grant(char *, size_t, uint64_t *) {
    return 0;
}

uint64_t hyprland_key_notes(char *, size_t) {
    return 0;
}

uint64_t hyprland_key_clock(void) {
    return 0;
}
