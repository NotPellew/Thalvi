// modwatch LOGFILE : map a tiny window and log the seat's keyboard state as
// Wayland events, one flushed line each:
//   keymap <bytes>         (when the keymap arrives)
//   enter <nkeys>          (the window took keyboard focus)
//   modifiers <depressed>  (the current modifier mask; the first one after an
//                           enter is the state at that focus moment)
//   leave
// Focus the window with `hyprctl dispatch focuswindow address:...` to sample
// the modifier state at that moment. e2e/hyprland/held-modifier uses it to
// prove a modifier is really depressed and still held at paste time: a
// connected virtual keyboard alone proves nothing, and the hold tool cannot
// witness itself.
//
// Build (see e2e/hyprland/held-modifier, build_tools, which does this at run
// time):
//   wayland-scanner client-header xdg-shell.xml xdg-shell-protocol.h
//   wayland-scanner private-code xdg-shell.xml xdg-shell-protocol.c
//   cc -O2 -o modwatch modwatch.c xdg-shell-protocol.c $(pkg-config --cflags --libs wayland-client)
#define _GNU_SOURCE
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>
#include <wayland-client.h>
#include "xdg-shell-protocol.h"

static struct wl_compositor *compositor;
static struct wl_shm *shm;
static struct wl_seat *seat;
static struct wl_keyboard *keyboard;
static struct xdg_wm_base *wm_base;
static struct wl_surface *surface;
static struct wl_buffer *buffer;
static FILE *logfile;

static void wm_base_ping(void *data, struct xdg_wm_base *w, uint32_t serial) {
    xdg_wm_base_pong(w, serial);
}
static const struct xdg_wm_base_listener wm_base_listener = { wm_base_ping };

static void toplevel_configure(void *d, struct xdg_toplevel *t, int32_t width, int32_t height, struct wl_array *states) {}
static void toplevel_close(void *d, struct xdg_toplevel *t) {}
static const struct xdg_toplevel_listener toplevel_listener = { toplevel_configure, toplevel_close };

