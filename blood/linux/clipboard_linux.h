#pragma once
#include <stddef.h>

// Puts UTF-8 `text` on the clipboard and remembers what it replaces. False when that failed.
bool clipboard_take(const char *text, size_t length);

// Leaves the last text on the clipboard for good.
void clipboard_keep(void);
