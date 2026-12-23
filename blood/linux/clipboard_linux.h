#pragma once
#include <stddef.h>

// Puts UTF-8 `text` on the clipboard and remembers what it replaces. False when that failed.
bool clipboard_take(const char *text, size_t length);

// Puts files on the clipboard for good, as the lines of a `text/uri-list`. False when that failed.
bool clipboard_take_file(const char *uris, size_t length);

// Leaves the last text on the clipboard for good.
void clipboard_keep(void);

// What the app sends to the process that owns the clipboard, followed by `length` bytes. It answers all but `KEEP` with a bool.
typedef enum { TAKE, TAKE_FILE, KEEP, RESTORE } op_t;
typedef struct {
    op_t op;
    size_t length;
} command_t;

// Reads exactly `length` bytes; false when the other side is gone.
bool clipboard_receive(int fd, void *data, size_t length);
