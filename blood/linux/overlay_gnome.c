// The overlay's window on GNOME: one of XWayland that GNOME does not manage, so it stays on top, never gets the focus and is
// only there while something is shown. Clicks pass through it.
#include "desktop.h"
#include "gnome.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/uio.h>
#include <xcb/xcbext.h>

// In points, as in overlay.blood.
enum { WIDTH = 460, HEIGHT = 200 };
// How much of a picture one request carries: any server takes 256 KB.
enum { STRIP_BYTES = 200000 };
enum { MIN_DPI = 48, USUAL_DPI = 96 };

static struct {
    xcb_connection_t *x;
    const xcb_screen_t *screen;
    xcb_window_t window;
    xcb_gcontext_t gc;
    uint8_t *picture;  // Premultiplied BGRA, `width` x `height` pixels.
    uint32_t width, height;
} way;

static void disconnect(void) {
    // The window goes with the connection.
    if (way.x) xcb_disconnect(way.x);
    free(way.picture);
    memset(&way, 0, sizeof way);
}

// --- Two requests of extensions whose libraries are not worth another dependency.

typedef struct {
    int16_t x, y;
    uint16_t width, height;
} area_t;

// The primary monitor in pixels.
static bool primary_monitor(area_t *out) {
    static xcb_extension_t RANDR = {.name = "RANDR"};
    static const xcb_protocol_request_t GET_MONITORS = {.count = 2, .ext = &RANDR, .opcode = 42};
    struct {
        uint8_t major, minor;
        uint16_t length;
        uint32_t window;
        uint8_t active, unused[3];
    } request = {.window = way.screen->root, .active = 1};
    // The library uses the first two itself.
    struct iovec parts[4] = {[2] = {.iov_base = &request, .iov_len = sizeof request}, [3] = {}};
    typedef struct {
        uint32_t name;
        uint8_t primary, automatic;
        uint16_t outputs;
        area_t area;
        uint32_t millimeters[2];
    } monitor_t;
    uint8_t *reply = x11_reply(way.x, xcb_send_request(way.x, XCB_REQUEST_CHECKED, parts + 2, &GET_MONITORS));
    if (!reply) return false;
    uint32_t words, count;
    memcpy(&words, reply + 4, sizeof words);
    memcpy(&count, reply + 12, sizeof count);
    const uint8_t *at = reply + 32, *end = at + (size_t)words * 4;
    bool found = false, primary = false;
    for (uint32_t i = 0; i < count && !primary && at + sizeof(monitor_t) <= end; i++) {
        monitor_t monitor;
        memcpy(&monitor, at, sizeof monitor);
        primary = monitor.primary;
        if (primary || !found) *out = monitor.area;
        found = true;
        at += sizeof monitor + (size_t)monitor.outputs * 4;
    }
    free(reply);
    return found;
}

// Lets clicks through to the window below.
static void pass_clicks(void) {
    static xcb_extension_t SHAPE = {.name = "SHAPE"};
    static const xcb_protocol_request_t RECTANGLES = {.count = 2, .ext = &SHAPE, .opcode = 1, .isvoid = 1};
    enum { SET = 0, INPUT = 2 };
    struct {
        uint8_t major, minor;
        uint16_t length;
        uint8_t operation, kind, ordering, unused;
        uint32_t window;
        int16_t x, y;
    } request = {.operation = SET, .kind = INPUT, .window = way.window};
    struct iovec parts[4] = {[2] = {.iov_base = &request, .iov_len = sizeof request}, [3] = {}};
    xcb_send_request(way.x, 0, parts + 2, &RECTANGLES);
}

// --- Where it goes.

static xcb_get_property_reply_t *root_property(xcb_atom_t name, xcb_atom_t type) {
    return x11_reply(way.x, xcb_get_property(way.x, false, way.screen->root, name, type, 0, 1 << 14).sequence);
}

// The desktop's scale in percent, which GNOME tells X11 apps as the resolution of their text.
static uint32_t scale_percent(void) {
    xcb_get_property_reply_t *reply = root_property(XCB_ATOM_RESOURCE_MANAGER, XCB_ATOM_STRING);
    double dpi = USUAL_DPI;
    if (reply) {
        char *text = strndup(xcb_get_property_value(reply), (size_t)xcb_get_property_value_length(reply));
        char *found = text ? strstr(text, "Xft.dpi:") : nullptr;
        if (found && (sscanf(found, "Xft.dpi: %lf", &dpi) != 1 || dpi < MIN_DPI || dpi > 10 * USUAL_DPI)) dpi = USUAL_DPI;
        free(text);
    }
    free(reply);
    return (uint32_t)(dpi * 100 / USUAL_DPI + 0.5);
}

// How far down `monitor` GNOME's top bar reaches, in pixels.
static int32_t below_bar(const area_t *monitor) {
    // One area per monitor. All workspaces have the same.
    xcb_get_property_reply_t *reply = root_property(x11_atom(way.x, "_GTK_WORKAREAS_D0"), XCB_ATOM_CARDINAL);
    int32_t top = monitor->y;
    if (reply) {
        const uint32_t *areas = xcb_get_property_value(reply);
        for (int i = 0; (i + 1) * 16 <= xcb_get_property_value_length(reply); i++, areas += 4) {
            int32_t left = (int32_t)areas[0], y = (int32_t)areas[1];
            if (left >= monitor->x && left < monitor->x + monitor->width && y >= monitor->y && y < monitor->y + monitor->height) top = y;
        }
    }
    free(reply);
    return top;
}

