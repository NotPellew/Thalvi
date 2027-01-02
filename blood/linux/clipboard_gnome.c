// The clipboard on GNOME: a selection of XWayland, which GNOME shares with Wayland apps. Its own protocol for that would need the
// focus. As on Hyprland, a process of its own serves the text, for as long as nothing else is copied.
#include "clipboard_linux.h"
#include "desktop.h"
#include "gnome.h"
#include <poll.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>
#include <xcb/xcbext.h>

// `SHELL_MS`: how long GNOME Shell may take to read a new text.
enum { X11_MS = 100, SHELL_MS = 100 };

const xcb_screen_t *x11_screen(xcb_connection_t *x, int number) {
    if (xcb_connection_has_error(x)) return nullptr;
    xcb_screen_iterator_t screens = xcb_setup_roots_iterator(xcb_get_setup(x));
    while (number-- > 0 && screens.rem > 0) xcb_screen_next(&screens);
    return screens.rem > 0 ? screens.data : nullptr;
}

void *x11_reply(xcb_connection_t *x, unsigned int sequence) {
    void *reply = nullptr;
    xcb_generic_error_t *error = nullptr;
    xcb_flush(x);
    for (int left = X11_MS; !xcb_poll_for_reply(x, sequence, &reply, &error); left--) {
        struct pollfd ready = {.fd = xcb_get_file_descriptor(x), .events = POLLIN};
        if (left == 0 || xcb_connection_has_error(x)) {
            xcb_discard_reply(x, sequence);
            return nullptr;
        }
        poll(&ready, 1, 1);
    }
    free(error);
    return reply;
}

xcb_atom_t x11_atom(xcb_connection_t *x, const char *name) {
    xcb_intern_atom_reply_t *reply = x11_reply(x, xcb_intern_atom(x, false, (uint16_t)strlen(name), name).sequence);
    xcb_atom_t atom = reply ? reply->atom : XCB_ATOM_NONE;
    free(reply);
    return atom;
}

bool x11_works(void) {
    xcb_connection_t *x = xcb_connect(nullptr, nullptr);
    bool works = !xcb_connection_has_error(x);
    xcb_disconnect(x);
    return works;
}

// --- The process that owns the clipboard.

static xcb_connection_t *x;
static xcb_window_t window;
static xcb_atom_t clipboard, targets, timestamp;
static xcb_atom_t formats[3];  // All are the same UTF-8.
static xcb_atom_t files;       // For files: the list of their addresses.
static bool has_files;
static char *served;
static size_t served_length;
static bool owned;
static bool read_since;  // Somebody has read the text since it was taken.
static xcb_timestamp_t owned_since;

static void answer(const xcb_selection_request_event_t *asked) {
    const xcb_atom_t texts[] = {targets, timestamp, formats[0], formats[1], formats[2]}, lists[] = {targets, timestamp, files};
    const xcb_atom_t *offered = has_files ? lists : texts;
    uint32_t count = has_files ? sizeof lists / sizeof *lists : sizeof texts / sizeof *texts;
    bool served_as = false;
    for (uint32_t i = 2; i < count; i++) served_as |= asked->target == offered[i];
    // An old program leaves the property out.
    xcb_atom_t property = asked->property ? asked->property : asked->target, result = XCB_ATOM_NONE;
    if (owned && asked->target == targets) {
        xcb_change_property(x, XCB_PROP_MODE_REPLACE, asked->requestor, property, XCB_ATOM_ATOM, 32, count, offered);
        result = property;
    } else if (owned && asked->target == timestamp) {
        xcb_change_property(x, XCB_PROP_MODE_REPLACE, asked->requestor, property, XCB_ATOM_INTEGER, 32, 1, &owned_since);
        result = property;
    } else if (owned && served_as) {
        xcb_change_property(x, XCB_PROP_MODE_REPLACE, asked->requestor, property, asked->target, 8, (uint32_t)served_length, served);
        result = property;
        read_since = true;
    }
    const union {
        xcb_selection_notify_event_t event;
        char bytes[32];
    } done = {.event = {.response_type = XCB_SELECTION_NOTIFY, .time = asked->time, .requestor = asked->requestor,
        .selection = asked->selection, .target = asked->target, .property = result}};
    xcb_send_event(x, false, asked->requestor, XCB_EVENT_MASK_NO_EVENT, done.bytes);
}

