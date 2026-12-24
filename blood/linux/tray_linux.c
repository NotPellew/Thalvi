// The tray icon and its menu: a StatusNotifierItem with a `com.canonical.dbusmenu`, served from the bus's thread
// (`bus_linux.c`). The icon shows whenever a panel with a tray runs.
#include "bus_linux.h"
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

enum { SIDE = 32 };
enum { PAUSED = 1, CAN_CANCEL = 2, CAN_COPY = 4 };
// The same numbers as in `tray.blood`; the menu itself is 0, and its first line, the title, comes last here.
enum { MENU, PAUSE, CANCEL, COPY, SETTINGS, QUIT, TITLE };
static const int32_t ORDER[] = {TITLE, PAUSE, CANCEL, COPY, SETTINGS, QUIT};
enum { ITEMS = sizeof ORDER / sizeof *ORDER };

#define ITEM_PATH "/StatusNotifierItem"
#define ITEM_NAME "org.kde.StatusNotifierItem"
#define MENU_PATH "/MenuBar"
#define MENU_NAME "com.canonical.dbusmenu"
#define WATCHER "org.kde.StatusNotifierWatcher"

typedef struct {
    uint8_t pixels[SIDE * SIDE * 4];  // ARGB, as panels want it.
    char title[128];
    uint32_t flags;
} look_t;

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static struct {
    look_t look;
    uint32_t clicked;  // One bit for each item chosen and not asked for yet.
    bool wanted;       // The app has shown something.
} state;
// Whether a signal, such as that of `thalvi quit`, asks the app to quit.
static atomic_bool signalled;
// What the panel was told last, if anything; only the bus's thread uses these.
static look_t shown;
static bool served;

static int get_title(sd_bus *, const char *, const char *, const char *, sd_bus_message *reply, void *, sd_bus_error *) {
    return sd_bus_message_append(reply, "s", shown.title);
}

static int add_pixels(sd_bus_message *reply) {
    int err = sd_bus_message_open_container(reply, 'a', "(iiay)");
    if (err >= 0) err = sd_bus_message_open_container(reply, 'r', "iiay");
    if (err >= 0) err = sd_bus_message_append(reply, "ii", SIDE, SIDE);
    if (err >= 0) err = sd_bus_message_append_array(reply, 'y', shown.pixels, sizeof shown.pixels);
    if (err >= 0) err = sd_bus_message_close_container(reply);
    if (err >= 0) err = sd_bus_message_close_container(reply);
    return err;
}

static int get_pixels(sd_bus *, const char *, const char *, const char *, sd_bus_message *reply, void *, sd_bus_error *) {
    return add_pixels(reply);
}

static int get_tip(sd_bus *, const char *, const char *, const char *, sd_bus_message *reply, void *, sd_bus_error *) {
    return sd_bus_message_append(reply, "(sa(iiay)ss)", "", 0, shown.title, "");
}

// With `lock` held.
static void choose(int32_t id) {
    state.clicked |= 1u << id;
    // Whoever pauses or quits does not want the dictation that goes on either.
    if ((id == PAUSE || id == QUIT) && state.look.flags & CAN_CANCEL) state.clicked |= 1u << CANCEL;
}

static void on_signal(int) {
    atomic_store(&signalled, true);
}

static bool enabled(int32_t id) {
    return id >= PAUSE && id <= QUIT && (id != CANCEL || shown.flags & CAN_CANCEL) && (id != COPY || shown.flags & CAN_COPY);
}

// Appends `id` and its properties, without the brackets around them.
static int add_item(sd_bus_message *to, int32_t id) {
    const char *const labels[] = {[PAUSE] = shown.flags & PAUSED ? "Resume listening" : "Pause listening", [CANCEL] = "Cancel capture",
        [COPY] = "Copy last dictation", [SETTINGS] = "Settings…", [QUIT] = "Quit", [TITLE] = shown.title};
    if (id == MENU) return sd_bus_message_append(to, "ia{sv}", id, 1, "children-display", "s", "submenu");
    return sd_bus_message_append(to, "ia{sv}", id, 2, "label", "s", labels[id], "enabled", "b", enabled(id));
}

