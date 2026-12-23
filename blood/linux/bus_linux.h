#pragma once
#include <systemd/sd-bus.h>

// Starts the thread that talks to the session's bus, unless it runs. False when that is impossible.
bool bus_start(void);
// Has the thread look at what changed.
void bus_wake(void);
void bus_stop(void);

// Called on that thread: whenever it woke, with whether `bus` is a new connection. Negative when the bus is lost.
int tray_serve(sd_bus *bus, bool fresh);

// Waits until `bus` or whoever writes to the eventfd `wake` wants something, for `idle_ms` at most, or for good if that is
// negative. There may be no bus.
void bus_wait(sd_bus *bus, int wake, int idle_ms);
