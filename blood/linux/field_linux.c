// The text field that received a paste, and what an open menu has selected, read over AT-SPI. Fields and menus each have a
// thread and a connection of their own. The functions here only leave a question for it or pick up its answer, and never
// wait. A new question also ends the wait for an app that hangs.
#include "bus_linux.h"
#include "desktop.h"
#include "hyprland.h"
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/eventfd.h>
#include <time.h>

// The same numbers as in `field.blood`.
enum { WAITING = 0 };
enum { FIELD_TEXT = 1, FIELD_PROTECTED = 2, FIELD_CLOSED = 3, FIELD_UNREADABLE = 4, FIELD_NO_SERVICE = 5 };
enum { MENU_SELECTED = 1, MENU_NOTHING = 2, MENU_UNREADABLE = 3 };
enum { PICK_PRESSED = 0, PICK_WINDOW_CHANGED = 1, PICK_UNSURE = 3 };

enum {
    MAX_CHARS = 20000,
    TEXT_ROOM = 4 * MAX_CHARS,
    NAME_ROOM = 256,
    CALL_MS = 1000,   // The longest one call into an app may take.
    CHANGES = 64,     // How many changed fields are remembered.
    MAX_PARENTS = 16, // Between a process that shares text and the one that owns the window.
    LIST_DEPTH = 4,   // How far above a selected item its list may be: T3 Code wraps its items in a group.
};

// AT-SPI's numbers.
enum { ROLE_LIST_ITEM = 32, ROLE_PASSWORD_TEXT = 40, ROLE_TERMINAL = 60, STATE_SELECTED = 23 };
enum { MATCH_ALL = 1, MATCH_ANY = 2, SORT_CANONICAL = 1 };

#define REGISTRY "org.a11y.atspi.Registry"
#define ACCESSIBLE "org.a11y.atspi.Accessible"
#define TEXT "org.a11y.atspi.Text"

typedef enum { FORGET, FIND, READ, MENU } ask_t;

typedef struct {
    ask_t ask;
    uint64_t window;
    int64_t armed;  // When the window was, in nanoseconds.
    char name[NAME_ROOM];
} question_t;

typedef struct {
    int32_t status;
    bool front;
    size_t length;
    char text[TEXT_ROOM];
} answer_t;

// Something on the accessibility bus: whose it is, and which.
typedef struct {
    char *owner, *path;
} object_t;

typedef struct {
    int64_t at;
    object_t object;
} change_t;

// A question and an answer, between the program and the thread that asks apps.
typedef struct {
    pthread_mutex_t lock;
    int wake;         // Rung for every question, and when the thread is not wanted any more.
    bool fields;      // Whether it listens for changed text.
    bool wanted, running, pending;
    uint32_t serial;  // Of the last question. The answer to any other one is dropped.
    question_t question;
    answer_t answer;
    // Only the thread uses what follows.
    uint32_t taken;   // The serial of the question it works on.
    answer_t draft;
    sd_bus *bus;
    object_t held;    // The field being watched.
    change_t changes[CHANGES];  // The oldest first.
    size_t changed;
    char windows[1 << 18];  // What Hyprland says.
} lane_t;

static lane_t field = {.lock = PTHREAD_MUTEX_INITIALIZER, .wake = -1, .fields = true};
static lane_t menu = {.lock = PTHREAD_MUTEX_INITIALIZER, .wake = -1};

static int64_t now_ns(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (int64_t)now.tv_sec * 1000000000 + now.tv_nsec;
}

static void let_go(object_t *object) {
    free(object->owner);
    free(object->path);
    *object = (object_t){};
}

// --- Windows.

static bool is_front(lane_t *lane, uint64_t window) {
    unsigned long long front = 0;
    return hyprland_read("activewindow", lane->windows, sizeof lane->windows) && sscanf(lane->windows, "Window %llx", &front) == 1 && front == window;
}

// The process that owns `window`: 0 when the window is closed, and -1 when Hyprland does not say.
static int process_of(lane_t *lane, uint64_t window) {
    char start[32];
    int process = -1;
    if (!hyprland_read("clients", lane->windows, sizeof lane->windows)) return -1;
    snprintf(start, sizeof start, "Window %llx ", (unsigned long long)window);
    for (const char *at = lane->windows; at; at = strstr(at, "\n\n")) {
        at += strspn(at, "\n");
        if (strncmp(at, start, strlen(start)) != 0) continue;
        const char *line = strstr(at, "\n\tpid: ");
        return line && sscanf(line, "\n\tpid: %d", &process) == 1 ? process : -1;
    }
    return 0;
}