static bool open_window(void) {
    int number;
    way.x = xcb_connect(nullptr, &number);
    way.screen = x11_screen(way.x, number);
    if (!way.screen) return false;
    xcb_visualid_t visual = 0;
    for (xcb_depth_iterator_t depths = xcb_screen_allowed_depths_iterator(way.screen); depths.rem > 0; xcb_depth_next(&depths)) {
        xcb_visualtype_iterator_t visuals = xcb_depth_visuals_iterator(depths.data);
        for (; depths.data->depth == 32 && visual == 0 && visuals.rem > 0; xcb_visualtype_next(&visuals)) {
            if (visuals.data->_class == XCB_VISUAL_CLASS_TRUE_COLOR) visual = visuals.data->visual_id;
        }
    }
    if (visual == 0) return false;
    xcb_colormap_t colors = xcb_generate_id(way.x);
    xcb_create_colormap(way.x, XCB_COLORMAP_ALLOC_NONE, colors, way.screen->root, visual);
    const uint32_t values[] = {0, 0, true, colors};
    way.window = xcb_generate_id(way.x);
    xcb_create_window(way.x, 32, way.window, way.screen->root, 0, 0, WIDTH, HEIGHT, 0, XCB_WINDOW_CLASS_INPUT_OUTPUT, visual,
        XCB_CW_BACK_PIXEL | XCB_CW_BORDER_PIXEL | XCB_CW_OVERRIDE_REDIRECT | XCB_CW_COLORMAP, values);
    pass_clicks();
    static const char NAME[] = "Thalvi overlay";
    const xcb_atom_t kind = x11_atom(way.x, "_NET_WM_WINDOW_TYPE_NOTIFICATION");
    xcb_change_property(way.x, XCB_PROP_MODE_REPLACE, way.window, x11_atom(way.x, "_NET_WM_WINDOW_TYPE"), XCB_ATOM_ATOM, 32, 1, &kind);
    xcb_change_property(way.x, XCB_PROP_MODE_REPLACE, way.window, XCB_ATOM_WM_NAME, XCB_ATOM_STRING, 8, sizeof NAME - 1, NAME);
    way.gc = xcb_generate_id(way.x);
    xcb_create_gc(way.x, way.gc, way.window, 0, nullptr);
    return true;
}

// Puts the window at the top of the primary monitor: X11 does not learn where the pointer is over Wayland windows. Returns the
// scale in percent, or 0 when there can be no overlay.
uint32_t gnome_overlay_place(void) {
    gnome_overlay_catch_up();
    if (!way.x && !open_window()) {
        disconnect();
        return 0;
    }
    area_t monitor = {};
    if (!primary_monitor(&monitor)) return 0;
    uint32_t percent = scale_percent(), width = (WIDTH * percent + 50) / 100, height = (HEIGHT * percent + 50) / 100;
    if (!way.picture || width != way.width || height != way.height) {
        free(way.picture);
        way.picture = malloc((size_t)width * height * 4);
        way.width = width;
        way.height = height;
    }
    const uint32_t place[] = {(uint32_t)(monitor.x + ((int32_t)monitor.width - (int32_t)width) / 2), (uint32_t)below_bar(&monitor), width, height};
    xcb_configure_window(way.x, way.window, XCB_CONFIG_WINDOW_X | XCB_CONFIG_WINDOW_Y | XCB_CONFIG_WINDOW_WIDTH | XCB_CONFIG_WINDOW_HEIGHT, place);
    xcb_flush(way.x);
    return way.picture ? percent : 0;
}

// Shows premultiplied RGBA pixels where `gnome_overlay_place` put the window. Negative on failure.
int32_t gnome_overlay_show(uint32_t w, uint32_t h, const uint8_t *rgba, size_t length) {
    if (!way.x || !way.picture || length != (size_t)w * h * 4) return -1;
    memset(way.picture, 0, (size_t)way.width * way.height * 4);
    uint32_t columns = w < way.width ? w : way.width, rows = h < way.height ? h : way.height;
    for (uint32_t y = 0; y < rows; y++) {
        const uint8_t *in = rgba + (size_t)y * w * 4;
        uint8_t *out = way.picture + (size_t)y * way.width * 4;
        for (uint32_t i = 0; i < columns; i++, in += 4, out += 4) {
            out[0] = in[2];
            out[1] = in[1];
            out[2] = in[0];
            out[3] = in[3];
        }
    }
    const uint32_t above = XCB_STACK_MODE_ABOVE, stride = way.width * 4, strip = STRIP_BYTES / stride;
    xcb_map_window(way.x, way.window);
    xcb_configure_window(way.x, way.window, XCB_CONFIG_WINDOW_STACK_MODE, &above);
    for (uint32_t y = 0; y < way.height; y += strip) {
        uint32_t lines = way.height - y < strip ? way.height - y : strip;
        xcb_put_image(way.x, XCB_IMAGE_FORMAT_Z_PIXMAP, way.window, way.gc, (uint16_t)way.width, (uint16_t)lines, 0, (int16_t)y, 0, 32,
            lines * stride, way.picture + (size_t)y * stride);
    }
    xcb_flush(way.x);
    return xcb_connection_has_error(way.x) ? -1 : 0;
}

void gnome_overlay_catch_up(void) {
    if (!way.x) return;
    // Errors of requests arrive here too, and none of them can be helped.
    for (xcb_generic_event_t *event; (event = xcb_poll_for_event(way.x));) free(event);
    if (xcb_connection_has_error(way.x)) disconnect();
}

void gnome_overlay_hide(void) {
    if (!way.x) return;
    xcb_unmap_window(way.x, way.window);
    xcb_flush(way.x);
}