static int get_layout(sd_bus_message *call, void *, sd_bus_error *error) {
    int32_t parent, depth;
    sd_bus_message *reply = nullptr;
    int err = sd_bus_message_read(call, "ii", &parent, &depth);
    if (err < 0) return err;
    if (parent < MENU || parent > TITLE) return sd_bus_error_set(error, SD_BUS_ERROR_INVALID_ARGS, "No such item");
    err = sd_bus_message_new_method_return(call, &reply);
    // The items never change, only their properties do, so the layout keeps its first revision.
    if (err >= 0) err = sd_bus_message_append(reply, "u", 1);
    if (err >= 0) err = sd_bus_message_open_container(reply, 'r', "ia{sv}av");
    if (err >= 0) err = add_item(reply, parent);
    if (err >= 0) err = sd_bus_message_open_container(reply, 'a', "v");
    for (size_t i = 0; err >= 0 && parent == MENU && depth != 0 && i < ITEMS; i++) {
        err = sd_bus_message_open_container(reply, 'v', "(ia{sv}av)");
        if (err >= 0) err = sd_bus_message_open_container(reply, 'r', "ia{sv}av");
        if (err >= 0) err = add_item(reply, ORDER[i]);
        if (err >= 0) err = sd_bus_message_append(reply, "av", 0);
        if (err >= 0) err = sd_bus_message_close_container(reply);
        if (err >= 0) err = sd_bus_message_close_container(reply);
    }
    if (err >= 0) err = sd_bus_message_close_container(reply);
    if (err >= 0) err = sd_bus_message_close_container(reply);
    if (err >= 0) err = sd_bus_message_send(reply);
    sd_bus_message_unref(reply);
    return err;
}

// Appends all items with their properties, as an array.
static int add_items(sd_bus_message *to) {
    int err = sd_bus_message_open_container(to, 'a', "(ia{sv})");
    for (size_t i = 0; err >= 0 && i < ITEMS; i++) {
        err = sd_bus_message_open_container(to, 'r', "ia{sv}");
        if (err >= 0) err = add_item(to, ORDER[i]);
        if (err >= 0) err = sd_bus_message_close_container(to);
    }
    return err < 0 ? err : sd_bus_message_close_container(to);
}

static int get_properties(sd_bus_message *call, void *, sd_bus_error *) {
    sd_bus_message *reply = nullptr;
    int err = sd_bus_message_new_method_return(call, &reply);
    if (err >= 0) err = add_items(reply);
    if (err >= 0) err = sd_bus_message_send(reply);
    sd_bus_message_unref(reply);
    return err;
}

static int read_event(sd_bus_message *call) {
    int32_t id;
    const char *kind;
    int err = sd_bus_message_read(call, "is", &id, &kind);
    if (err >= 0) err = sd_bus_message_skip(call, "vu");
    if (err >= 0 && strcmp(kind, "clicked") == 0 && enabled(id)) {
        pthread_mutex_lock(&lock);
        choose(id);
        pthread_mutex_unlock(&lock);
    }
    return err;
}

static int on_event(sd_bus_message *call, void *, sd_bus_error *) {
    int err = read_event(call);
    return err < 0 ? err : sd_bus_reply_method_return(call, "");
}

static int on_events(sd_bus_message *call, void *, sd_bus_error *) {
    int err = sd_bus_message_enter_container(call, 'a', "(isvu)");
    while (err >= 0 && (err = sd_bus_message_enter_container(call, 'r', "isvu")) > 0) {
        err = read_event(call);
        if (err >= 0) err = sd_bus_message_exit_container(call);
    }
    return err < 0 ? err : sd_bus_reply_method_return(call, "ai", 0);
}

static int about_to_show(sd_bus_message *call, void *, sd_bus_error *) {
    return sd_bus_reply_method_return(call, "b", false);
}