// Whether `process` is `owner` or below it: a browser can share its text from another process than the one with the window.
static bool belongs(int process, int owner) {
    for (int i = 0; i < MAX_PARENTS && process > 1; i++) {
        char path[32], line[512];
        if (process == owner) return true;
        snprintf(path, sizeof path, "/proc/%d/stat", process);
        FILE *file = fopen(path, "r");
        if (!file) return false;
        size_t length = fread(line, 1, sizeof line - 1, file);
        fclose(file);
        line[length] = 0;
        const char *rest = strrchr(line, ')');
        if (!rest || sscanf(rest, ") %*c %d", &process) != 1) return false;
    }
    return false;
}

// --- The accessibility bus.

static bool superseded(lane_t *lane) {
    pthread_mutex_lock(&lane->lock);
    bool newer = lane->serial != lane->taken || !lane->wanted;
    pthread_mutex_unlock(&lane->lock);
    return newer;
}

static int on_reply(sd_bus_message *reply, void *at, sd_bus_error *) {
    *(sd_bus_message **)at = sd_bus_message_ref(reply);
    return 0;
}

// Sends `request`, which it lets go of, and waits for the answer: until there is a new question at most. Notes changed
// text meanwhile. The library's own timeout is not relied on: it only shows with the next thing that comes after it.
static int call(lane_t *lane, sd_bus *bus, sd_bus_message *request, sd_bus_message **reply) {
    sd_bus_slot *slot = nullptr;
    sd_bus_message *answer = nullptr;
    const int64_t start = now_ns();
    int err = sd_bus_call_async(bus, &slot, request, on_reply, &answer, 0);
    sd_bus_message_unref(request);
    while (err >= 0 && !answer) {
        err = sd_bus_process(bus, nullptr);
        if (err != 0) continue;
        const int left = CALL_MS - (int)((now_ns() - start) / 1000000);
        if (superseded(lane)) err = -ECANCELED;
        else if (left <= 0) err = -ETIMEDOUT;
        else bus_wait(bus, lane->wake, left);
    }
    sd_bus_slot_unref(slot);
    if (answer && err >= 0 && sd_bus_message_is_method_error(answer, nullptr)) err = -sd_bus_message_get_errno(answer);
    if (err < 0) answer = sd_bus_message_unref(answer);
    *reply = answer;
    return err < 0 ? err : 0;
}

// Calls a method that takes the strings in `types`.
static int ask_object(lane_t *lane, const object_t *object, const char *interface, const char *method, sd_bus_message **reply,
    const char *types, const char *first, const char *second) {
    sd_bus_message *request = nullptr;
    int err = sd_bus_message_new_method_call(lane->bus, &request, object->owner, object->path, interface, method);
    if (err >= 0) err = sd_bus_message_append(request, types, first, second);
    if (err >= 0) return call(lane, lane->bus, request, reply);
    sd_bus_message_unref(request);
    *reply = nullptr;
    return err;
}

static int property(lane_t *lane, const object_t *object, const char *interface, const char *name, sd_bus_message **reply) {
    return ask_object(lane, object, "org.freedesktop.DBus.Properties", "Get", reply, "ss", interface, name);
}

// The process behind a name on the bus, or -1. The bus itself answers, so no app can hold this up.
static int process_behind(lane_t *lane, const char *owner) {
    static const object_t DAEMON = {"org.freedesktop.DBus", "/org/freedesktop/DBus"};
    sd_bus_message *reply;
    uint32_t process = 0;
    if (ask_object(lane, &DAEMON, "org.freedesktop.DBus", "GetConnectionUnixProcessID", &reply, "s", owner, nullptr) < 0) return -1;
    bool known = sd_bus_message_read(reply, "u", &process) > 0;
    sd_bus_message_unref(reply);
    return known ? (int)process : -1;
}

static void drop_change(lane_t *lane, size_t at) {
    let_go(&lane->changes[at].object);
    lane->changed--;
    memmove(lane->changes + at, lane->changes + at + 1, (lane->changed - at) * sizeof *lane->changes);
}

