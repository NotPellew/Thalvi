#pragma once
#include <stddef.h>
#include <stdint.h>

// Connects to one of Hyprland's sockets, or returns -1.
int hyprland_connect(const char *socket_name);

// Hyprland's whole answer to `request`, kept until the next one; null when it gave none within a second.
const char *hyprland_ask(const char *request);

// Whether Hyprland did what `request` says.
bool hyprland_command(const char *request);

// The same as `hyprland_ask` for any thread, with the answer in `out`; false when it gave none or a longer one.
bool hyprland_read(const char *request, char *out, size_t room);

// Hyprland's address of the window in front, or 0.
uint64_t thalvi_window_front(void);
