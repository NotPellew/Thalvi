// The way in for other programs of the same user: each connection asks one line and gets one line back. `port.c` is the same
// on both systems, and the rest is what each of them does in its own way.
#pragma once
#include <stddef.h>
#include <stdint.h>

// --- What each system provides.

// A connection to the app that runs with the data folder `folder`, in at most `ms`. When there is none, `why` says so in the
// numbers of `thalvi_port_ask`.
void *port_call(const char *folder, size_t length, int ms, int64_t *why);
// Reads what is there, waiting at most `ms` for something: 0 at the end, negative when it failed or took too long.
int64_t port_read(void *line, char *out, size_t room, int ms);
// Writes all of `text`, or returns false.
bool port_write(void *line, const char *text, size_t length, int ms);
void port_hang_up(void *line);
// Milliseconds that only go up.
uint64_t port_now(void);
void port_lock(void);
void port_unlock(void);
// Wakes everyone in `port_wait`, which is called with the lock held and has it again when it returns. Negative `ms` has no end.
void port_wake(void);
void port_wait(int ms);
// Runs `work` on a thread of its own that nobody waits for; false when there is none to be had.
bool port_start(void (*work)(void *), void *with);
// Reads the whole regular file at `path`, which ends with a zero, into memory that `free` gives back. Its length, or one of the
// numbers of `thalvi_port_file`. May take as long as a server that is gone.
int64_t port_file(const char *path, size_t length, uint64_t most, char **bytes);

// --- What `port.c` provides.

// Before the first connection, and once no more are taken.
void port_began(void);
void port_finish(void);
// Whether another connection may have a thread, which then calls `port_talk`. It hangs up by itself.
bool port_enter(void);
void port_leave(void);
void port_talk(void *line);
