#pragma once
#include <stdint.h>
#include <xcb/xcb.h>

// GNOME gives an X11 window and clipboard what it needs, where a Wayland one would have to take the focus.

// The server's root window, or null when it cannot be reached.
const xcb_screen_t *x11_screen(xcb_connection_t *x, int number);

// The atom called `name`, or 0.
xcb_atom_t x11_atom(xcb_connection_t *x, const char *name);

// The answer to the request `sequence`, to be freed, or null when there is none within 100 ms.
void *x11_reply(xcb_connection_t *x, unsigned int sequence);

// Whether an X11 server answers.
bool x11_works(void);

// Handles what has come for the overlay's window.
void gnome_overlay_catch_up(void);

// What `desktop_gnome.c` holds open to paste: ends it when it was not used for a while, or now.
void gnome_paste_rest(void);
void gnome_paste_leave(void);