static int about_to_show_all(sd_bus_message *call, void *, sd_bus_error *) {
    return sd_bus_reply_method_return(call, "aiai", 0, 0);
}

static const struct {
    const char *category, *id, *active, *none, *menu, *normal, *direction;
    int by_menu;
    uint32_t version;
} FIXED = {"ApplicationStatus", "thalvi-blood", "Active", "", MENU_PATH, "normal", "ltr", true, 3};
#define FIXED_PROPERTY(name, type, field) SD_BUS_PROPERTY(name, type, nullptr, offsetof(typeof(FIXED), field), SD_BUS_VTABLE_PROPERTY_CONST)

static const sd_bus_vtable ITEM[] = {
    SD_BUS_VTABLE_START(0),
    FIXED_PROPERTY("Category", "s", category),
    FIXED_PROPERTY("Id", "s", id),
    FIXED_PROPERTY("Status", "s", active),
    FIXED_PROPERTY("IconName", "s", none),
    FIXED_PROPERTY("Menu", "o", menu),
    FIXED_PROPERTY("ItemIsMenu", "b", by_menu),
    SD_BUS_PROPERTY("Title", "s", get_title, 0, 0),
    SD_BUS_PROPERTY("IconPixmap", "a(iiay)", get_pixels, 0, 0),
    SD_BUS_PROPERTY("ToolTip", "(sa(iiay)ss)", get_tip, 0, 0),
    SD_BUS_SIGNAL("NewTitle", "", 0),
    SD_BUS_SIGNAL("NewIcon", "", 0),
    SD_BUS_SIGNAL("NewToolTip", "", 0),
    SD_BUS_VTABLE_END,
};

static const sd_bus_vtable MENU_TABLE[] = {
    SD_BUS_VTABLE_START(0),
    FIXED_PROPERTY("Version", "u", version),
    FIXED_PROPERTY("Status", "s", normal),
    FIXED_PROPERTY("TextDirection", "s", direction),
    SD_BUS_METHOD("GetLayout", "iias", "u(ia{sv}av)", get_layout, SD_BUS_VTABLE_UNPRIVILEGED),
    SD_BUS_METHOD("GetGroupProperties", "aias", "a(ia{sv})", get_properties, SD_BUS_VTABLE_UNPRIVILEGED),
    SD_BUS_METHOD("Event", "isvu", "", on_event, SD_BUS_VTABLE_UNPRIVILEGED),
    SD_BUS_METHOD("EventGroup", "a(isvu)", "ai", on_events, SD_BUS_VTABLE_UNPRIVILEGED),
    SD_BUS_METHOD("AboutToShow", "i", "b", about_to_show, SD_BUS_VTABLE_UNPRIVILEGED),
    SD_BUS_METHOD("AboutToShowGroup", "ai", "aiai", about_to_show_all, SD_BUS_VTABLE_UNPRIVILEGED),
    SD_BUS_SIGNAL("ItemsPropertiesUpdated", "a(ia{sv})a(ias)", 0),
    SD_BUS_SIGNAL("LayoutUpdated", "ui", 0),
    SD_BUS_VTABLE_END,
};

// Tells the panel about the icon; the watcher gets the sender's address from the bus.
static int enlist(sd_bus *bus) {
    return sd_bus_call_method_async(bus, nullptr, WATCHER, "/StatusNotifierWatcher", WATCHER, "RegisterStatusNotifierItem", nullptr, nullptr,
        "s", ITEM_PATH);
}

static int on_watcher(sd_bus_message *signal, void *, sd_bus_error *) {
    const char *name, *before, *after;
    int err = sd_bus_message_read(signal, "sss", &name, &before, &after);
    // A panel started, or started anew and forgot every icon.
    return err >= 0 && *after ? enlist(sd_bus_message_get_bus(signal)) : err;
}