// Handles everything that has come. Returns the server's time if it was among that, or 0.
static xcb_timestamp_t take_events(void) {
    xcb_timestamp_t time = 0;
    for (xcb_generic_event_t *event; (event = xcb_poll_for_event(x)); free(event)) {
        switch (event->response_type & 0x7F) {
        case XCB_SELECTION_REQUEST: answer((const xcb_selection_request_event_t *)event); break;
        case XCB_SELECTION_CLEAR: owned = false; break;
        case XCB_PROPERTY_NOTIFY: time = ((const xcb_property_notify_event_t *)event)->time; break;
        default: break;
        }
    }
    xcb_flush(x);
    if (xcb_connection_has_error(x)) _exit(1);
    return time;
}

// The time at the server, which it tells with every change of a property.
static xcb_timestamp_t server_time(void) {
    xcb_change_property(x, XCB_PROP_MODE_REPLACE, window, timestamp, XCB_ATOM_INTEGER, 32, 0, nullptr);
    xcb_flush(x);
    xcb_timestamp_t time = take_events();
    for (int left = X11_MS; time == 0 && left > 0; left--) {
        struct pollfd ready = {.fd = xcb_get_file_descriptor(x), .events = POLLIN};
        poll(&ready, 1, 1);
        time = take_events();
    }
    return time;
}

// Waits until GNOME Shell has the new text, which it reads as soon as it offers it to Wayland apps. A paste pressed before that gives
// an app the text before. A shell that does not read it costs only the wait.
static void await_shell(void) {
    for (int left = SHELL_MS; owned && !read_since && left > 0; left--) {
        struct pollfd ready = {.fd = xcb_get_file_descriptor(x), .events = POLLIN};
        poll(&ready, 1, 1);
        take_events();
    }
}

// Takes ownership of `text`, or of the addresses of files.
static bool take(char *text, size_t length, bool is_files) {
    free(served);
    served = text;
    has_files = is_files;
    served_length = length;
    // One property holds all of it, and one request can carry that much.
    if (length + 64 > (size_t)xcb_get_maximum_request_length(x) * 4) return false;
    owned_since = server_time();
    xcb_set_selection_owner(x, window, clipboard, owned_since);
    xcb_get_selection_owner_reply_t *owner = x11_reply(x, xcb_get_selection_owner(x, clipboard).sequence);
    owned = owner && owner->owner == window;
    free(owner);
    read_since = false;
    if (!is_files) await_shell();
    return owned;
}

// Does what the app asks on standard input; false once the app is gone.
static bool obey(void) {
    command_t command;
    answer_t answer = {.ok = true, .result = NOTHING_KEPT};
    if (!clipboard_receive(STDIN_FILENO, &command, sizeof command)) return false;
    if (command.op == TAKE || command.op == TAKE_FILE) {
        char *data = malloc(command.length + 1);
        if (!data || !clipboard_receive(STDIN_FILENO, data, command.length)) return false;
        answer.ok = take(data, command.length, command.op == TAKE_FILE);
    }
    // Nothing is put back here, so there is no difference between a text that is kept and one that is not.
    if (command.op != KEEP) send(STDIN_FILENO, &answer, sizeof answer, MSG_NOSIGNAL);
    return true;
}

void gnome_clipboard_serve(void) {
    int number;
    const uint32_t events = XCB_EVENT_MASK_PROPERTY_CHANGE;
    x = xcb_connect(nullptr, &number);
    const xcb_screen_t *screen = x11_screen(x, number);
    if (!screen) _exit(1);
    window = xcb_generate_id(x);
    xcb_create_window(x, XCB_COPY_FROM_PARENT, window, screen->root, 0, 0, 1, 1, 0, XCB_WINDOW_CLASS_INPUT_OUTPUT, screen->root_visual,
        XCB_CW_EVENT_MASK, &events);
    clipboard = x11_atom(x, "CLIPBOARD");
    targets = x11_atom(x, "TARGETS");
    timestamp = x11_atom(x, "TIMESTAMP");
    formats[0] = x11_atom(x, "UTF8_STRING");
    formats[1] = x11_atom(x, "text/plain;charset=utf-8");
    formats[2] = x11_atom(x, "text/plain");
    files = x11_atom(x, "text/uri-list");
    bool app = true;
    for (;;) {
        take_events();
        // Another program copied something, and no app is left that could.
        if (!app && !owned) break;
        struct pollfd ready[] = {{.fd = xcb_get_file_descriptor(x), .events = POLLIN}, {.fd = app ? STDIN_FILENO : -1, .events = POLLIN}};
        if (poll(ready, 2, -1) > 0 && ready[1].revents) app = obey();
    }
    _exit(0);
}
