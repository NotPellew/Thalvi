#pragma once
#include <stddef.h>

// Puts UTF-8 `text` on the clipboard and remembers what it replaces. False when that failed.
bool clipboard_take(const char *text, size_t length);

// Puts files on the clipboard for good, as the lines of a `text/uri-list`. False when that failed.
bool clipboard_take_file(const char *uris, size_t length);

// Leaves the last text on the clipboard for good.
void clipboard_keep(void);
