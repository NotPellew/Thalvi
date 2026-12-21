// vkhold MASK : hold a modifier on a virtual keyboard that uploads the seat's own keymap.
//
// MASK is the xkb modifier mask: 1 shift, 4 ctrl, 8 alt; 0 connects the keyboard
// holding nothing. The keyboard uploads the keymap the seat sends us, so targets
// decode compositor-sent keys (hyprctl dispatch sendshortcut) exactly as they do
// with no second keyboard connected. On SIGTERM/SIGINT it sends the key release
// and zero modifiers before exiting, so no later window is told a key is still
// down; the keyboard's destruction then releases everything else.
//
// wtype cannot be used for this: it uploads a minimal keymap built from the keys
// it types (measured 1509 bytes without text, 1544 with, against the seat's
// 34206), and targets then cannot decode sendshortcut keys against it. Measured
// on Hyprland 0.53.3 with a WAYLAND_DEBUG client; see e2e/hyprland/held-modifier.
//
// Build (see e2e/hyprland/held-modifier, which does this at run time):
//   wayland-scanner client-header virtual-keyboard-unstable-v1.xml vk-protocol.h
//   wayland-scanner private-code virtual-keyboard-unstable-v1.xml vk-protocol.c
//   cc -O2 -o vkhold vkhold.c vk-protocol.c $(pkg-config --cflags --libs wayland-client)
#define _GNU_SOURCE
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <wayland-client.h>
#include "vk-protocol.h"

static struct wl_seat *seat;
static struct wl_keyboard *keyboard;
static struct zwp_virtual_keyboard_manager_v1 *manager;
static int keymap_fd = -1;
static uint32_t keymap_size;
static volatile sig_atomic_t stop;

static void on_stop(int sig) {
    (void)sig;
    stop = 1;
}

static void seat_capabilities(void *data, struct wl_seat *s, uint32_t capabilities) {
    if ((capabilities & WL_SEAT_CAPABILITY_KEYBOARD) && !keyboard)
        keyboard = wl_seat_get_keyboard(s);
}
static void seat_name(void *data, struct wl_seat *s, const char *name) {}
static const struct wl_seat_listener seat_listener = { seat_capabilities, seat_name };

static void keyboard_keymap(void *data, struct wl_keyboard *k, uint32_t format, int32_t fd, uint32_t size) {
    if (format != WL_KEYBOARD_KEYMAP_FORMAT_XKB_V1 || keymap_fd >= 0) {
        close(fd);
        return;
    }
    keymap_fd = fd;
    keymap_size = size;
}
static void keyboard_enter(void *d, struct wl_keyboard *k, uint32_t serial, struct wl_surface *s, struct wl_array *keys) {}
static void keyboard_leave(void *d, struct wl_keyboard *k, uint32_t serial, struct wl_surface *s) {}
static void keyboard_key(void *d, struct wl_keyboard *k, uint32_t serial, uint32_t time, uint32_t key, uint32_t state) {}
static void keyboard_modifiers(void *d, struct wl_keyboard *k, uint32_t serial, uint32_t depressed, uint32_t latched, uint32_t locked, uint32_t group) {}
static void keyboard_repeat_info(void *d, struct wl_keyboard *k, int32_t rate, int32_t delay) {}
static const struct wl_keyboard_listener keyboard_listener = {
    keyboard_keymap, keyboard_enter, keyboard_leave, keyboard_key, keyboard_modifiers, keyboard_repeat_info
};

static void registry_global(void *data, struct wl_registry *r, uint32_t name, const char *interface, uint32_t version) {
    if (!strcmp(interface, wl_seat_interface.name))
        seat = wl_registry_bind(r, name, &wl_seat_interface, version < 5 ? version : 5);
    else if (!strcmp(interface, zwp_virtual_keyboard_manager_v1_interface.name))
        manager = wl_registry_bind(r, name, &zwp_virtual_keyboard_manager_v1_interface, 1);
}
static void registry_global_remove(void *data, struct wl_registry *r, uint32_t name) {}
static const struct wl_registry_listener registry_listener = { registry_global, registry_global_remove };

int main(int argc, char **argv) {
    if (argc != 2) {
        fprintf(stderr, "usage: vkhold MASK (1 shift, 4 ctrl, 8 alt, 0 none)\n");
        return 2;
    }
    int mask = atoi(argv[1]);
    /* evdev codes: KEY_LEFTSHIFT 42, KEY_LEFTCTRL 29, KEY_LEFTALT 56 */
    int key = mask == 1 ? 42 : mask == 4 ? 29 : mask == 8 ? 56 : 0;

    struct wl_display *display = wl_display_connect(NULL);
    if (!display) {
        fprintf(stderr, "vkhold: cannot connect to the wayland display\n");
        return 1;
    }
    struct wl_registry *registry = wl_display_get_registry(display);
    wl_registry_add_listener(registry, &registry_listener, NULL);
    wl_display_roundtrip(display);
    if (!seat || !manager) {
        fprintf(stderr, "vkhold: the compositor offers no seat or virtual-keyboard manager\n");
        return 1;
    }
    wl_seat_add_listener(seat, &seat_listener, NULL);
    wl_display_roundtrip(display);
    if (!keyboard) {
        fprintf(stderr, "vkhold: the seat has no keyboard capability\n");
        return 1;
    }
    wl_keyboard_add_listener(keyboard, &keyboard_listener, NULL);
    wl_display_roundtrip(display);
    if (keymap_fd < 0) {
        fprintf(stderr, "vkhold: the seat sent no keymap\n");
        return 1;
    }

    struct zwp_virtual_keyboard_v1 *vk = zwp_virtual_keyboard_manager_v1_create_virtual_keyboard(manager, seat);
    zwp_virtual_keyboard_v1_keymap(vk, WL_KEYBOARD_KEYMAP_FORMAT_XKB_V1, dup(keymap_fd), keymap_size);
    if (key)
        zwp_virtual_keyboard_v1_key(vk, 0, key, WL_KEYBOARD_KEY_STATE_PRESSED);
    zwp_virtual_keyboard_v1_modifiers(vk, mask, 0, 0, 0);
    wl_display_roundtrip(display);

    struct sigaction sa;
    memset(&sa, 0, sizeof sa);
    sa.sa_handler = on_stop;
    sigaction(SIGTERM, &sa, NULL);
    sigaction(SIGINT, &sa, NULL);
    while (!stop)
        pause();

    /* Release cleanly before the keyboard disappears: the key release and zero
       modifiers, so no later window is told a key is still down. */
    if (key)
        zwp_virtual_keyboard_v1_key(vk, 0, key, WL_KEYBOARD_KEY_STATE_RELEASED);
    zwp_virtual_keyboard_v1_modifiers(vk, 0, 0, 0, 0);
    wl_display_roundtrip(display);
    return 0;
}