// Notes whose text changed. The signal holds a part of that text, which is not looked at.
static int on_text_changed(sd_bus_message *signal, void *at, sd_bus_error *) {
    lane_t *lane = at;
    const char *owner = sd_bus_message_get_sender(signal), *path = sd_bus_message_get_path(signal);
    if (!owner || !path) return 0;
    for (size_t i = 0; i < lane->changed; i++) {
        if (strcmp(lane->changes[i].object.path, path) != 0 || strcmp(lane->changes[i].object.owner, owner) != 0) continue;
        drop_change(lane, i);
        break;
    }
    if (lane->changed == CHANGES) drop_change(lane, 0);
    change_t change = {.at = now_ns(), .object = {strdup(owner), strdup(path)}};
    if (change.object.owner && change.object.path) lane->changes[lane->changed++] = change;
    else let_go(&change.object);
    return 0;
}

// Tells apps that someone listens, which is what makes them share changes of their text.
static int announce(sd_bus *bus) {
    return sd_bus_call_method_async(bus, nullptr, REGISTRY, "/org/a11y/atspi/registry", REGISTRY, "RegisterEvent", nullptr, nullptr,
        "sass", "object:text-changed", 0, "");
}

static int on_owner_changed(sd_bus_message *signal, void *, sd_bus_error *) {
    const char *name, *before, *after, *own;
    sd_bus *bus = sd_bus_message_get_bus(signal);
    if (sd_bus_message_read(signal, "sss", &name, &before, &after) < 0 || !*after) return 0;
    // An app that has just come has not heard of the listener.
    if (sd_bus_get_unique_name(bus, &own) >= 0 && strcmp(name, own) != 0) announce(bus);
    return 0;
}

static void leave_bus(lane_t *lane) {
    lane->bus = sd_bus_close_unref(lane->bus);
    while (lane->changed > 0) drop_change(lane, 0);
}

