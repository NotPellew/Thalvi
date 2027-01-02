// The overlay's surface: a wlr-layer-shell layer on top of everything, never focused, and clicks pass
// through it. Every call comes from one thread, and none waits for the compositor except while a monitor
// gets its surface.
#include "overlay_linux.h"
#include "generated/viewporter.h"
#include "generated/wlr-layer-shell-unstable-v1.h"
#include "desktop.h"
#include "hyprland.h"
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>
#include <wayland-client.h>

// In points, as in overlay.blood.
enum { WIDTH = 460, HEIGHT = 200 };
enum { MAX_SCREENS = 16, FRAMES = 3 };
// How long the compositor may take to answer while a surface is made.
enum { ANSWER_MS = 100 };

typedef struct {
    uint32_t id;  // 0 when there is none.
    char name[32];
    struct wl_output *output;
    struct wl_surface *surface;
    struct wp_viewport *viewport;
    struct zwlr_layer_surface_v1 *layer;
    bool placed;  // The compositor said where it goes.
    bool mapped;  // It has a picture, if only an empty one.
} screen_t;

typedef struct {
    struct wl_buffer *buffer;
    uint8_t *pixels;
    bool busy;
} frame_t;

static struct {
    struct wl_display *display;
    struct wl_compositor *compositor;
    struct wl_shm *shm;
    struct wp_viewporter *viewporter;
    struct zwlr_layer_shell_v1 *shell;
    struct wl_buffer *empty;  // One transparent pixel.
    screen_t screens[MAX_SCREENS];
} way;

static screen_t *screen;  // The one in use.
static frame_t frames[FRAMES];
static uint8_t *latest;  // The newest picture, premultiplied BGRA, `width` x `height` pixels of the monitor.
static uint32_t width, height;
static bool waiting;  // `latest` is not on the screen yet.