static int join(sd_bus *bus) {
    int err = sd_bus_add_object_vtable(bus, nullptr, ITEM_PATH, ITEM_NAME, ITEM, (void *)&FIXED);
    if (err >= 0) err = sd_bus_add_object_vtable(bus, nullptr, MENU_PATH, MENU_NAME, MENU_TABLE, (void *)&FIXED);
    if (err >= 0) err = sd_bus_add_match_async(bus, nullptr, "type='signal',sender='org.freedesktop.DBus',"
        "interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='" WATCHER "'", on_watcher, nullptr, nullptr);
    return err < 0 ? err : enlist(bus);
}

// Tells the panel what changes with `next`.
static int refresh(sd_bus *bus, const look_t *next) {
    bool pixels = memcmp(shown.pixels, next->pixels, sizeof shown.pixels) != 0;
    bool title = strcmp(shown.title, next->title) != 0;
    bool menu = title || shown.flags != next->flags;
    sd_bus_message *signal = nullptr;
    int err = 0;
    shown = *next;
    if (pixels) err = sd_bus_emit_signal(bus, ITEM_PATH, ITEM_NAME, "NewIcon", "");
    if (err >= 0 && title) err = sd_bus_emit_signal(bus, ITEM_PATH, ITEM_NAME, "NewTitle", "");
    if (err >= 0 && title) err = sd_bus_emit_signal(bus, ITEM_PATH, ITEM_NAME, "NewToolTip", "");
    if (err >= 0 && menu) {
        err = sd_bus_message_new_signal(bus, &signal, MENU_PATH, MENU_NAME, "ItemsPropertiesUpdated");
        if (err >= 0) err = add_items(signal);
        if (err >= 0) err = sd_bus_message_append(signal, "a(ias)", 0);
        if (err >= 0) err = sd_bus_send(bus, signal, nullptr);
        sd_bus_message_unref(signal);
    }
    return err;
}

int tray_serve(sd_bus *bus, bool fresh) {
    pthread_mutex_lock(&lock);
    look_t next = state.look;
    bool wanted = state.wanted;
    pthread_mutex_unlock(&lock);
    if (fresh) served = false;
    if (!wanted) return 0;
    if (served) return refresh(bus, &next);
    shown = next;
    served = true;
    return join(bus);
}

// Shows 32 x 32 RGBA `pixels` with `title`; the first call adds the icon. Nonzero when there can be no tray.
int32_t thalvi_tray_show(const uint8_t *pixels, size_t size, const char *title, size_t length, uint32_t flags) {
    if (size != sizeof state.look.pixels) return 1;
    if (length >= sizeof state.look.title) length = sizeof state.look.title - 1;
    pthread_mutex_lock(&lock);
    for (size_t i = 0; i < size; i += 4) {
        state.look.pixels[i] = pixels[i + 3];
        memcpy(state.look.pixels + i + 1, pixels + i, 3);
    }
    memcpy(state.look.title, title, length);
    state.look.title[length] = 0;
    state.look.flags = flags;
    bool first = !state.wanted;
    state.wanted = true;
    pthread_mutex_unlock(&lock);
    if (first) {
        // Only the first signal is gentle: the next one ends a process that hangs.
        const struct sigaction gentle = {.sa_handler = on_signal, .sa_flags = SA_RESTART | (int)SA_RESETHAND};
        sigaction(SIGINT, &gentle, nullptr);
        sigaction(SIGTERM, &gentle, nullptr);
    }
    if (!bus_start()) return 1;
    bus_wake();
    return 0;
}

// Whether `item` was chosen since the last call.
uint32_t thalvi_tray_clicked(uint32_t item) {
    pthread_mutex_lock(&lock);
    if (atomic_exchange(&signalled, false)) choose(QUIT);
    uint32_t bit = 1u << item, chosen = (state.clicked & bit) != 0;
    state.clicked &= ~bit;
    pthread_mutex_unlock(&lock);
    return chosen;
}

void thalvi_tray_close(void) {
    bus_stop();
}
