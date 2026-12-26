// classless TITLE : map a window with a title and no app ID, so Hyprland lists
// it with an empty class. Stays mapped until killed. e2e-linux uses it for the
// #927 case: a window with an empty class must not break the client list for a
// paste into another window, and parked floating under the pointer it catches a
// focus jump when the overlay closes (#889). GTK cannot make one: it always
// sets an app ID (the application ID, else the program name).
//
// Build (as e2e-linux does at run time, with the repo's xdg-shell.xml; the same
// toolchain e2e/hyprland/held-modifier needs for its tools):
//   wayland-scanner client-header xdg-shell.xml xdg-shell-protocol.h
//   wayland-scanner private-code xdg-shell.xml xdg-shell-protocol.c
//   cc -O2 -o classless classless.c xdg-shell-protocol.c $(pkg-config --cflags --libs wayland-client)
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
static struct xdg_wm_base *wm_base;
static struct wl_surface *surface;
static struct wl_buffer *buffer;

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
    int fd = memfd_create("classless", 0);
    if (fd < 0 || ftruncate(fd, 4) < 0) {
        fprintf(stderr, "classless: cannot create the buffer fd\n");
        exit(1);
    }
    void *pixels = mmap(NULL, 4, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (pixels == MAP_FAILED) {
        fprintf(stderr, "classless: cannot mmap the buffer\n");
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

static void registry_global(void *data, struct wl_registry *r, uint32_t name, const char *interface, uint32_t version) {
    if (!strcmp(interface, wl_compositor_interface.name))
        compositor = wl_registry_bind(r, name, &wl_compositor_interface, version < 4 ? version : 4);
    else if (!strcmp(interface, wl_shm_interface.name))
        shm = wl_registry_bind(r, name, &wl_shm_interface, 1);
    else if (!strcmp(interface, xdg_wm_base_interface.name))
        wm_base = wl_registry_bind(r, name, &xdg_wm_base_interface, 1);
}
static void registry_global_remove(void *data, struct wl_registry *r, uint32_t name) {}
static const struct wl_registry_listener registry_listener = { registry_global, registry_global_remove };

int main(int argc, char **argv) {
    if (argc != 2) {
        fprintf(stderr, "usage: classless TITLE\n");
        return 2;
    }
    struct wl_display *display = wl_display_connect(NULL);
    if (!display) {
        fprintf(stderr, "classless: cannot connect to the wayland display\n");
        return 1;
    }
    struct wl_registry *registry = wl_display_get_registry(display);
    wl_registry_add_listener(registry, &registry_listener, NULL);
    wl_display_roundtrip(display);
    if (!compositor || !shm || !wm_base) {
        fprintf(stderr, "classless: the compositor is missing a needed global\n");
        return 1;
    }
    xdg_wm_base_add_listener(wm_base, &wm_base_listener, NULL);

    surface = wl_compositor_create_surface(compositor);
    struct xdg_surface *xdg_surface = xdg_wm_base_get_xdg_surface(wm_base, surface);
    xdg_surface_add_listener(xdg_surface, &xdg_surface_listener, NULL);
    struct xdg_toplevel *toplevel = xdg_surface_get_toplevel(xdg_surface);
    xdg_toplevel_add_listener(toplevel, &toplevel_listener, NULL);
    /* No xdg_toplevel_set_app_id: the window keeps an empty class. */
    xdg_toplevel_set_title(toplevel, argv[1]);
    wl_surface_commit(surface);

    while (wl_display_dispatch(display) != -1)
        ;
    fprintf(stderr, "classless: display error\n");
    return 1;
}