static int64_t now_ms(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (int64_t)now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

static void drop_surface(screen_t *s) {
    if (s->layer) zwlr_layer_surface_v1_destroy(s->layer);
    if (s->viewport) wp_viewport_destroy(s->viewport);
    if (s->surface) wl_surface_destroy(s->surface);
    s->layer = nullptr;
    s->viewport = nullptr;
    s->surface = nullptr;
    s->placed = s->mapped = false;
}

// --- What the compositor says.

static void on_configure(void *data, struct zwlr_layer_surface_v1 *layer, uint32_t serial, uint32_t, uint32_t) {
    screen_t *s = data;
    zwlr_layer_surface_v1_ack_configure(layer, serial);
    if (s->mapped) wl_surface_commit(s->surface);
    s->placed = true;
}

static void on_closed(void *data, struct zwlr_layer_surface_v1 *) {
    drop_surface(data);
}

static const struct zwlr_layer_surface_v1_listener LAYER = {.configure = on_configure, .closed = on_closed};

static void on_name(void *data, struct wl_output *, const char *name) {
    screen_t *s = data;
    snprintf(s->name, sizeof s->name, "%s", name);
}

static void on_geometry(void *, struct wl_output *, int32_t, int32_t, int32_t, int32_t, int32_t, const char *, const char *, int32_t) {}
static void on_mode(void *, struct wl_output *, uint32_t, int32_t, int32_t, int32_t) {}
static void on_output_done(void *, struct wl_output *) {}
static void on_scale(void *, struct wl_output *, int32_t) {}
static void on_description(void *, struct wl_output *, const char *) {}

static const struct wl_output_listener OUTPUT = {.geometry = on_geometry, .mode = on_mode, .done = on_output_done,
    .scale = on_scale, .name = on_name, .description = on_description};

static void on_global(void *, struct wl_registry *registry, uint32_t id, const char *interface, uint32_t version) {
    if (strcmp(interface, wl_compositor_interface.name) == 0 && version >= 4) {
        way.compositor = wl_registry_bind(registry, id, &wl_compositor_interface, 4);
    } else if (strcmp(interface, wl_shm_interface.name) == 0) {
        way.shm = wl_registry_bind(registry, id, &wl_shm_interface, 1);
    } else if (strcmp(interface, wp_viewporter_interface.name) == 0) {
        way.viewporter = wl_registry_bind(registry, id, &wp_viewporter_interface, 1);
    } else if (strcmp(interface, zwlr_layer_shell_v1_interface.name) == 0) {
        way.shell = wl_registry_bind(registry, id, &zwlr_layer_shell_v1_interface, 1);
    } else if (strcmp(interface, wl_output_interface.name) == 0 && version >= 4) {
        for (screen_t *s = way.screens; s < way.screens + MAX_SCREENS; s++) {
            if (s->id != 0) continue;
            *s = (screen_t){.id = id, .output = wl_registry_bind(registry, id, &wl_output_interface, 4)};
            wl_output_add_listener(s->output, &OUTPUT, s);
            return;
        }
    }
}

static void on_global_remove(void *, struct wl_registry *, uint32_t id) {
    for (screen_t *s = way.screens; s < way.screens + MAX_SCREENS; s++) {
        if (s->id != id) continue;
        drop_surface(s);
        wl_output_release(s->output);
        *s = (screen_t){};
        if (screen == s) screen = nullptr;
    }
}

static const struct wl_registry_listener REGISTRY = {.global = on_global, .global_remove = on_global_remove};

static void on_release(void *data, struct wl_buffer *) {
    ((frame_t *)data)->busy = false;
}

static const struct wl_buffer_listener BUFFER = {.release = on_release};

static void on_answer(void *data, struct wl_callback *callback, uint32_t) {
    *(bool *)data = true;
    wl_callback_destroy(callback);
}

static const struct wl_callback_listener ANSWER = {.done = on_answer};

// Sends what is queued and handles what has come, waiting up to `ms` for more. False once the connection is lost.
static bool exchange(int ms) {
    while (wl_display_prepare_read(way.display) != 0) {
        if (wl_display_dispatch_pending(way.display) < 0) return false;
    }
    wl_display_flush(way.display);
    struct pollfd ready = {.fd = wl_display_get_fd(way.display), .events = POLLIN};
    if (poll(&ready, 1, ms) > 0) wl_display_read_events(way.display);
    else wl_display_cancel_read(way.display);
    return wl_display_dispatch_pending(way.display) >= 0;
}

static bool wait_for(const bool *done) {
    int64_t deadline = now_ms() + ANSWER_MS;
    while (!*done) {
        int64_t left = deadline - now_ms();
        if (left <= 0 || !exchange((int)left)) return false;
    }
    return true;
}

// --- Surfaces and pictures.

static bool make_frames(int32_t w, int32_t h, int count, frame_t *out) {
    size_t size = (size_t)w * (size_t)h * 4;
    int file = memfd_create("overlay", MFD_CLOEXEC);
    if (file < 0) return false;
    void *pixels = ftruncate(file, (off_t)(size * (size_t)count)) == 0
        ? mmap(nullptr, size * (size_t)count, PROT_READ | PROT_WRITE, MAP_SHARED, file, 0) : MAP_FAILED;
    if (pixels != MAP_FAILED) {
        struct wl_shm_pool *pool = wl_shm_create_pool(way.shm, file, (int32_t)size * count);
        for (int i = 0; i < count; i++) {
            out[i] = (frame_t){.pixels = (uint8_t *)pixels + size * (size_t)i,
                .buffer = wl_shm_pool_create_buffer(pool, (int32_t)size * i, w, h, w * 4, WL_SHM_FORMAT_ARGB8888)};
        }
        wl_shm_pool_destroy(pool);
    }
    close(file);
    return pixels != MAP_FAILED;
}

static void drop_frames(void) {
    for (int i = 0; i < FRAMES; i++) {
        if (frames[i].buffer) wl_buffer_destroy(frames[i].buffer);
    }
    if (frames[0].pixels) munmap(frames[0].pixels, (size_t)width * height * 4 * FRAMES);
    memset(frames, 0, sizeof frames);
    free(latest);
    latest = nullptr;
    waiting = false;
}

static bool resize(uint32_t w, uint32_t h) {
    if (latest && w == width && h == height) return true;
    drop_frames();
    if (!make_frames((int32_t)w, (int32_t)h, FRAMES, frames)) return false;
    width = w;
    height = h;
    latest = malloc((size_t)w * h * 4);
    for (int i = 0; i < FRAMES; i++) wl_buffer_add_listener(frames[i].buffer, &BUFFER, &frames[i]);
    return latest;
}

static void attach(screen_t *s, struct wl_buffer *buffer, int32_t points_wide, int32_t points_high) {
    wl_surface_attach(s->surface, buffer, 0, 0);
    wp_viewport_set_destination(s->viewport, points_wide, points_high);
    wl_surface_damage_buffer(s->surface, 0, 0, INT32_MAX, INT32_MAX);
    wl_surface_commit(s->surface);
    s->mapped = true;
}

// Puts `latest` on the screen if it waits, the surface has its place and a buffer is free.
static void present(void) {
    if (!waiting || !screen || !screen->placed) return;
    for (int i = 0; i < FRAMES; i++) {
        if (frames[i].busy) continue;
        memcpy(frames[i].pixels, latest, (size_t)width * height * 4);
        frames[i].busy = true;
        attach(screen, frames[i].buffer, WIDTH, HEIGHT);
        waiting = false;
        return;
    }
}

static void disconnect(void) {
    if (!way.display) return;
    drop_frames();
    // Everything else goes with the connection.
    wl_display_disconnect(way.display);
    memset(&way, 0, sizeof way);
    screen = nullptr;
}

static bool connect_display(void) {
    way.display = wl_display_connect(nullptr);
    if (!way.display) return false;
    wl_registry_add_listener(wl_display_get_registry(way.display), &REGISTRY, nullptr);
    // The first answer brings the globals, the second the names of the monitors.
    for (int i = 0; i < 2; i++) {
        bool answered = false;
        struct wl_callback *callback = wl_display_sync(way.display);
        wl_callback_add_listener(callback, &ANSWER, &answered);
        if (!wait_for(&answered)) return false;
    }
    frame_t empty;
    if (!way.compositor || !way.shm || !way.viewporter || !way.shell || !make_frames(1, 1, 1, &empty)) return false;
    way.empty = empty.buffer;
    return true;
}

static void make_surface(screen_t *s) {
    s->surface = wl_compositor_create_surface(way.compositor);
    s->viewport = wp_viewporter_get_viewport(way.viewporter, s->surface);
    struct wl_region *nothing = wl_compositor_create_region(way.compositor);
    wl_surface_set_input_region(s->surface, nothing);
    wl_region_destroy(nothing);
    // The name of the Rust app's overlay, so that Hyprland rules for it hold here too.
    s->layer = zwlr_layer_shell_v1_get_layer_surface(
        way.shell, s->surface, s->output, ZWLR_LAYER_SHELL_V1_LAYER_OVERLAY, "Thalvi overlay");
    zwlr_layer_surface_v1_add_listener(s->layer, &LAYER, s);
    zwlr_layer_surface_v1_set_anchor(s->layer, ZWLR_LAYER_SURFACE_V1_ANCHOR_TOP);
    zwlr_layer_surface_v1_set_size(s->layer, WIDTH, HEIGHT);
    zwlr_layer_surface_v1_set_keyboard_interactivity(s->layer, ZWLR_LAYER_SURFACE_V1_KEYBOARD_INTERACTIVITY_NONE);
    wl_surface_commit(s->surface);
}

// The focused monitor and its scale in percent, or 0.
static uint32_t focused_monitor(char name[32]) {
    const char *line = hyprland_ask("monitors");
    double scale = 0;
    while (line) {
        int focused = 0;
        if (sscanf(line, "Monitor %31s", name) == 1) scale = 0;
        else if (sscanf(line, "\tscale: %lf", &scale) != 1 && sscanf(line, "\tfocused: yes%n", &focused) == 0 && focused > 0) {
            return (uint32_t)(scale * 100 + 0.5);
        }
        line = strchr(line, '\n');
        if (line) line++;
    }
    return 0;
}

// Picks the focused monitor and returns its scale in percent, or 0 when there can be no overlay.
uint32_t hyprland_overlay_place(void) {
    char name[32];
    uint32_t percent = focused_monitor(name);
    if (percent == 0) return 0;
    if (way.display && !exchange(0)) disconnect();
    if (!way.display && !connect_display()) {
        disconnect();
        return 0;
    }
    screen_t *next = nullptr;
    for (screen_t *s = way.screens; s < way.screens + MAX_SCREENS; s++) {
        if (s->id != 0 && strcmp(s->name, name) == 0) next = s;
    }
    if (next != screen) hyprland_overlay_hide();
    screen = next;
    if (!screen) return 0;
    if (!screen->surface) {
        make_surface(screen);
        wait_for(&screen->placed);
    }
    // Hyprland rounds the scale it prints; the real one is a multiple of 1/120.
    uint32_t scale = (percent * 120 + 50) / 100;
    return resize((WIDTH * scale + 60) / 120, (HEIGHT * scale + 60) / 120) ? percent : 0;
}

// Shows premultiplied RGBA pixels at the top of the monitor `hyprland_overlay_place` picked, one to a pixel
// of the monitor. Negative on failure.
int32_t hyprland_overlay_show(uint32_t w, uint32_t h, const uint8_t *rgba, size_t length) {
    if (!screen || !screen->surface || length != (size_t)w * h * 4) return -1;
    // A rounded scale makes the picture a little larger or smaller than its place; its edges are empty.
    memset(latest, 0, (size_t)width * height * 4);
    int32_t shift = ((int32_t)width - (int32_t)w) / 2;
    uint32_t from = shift < 0 ? (uint32_t)-shift : 0, to = shift < 0 ? 0 : (uint32_t)shift;
    uint32_t columns = w < width ? w : width, rows = h < height ? h : height;
    for (uint32_t y = 0; y < rows; y++) {
        const uint8_t *in = rgba + ((size_t)y * w + from) * 4;
        uint8_t *out = latest + ((size_t)y * width + to) * 4;
        for (uint32_t x = 0; x < columns; x++, in += 4, out += 4) {
            out[0] = in[2];
            out[1] = in[1];
            out[2] = in[0];
            out[3] = in[3];
        }
    }
    waiting = true;
    overlay_catch_up();
    return screen && screen->surface ? 0 : -1;
}

void overlay_catch_up(void) {
    if (!way.display) return;
    if (!exchange(0)) {
        disconnect();
        return;
    }
    present();
    wl_display_flush(way.display);
}

// Hyprland hands no clicks to a layer that never gets the focus.
int32_t hyprland_overlay_clickable(void) {
    return 0;
}

void hyprland_overlay_button(uint32_t, uint32_t, uint32_t, uint32_t) {}

int32_t hyprland_overlay_clicked(void) {
    return 0;
}

// Surfaces stay, with an empty picture: Hyprland moves the keyboard focus when one goes.
void hyprland_overlay_hide(void) {
    waiting = false;
    if (!way.display) return;
    if (screen && screen->mapped) attach(screen, way.empty, 1, 1);
    wl_display_flush(way.display);
}