// Joins the accessibility bus, whose address the session's bus knows.
static bool join_bus(lane_t *lane) {
    sd_bus *session = nullptr;
    sd_bus_message *request = nullptr, *reply = nullptr;
    const char *address;
    if (lane->bus) return true;
    int err = sd_bus_open_user(&session);
    if (err >= 0) err = sd_bus_message_new_method_call(session, &request, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus", "GetAddress");
    if (err >= 0) err = call(lane, session, request, &reply);
    if (err >= 0) err = sd_bus_message_read(reply, "s", &address);
    if (err >= 0) err = sd_bus_new(&lane->bus);
    if (err >= 0) err = sd_bus_set_address(lane->bus, address);
    if (err >= 0) err = sd_bus_set_bus_client(lane->bus, true);
    if (err >= 0) err = sd_bus_start(lane->bus);
    if (err >= 0 && lane->fields) err = sd_bus_add_match_async(lane->bus, nullptr, "type='signal',interface='org.a11y.atspi.Event.Object',"
        "member='TextChanged'", on_text_changed, nullptr, lane);
    if (err >= 0 && lane->fields) err = sd_bus_add_match_async(lane->bus, nullptr, "type='signal',sender='org.freedesktop.DBus',"
        "interface='org.freedesktop.DBus',member='NameOwnerChanged'", on_owner_changed, nullptr, nullptr);
    if (err >= 0 && lane->fields) err = announce(lane->bus);
    sd_bus_message_unref(reply);
    sd_bus_close_unref(session);
    if (err < 0) leave_bus(lane);
    return err >= 0;
}

// --- Fields.

// Asks whether it is a password field before anything of its text is asked for. A terminal is not read either: what stands
// there is mostly not the user's, and some would share all of it.
static int32_t read_held(lane_t *lane, const question_t *question) {
    sd_bus_message *reply;
    uint32_t role;
    int32_t count;
    const char *text;
    int32_t status = FIELD_UNREADABLE;
    // Looked at before the text, so text read after the window lost the focus is known to be the last.
    lane->draft.front = is_front(lane, question->window);
    if (!lane->draft.front && process_of(lane, question->window) == 0) return FIELD_CLOSED;
    if (!lane->held.owner || ask_object(lane, &lane->held, ACCESSIBLE, "GetRole", &reply, "", nullptr, nullptr) < 0) return FIELD_UNREADABLE;
    bool known = sd_bus_message_read(reply, "u", &role) > 0;
    sd_bus_message_unref(reply);
    if (!known) return FIELD_UNREADABLE;
    if (role == ROLE_PASSWORD_TEXT) return FIELD_PROTECTED;
    if (role == ROLE_TERMINAL) return FIELD_UNREADABLE;
    if (property(lane, &lane->held, TEXT, "CharacterCount", &reply) < 0) return FIELD_UNREADABLE;
    known = sd_bus_message_read(reply, "v", "i", &count) > 0;
    sd_bus_message_unref(reply);
    if (!known || count > MAX_CHARS) return FIELD_UNREADABLE;
    sd_bus_message *request = nullptr;
    int err = sd_bus_message_new_method_call(lane->bus, &request, lane->held.owner, lane->held.path, TEXT, "GetText");
    if (err >= 0) err = sd_bus_message_append(request, "ii", 0, -1);
    if (err < 0) {
        sd_bus_message_unref(request);
        return FIELD_UNREADABLE;
    }
    if (call(lane, lane->bus, request, &reply) < 0) return FIELD_UNREADABLE;
    if (sd_bus_message_read(reply, "s", &text) > 0 && strlen(text) <= sizeof lane->draft.text) {
        lane->draft.length = strlen(text);
        memcpy(lane->draft.text, text, lane->draft.length);
        status = FIELD_TEXT;
    }
    sd_bus_message_unref(reply);
    return status;
}

// Holds the field in the armed window whose text changed first since then, and forgets that change.
static void find_field(lane_t *lane, const question_t *question) {
    let_go(&lane->held);
    int owner = process_of(lane, question->window);
    if (owner <= 0) return;
    // Everything that has come so far.
    while (sd_bus_process(lane->bus, nullptr) > 0) {}
    while (lane->changed > 0) {
        change_t change = lane->changes[0];
        lane->changed--;
        memmove(lane->changes, lane->changes + 1, lane->changed * sizeof *lane->changes);
        if (change.at >= question->armed && belongs(process_behind(lane, change.object.owner), owner)) {
            lane->held = change.object;
            return;
        }
        let_go(&change.object);
        if (superseded(lane)) return;
    }
}

// --- Menus.

static bool read_object(sd_bus_message *from, object_t *out) {
    const char *owner, *path;
    if (sd_bus_message_read(from, "(so)", &owner, &path) <= 0) return false;
    *out = (object_t){strdup(owner), strdup(path)};
    if (out->owner && out->path) return true;
    let_go(out);
    return false;
}

static bool named(lane_t *lane, const object_t *object, const char *wanted) {
    sd_bus_message *reply;
    const char *name;
    if (property(lane, object, ACCESSIBLE, "Name", &reply) < 0) return false;
    bool same = sd_bus_message_read(reply, "v", "s", &name) > 0 && strcmp(name, wanted) == 0;
    sd_bus_message_unref(reply);
    return same;
}

// Whether `item` is in the list called `name`.
static bool is_listed(lane_t *lane, const object_t *item, const char *name) {
    object_t at = {strdup(item->owner), strdup(item->path)};
    bool found = false;
    for (int i = 0; i < LIST_DEPTH && !found && at.owner && at.path; i++) {
        sd_bus_message *reply;
        object_t above = {};
        if (property(lane, &at, ACCESSIBLE, "Parent", &reply) >= 0) {
            if (sd_bus_message_enter_container(reply, 'v', "(so)") > 0) read_object(reply, &above);
            sd_bus_message_unref(reply);
        }
        let_go(&at);
        at = above;
        found = at.owner && at.path && named(lane, &at, name);
    }
    let_go(&at);
    return found;
}

// The app on the bus whose process has the window of `owner`.
static bool find_app(lane_t *lane, int owner, object_t *app) {
    static const object_t ROOT = {REGISTRY, "/org/a11y/atspi/accessible/root"};
    sd_bus_message *reply;
    bool found = false;
    if (ask_object(lane, &ROOT, ACCESSIBLE, "GetChildren", &reply, "", nullptr, nullptr) < 0) return false;
    if (sd_bus_message_enter_container(reply, 'a', "(so)") > 0) {
        while (!found && read_object(reply, app)) {
            found = belongs(process_behind(lane, app->owner), owner);
            if (!found) let_go(app);
        }
    }
    sd_bus_message_unref(reply);
    return found;
}

// Everything selected in `app` that is an item of a list.
static int selected_items(lane_t *lane, const object_t *app, sd_bus_message **reply) {
    sd_bus_message *request = nullptr;
    *reply = nullptr;
    int err = sd_bus_message_new_method_call(lane->bus, &request, app->owner, app->path, "org.a11y.atspi.Collection", "GetMatches");
    if (err >= 0) err = sd_bus_message_append(request, "(aiia{ss}iaiiasib)uib",
        2, 1 << STATE_SELECTED, 0, MATCH_ALL, 0, MATCH_ALL, 4, 0, 1 << (ROLE_LIST_ITEM - 32), 0, 0, MATCH_ANY, 0, MATCH_ALL, false,
        SORT_CANONICAL, 0, true);
    if (err >= 0) return call(lane, lane->bus, request, reply);
    sd_bus_message_unref(request);
    return err;
}

// Reads the name of the selected item in the list called `question->name`.
static int32_t read_menu(lane_t *lane, const question_t *question) {
    object_t app = {};
    sd_bus_message *items, *reply;
    int32_t status = MENU_NOTHING;
    int owner = process_of(lane, question->window);
    if (owner <= 0) return MENU_NOTHING;
    if (!find_app(lane, owner, &app)) return MENU_UNREADABLE;
    int err = selected_items(lane, &app, &items);
    let_go(&app);
    // A busy app may answer the next time.
    if (err < 0) return err == -ETIMEDOUT ? MENU_NOTHING : MENU_UNREADABLE;
    object_t item = {};
    if (sd_bus_message_enter_container(items, 'a', "(so)") > 0) {
        while (status == MENU_NOTHING && read_object(items, &item)) {
            const char *name;
            if (is_listed(lane, &item, question->name) && property(lane, &item, ACCESSIBLE, "Name", &reply) >= 0) {
                if (sd_bus_message_read(reply, "v", "s", &name) > 0 && strlen(name) <= sizeof lane->draft.text) {
                    lane->draft.length = strlen(name);
                    memcpy(lane->draft.text, name, lane->draft.length);
                    status = MENU_SELECTED;
                }
                sd_bus_message_unref(reply);
            }
            let_go(&item);
        }
    }
    sd_bus_message_unref(items);
    return status;
}

// --- Questions and answers.

static void answer_question(lane_t *lane, const question_t *question) {
    if (question->ask == FORGET) let_go(&lane->held);
    // Joined ahead of the paste, whose change of the text would be missed otherwise.
    if ((question->ask != FORGET || question->window) && !join_bus(lane)) {
        lane->draft.status = question->ask == MENU ? MENU_UNREADABLE : FIELD_NO_SERVICE;
        return;
    }
    if (question->ask == FIND) find_field(lane, question);
    if (question->ask == FIND || question->ask == READ) lane->draft.status = read_held(lane, question);
    if (question->ask == MENU) lane->draft.status = read_menu(lane, question);
}

static void wipe(answer_t *answer) {
    explicit_bzero(answer->text, answer->length);
    answer->length = 0;
    answer->status = WAITING;
    answer->front = false;
}

// Works on the question that is open, if any; false when the thread is not wanted any more.
static bool work(lane_t *lane) {
    pthread_mutex_lock(&lane->lock);
    bool wanted = lane->wanted, pending = lane->pending;
    question_t question = lane->question;
    lane->taken = lane->serial;
    lane->pending = false;
    pthread_mutex_unlock(&lane->lock);
    if (!wanted) return false;
    if (!pending) {
        int err = 0;
        while (lane->bus && (err = sd_bus_process(lane->bus, nullptr)) > 0) {}
        if (err < 0) leave_bus(lane);
        bus_wait(lane->bus, lane->wake, -1);
        return true;
    }
    answer_question(lane, &question);
    pthread_mutex_lock(&lane->lock);
    if (lane->serial == lane->taken && question.ask != FORGET) {
        wipe(&lane->answer);
        memcpy(lane->answer.text, lane->draft.text, lane->draft.length);
        lane->answer.length = lane->draft.length;
        lane->answer.front = lane->draft.front;
        lane->answer.status = lane->draft.status;
    }
    pthread_mutex_unlock(&lane->lock);
    wipe(&lane->draft);
    return true;
}

static void *serve(void *at) {
    lane_t *lane = at;
    for (bool again = true; again;) {
        if (lane->fields) join_bus(lane);
        while (work(lane)) {}
        let_go(&lane->held);
        leave_bus(lane);
        pthread_mutex_lock(&lane->lock);
        // It may have been wanted again meanwhile.
        again = lane->running = lane->wanted;
        lane->taken = lane->serial;
        pthread_mutex_unlock(&lane->lock);
    }
    return nullptr;
}

// Starts the thread of `lane` if it is not there yet, with the lock held.
static void start(lane_t *lane) {
    pthread_t thread;
    sigset_t all, before;
    lane->wanted = true;
    if (lane->running) return;
    if (lane->wake < 0) lane->wake = eventfd(0, EFD_CLOEXEC | EFD_NONBLOCK);
    if (lane->wake < 0) return;
    lane->taken = lane->serial;
    // The app's signals are for its own threads.
    sigfillset(&all);
    pthread_sigmask(SIG_SETMASK, &all, &before);
    lane->running = pthread_create(&thread, nullptr, serve, lane) == 0;
    pthread_sigmask(SIG_SETMASK, &before, nullptr);
    if (lane->running) pthread_detach(thread);
}

// Leaves `question` for the thread, with the lock held. It replaces any question before it.
static void ask(lane_t *lane, const question_t *question) {
    wipe(&lane->answer);
    lane->serial++;
    lane->question = *question;
    lane->pending = lane->wanted && lane->running;
    if (!lane->pending && question->ask != FORGET) lane->answer.status = question->ask == MENU ? MENU_UNREADABLE : FIELD_NO_SERVICE;
    if (lane->wake >= 0) eventfd_write(lane->wake, 1);
}

// Picks up the answer to the last question. Text that does not fit into `out` leaves `too_long` behind.
static int32_t pick_up(lane_t *lane, int32_t too_long, char *out, size_t room, uint64_t *length, int32_t *front) {
    *length = 0;
    pthread_mutex_lock(&lane->lock);
    int32_t status = lane->answer.status;
    if (front) *front = lane->answer.front;
    if (lane->answer.length > room) {
        status = too_long;
    } else {
        memcpy(out, lane->answer.text, lane->answer.length);
        *length = lane->answer.length;
    }
    wipe(&lane->answer);
    pthread_mutex_unlock(&lane->lock);
    return status;
}

// Starts or stops the thread that reads fields.
void hyprland_field_listen(int32_t on) {
    pthread_mutex_lock(&field.lock);
    field.wanted = on != 0;
    ask(&field, &(question_t){.ask = FORGET});
    if (on) start(&field);
    pthread_mutex_unlock(&field.lock);
}

// Notes that a paste into `window` follows, and lets go of the field before it.
void hyprland_field_arm(uint64_t window) {
    pthread_mutex_lock(&field.lock);
    ask(&field, &(question_t){.ask = FORGET, .window = window, .armed = now_ns()});
    pthread_mutex_unlock(&field.lock);
}

// Asks for the text of a field in the armed window: one whose text changed since then if `find`, else the one found last.
void hyprland_field_ask(int32_t find) {
    pthread_mutex_lock(&field.lock);
    ask(&field, &(question_t){.ask = find ? FIND : READ, .window = field.question.window, .armed = field.question.armed});
    pthread_mutex_unlock(&field.lock);
}

int32_t hyprland_field_answer(char *out, size_t room, uint64_t *length, int32_t *front) {
    return pick_up(&field, FIELD_UNREADABLE, out, room, length, front);
}

// Asks for the selected item of the list called `name` in the app that has `window`.
void hyprland_menu_ask(uint64_t window, const char *name, size_t length) {
    question_t question = {.ask = MENU, .window = window};
    if (length >= sizeof question.name) length = sizeof question.name - 1;
    memcpy(question.name, name, length);
    pthread_mutex_lock(&menu.lock);
    start(&menu);
    ask(&menu, &question);
    pthread_mutex_unlock(&menu.lock);
}

int32_t hyprland_menu_answer(char *out, size_t room, uint64_t *length) {
    return pick_up(&menu, MENU_NOTHING, out, room, length, nullptr);
}

// Presses Tab in `window` if it is still in front. Hyprland sends the key without the modifiers that the user holds.
int32_t hyprland_menu_pick(uint64_t window) {
    char request[96];
    if (window == 0 || hyprland_window_front() != window) return PICK_WINDOW_CHANGED;
    snprintf(request, sizeof request, "dispatch sendshortcut , Tab, address:0x%llx", (unsigned long long)window);
    return hyprland_command(request) ? PICK_PRESSED : PICK_UNSURE;
}
