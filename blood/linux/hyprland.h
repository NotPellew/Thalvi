#pragma once

// Connects to one of Hyprland's sockets, or returns -1.
int hyprland_connect(const char *socket_name);

// Hyprland's whole answer to `request`, kept until the next one; null when it gave none within a second.
const char *hyprland_ask(const char *request);

// Whether Hyprland did what `request` says.
bool hyprland_command(const char *request);