static void xdg_surface_configure(void *data, struct xdg_surface *xs, uint32_t serial) {
    xdg_surface_ack_configure(xs, serial);
    if (buffer)
        return;
    /* First configure: attach a 1x1 buffer and commit, which maps the window. */
    int fd = memfd_create("modwatch", 0);
    if (fd < 0 || ftruncate(fd, 4) < 0) {
        fprintf(stderr, "modwatch: cannot create the buffer fd\n");
        exit(1);
    }
    void *pixels = mmap(NULL, 4, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (pixels == MAP_FAILED) {
        fprintf(stderr, "modwatch: cannot mmap the buffer\n");
        exit(1);
    }
    memset(pixels, 0, 4);
    struct wl_shm_pool *pool = wl_shm_create_pool(shm, fd, 4);
    buffer = wl_shm_pool_create_buffer(pool, 0, 1, 1, 4, WL_SHM_FORMAT_ARGB8888);
    wl_shm_pool_destroy(pool);
    close(fd);
    wl_surface_attach(surface, buffer, 0, 0);
    wl_surface_damage(surface, 0, 0, 1, 1);
    wl_surface_commit(surface);
}
static const struct xdg_surface_listener xdg_surface_listener = { xdg_surface_configure };

static void seat_capabilities(void *data, struct wl_seat *s, uint32_t capabilities) {
    if ((capabilities & WL_SEAT_CAPABILITY_KEYBOARD) && !keyboard)
        keyboard = wl_seat_get_keyboard(s);
}
static void seat_name(void *data, struct wl_seat *s, const char *name) {}
static const struct wl_seat_listener seat_listener = { seat_capabilities, seat_name };

static void keyboard_keymap(void *data, struct wl_keyboard *k, uint32_t format, int32_t fd, uint32_t size) {
    fprintf(logfile, "keymap %u\n", size);
    fflush(logfile);
    close(fd);
}
static void keyboard_enter(void *d, struct wl_keyboard *k, uint32_t serial, struct wl_surface *s, struct wl_array *keys) {
    fprintf(logfile, "enter %zu\n", keys->size / sizeof(uint32_t));
    fflush(logfile);
}
static void keyboard_leave(void *d, struct wl_keyboard *k, uint32_t serial, struct wl_surface *s) {
    fprintf(logfile, "leave\n");
    fflush(logfile);
}
static void keyboard_key(void *d, struct wl_keyboard *k, uint32_t serial, uint32_t time, uint32_t key, uint32_t state) {}
static void keyboard_modifiers(void *d, struct wl_keyboard *k, uint32_t serial, uint32_t depressed, uint32_t latched, uint32_t locked, uint32_t group) {
    fprintf(logfile, "modifiers %u\n", depressed);
    fflush(logfile);
}
static void keyboard_repeat_info(void *d, struct wl_keyboard *k, int32_t rate, int32_t delay) {}
static const struct wl_keyboard_listener keyboard_listener = {
    keyboard_keymap, keyboard_enter, keyboard_leave, keyboard_key, keyboard_modifiers, keyboard_repeat_info
};

static void registry_global(void *data, struct wl_registry *r, uint32_t name, const char *interface, uint32_t version) {
    if (!strcmp(interface, wl_compositor_interface.name))
        compositor = wl_registry_bind(r, name, &wl_compositor_interface, version < 4 ? version : 4);
    else if (!strcmp(interface, wl_shm_interface.name))
        shm = wl_registry_bind(r, name, &wl_shm_interface, 1);
    else if (!strcmp(interface, wl_seat_interface.name))
        seat = wl_registry_bind(r, name, &wl_seat_interface, version < 5 ? version : 5);
    else if (!strcmp(interface, xdg_wm_base_interface.name))
        wm_base = wl_registry_bind(r, name, &xdg_wm_base_interface, 1);
}
static void registry_global_remove(void *data, struct wl_registry *r, uint32_t name) {}
static const struct wl_registry_listener registry_listener = { registry_global, registry_global_remove };

int main(int argc, char **argv) {
    if (argc != 2) {
        fprintf(stderr, "usage: modwatch LOGFILE\n");
        return 2;
    }
    logfile = fopen(argv[1], "w");
    if (!logfile) {
        fprintf(stderr, "modwatch: cannot open %s\n", argv[1]);
        return 1;
    }
    struct wl_display *display = wl_display_connect(NULL);
    if (!display) {
        fprintf(stderr, "modwatch: cannot connect to the wayland display\n");
        return 1;
    }
    struct wl_registry *registry = wl_display_get_registry(display);
    wl_registry_add_listener(registry, &registry_listener, NULL);
    wl_display_roundtrip(display);
    if (!compositor || !shm || !seat || !wm_base) {
        fprintf(stderr, "modwatch: the compositor is missing a needed global\n");
        return 1;
    }
    xdg_wm_base_add_listener(wm_base, &wm_base_listener, NULL);
    wl_seat_add_listener(seat, &seat_listener, NULL);
    wl_display_roundtrip(display);
    if (!keyboard) {
        fprintf(stderr, "modwatch: the seat has no keyboard capability\n");
        return 1;
    }
    wl_keyboard_add_listener(keyboard, &keyboard_listener, NULL);

    surface = wl_compositor_create_surface(compositor);
    struct xdg_surface *xdg_surface = xdg_wm_base_get_xdg_surface(wm_base, surface);
    xdg_surface_add_listener(xdg_surface, &xdg_surface_listener, NULL);
    struct xdg_toplevel *toplevel = xdg_surface_get_toplevel(xdg_surface);
    xdg_toplevel_add_listener(toplevel, &toplevel_listener, NULL);
    xdg_toplevel_set_app_id(toplevel, "org.thalvi.rig.Modwatch");
    xdg_toplevel_set_title(toplevel, "modwatch");
    wl_surface_commit(surface);

    while (wl_display_dispatch(display) != -1)
        ;
    fprintf(stderr, "modwatch: display error\n");
    return 1;
}
