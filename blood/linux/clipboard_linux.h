#pragma once
#include <limits.h>
#include <stddef.h>
#include <stdint.h>

// Puts UTF-8 `text` on the clipboard and remembers what it replaces. False when that failed.
bool clipboard_take(const char *text, size_t length);

// Room for what `file_uri` writes.
enum { FILE_URI = 3 * PATH_MAX + 16 };

// Writes the file at `path` as a line of a `text/uri-list` and returns its length, or 0 when `path` is no whole path.
size_t file_uri(const char *path, size_t length, char out[FILE_URI]);

// Puts files on the clipboard for good, as the lines of a `text/uri-list`. False when that failed.
bool clipboard_take_file(const char *uris, size_t length);

// Leaves the last text on the clipboard for good.
void clipboard_keep(void);

// What the app sends to the process that owns the clipboard, followed by `length` bytes. It answers all but `KEEP`
// with an `answer_t`.
typedef enum { TAKE, TAKE_FILE, KEEP, RESTORE } op_t;
typedef struct {
    op_t op;
    size_t length;
} command_t;

// What became of what a paste replaced. The same numbers as in `dictate.blood`.
enum { PUT_BACK = 0, LOST = 1, NEWER = 2, NOTHING_KEPT = 3 };

typedef struct {
    bool ok;
    // For `RESTORE`: one of the numbers above, then how many formats and bytes a paste replaced, how many formats could not be
    // kept, and the microseconds it took to read them.
    int32_t result;
    uint64_t told[4];
} answer_t;

// Reads exactly `length` bytes; false when the other side is gone.
bool clipboard_receive(int fd, void *data, size_t length);
