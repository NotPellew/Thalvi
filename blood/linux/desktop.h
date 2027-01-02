#pragma once
#include <stddef.h>
#include <stdint.h>

// Everything about the desktop that the program calls, as CALL(result, name, parameters, arguments). `host_linux.c` provides each
// one as `thalvi_<name>` and passes it to the desktop that runs. `dictate.blood`, `keys.blood`, `overlay.blood`, `screen.blood`, `field.blood` and
// `tasks.blood` say what they do.
#define DESKTOP_CALLS(CALL) \
    CALL(uint64_t, window_front, (void), ()) \
    CALL(int32_t, window_paste, (uint64_t window, const char *text, size_t length), (window, text, length)) \
    CALL(int32_t, window_paste_file, (uint64_t window, const char *path, size_t length), (window, path, length)) \
    CALL(int32_t, window_enter, (uint64_t window), (window)) \
    CALL(int32_t, window_settled, (void), ()) \
    CALL(void, window_paste_keys, (int32_t on), (on)) \
    CALL(uint64_t, window_name, (uint64_t window, char *out, size_t room), (window, out, room)) \
    CALL(uint64_t, window_title, (uint64_t window, char *out, size_t room), (window, out, room)) \
    CALL(int32_t, window_terminal, (uint64_t window), (window)) \
    CALL(int32_t, clipboard_restore, (uint64_t *told, size_t room), (told, room)) \
    CALL(int32_t, app_focus, (const char *classes, size_t classes_length, const char *programs, size_t programs_length, \
        const char *keys, size_t keys_length), (classes, classes_length, programs, programs_length, keys, keys_length)) \
    CALL(void, key_add, (uint32_t modifiers, uint32_t scan, uint32_t hold), (modifiers, scan, hold)) \
    CALL(int32_t, key_start, (void), ()) \
    CALL(int32_t, key_refused, (uint32_t row), (row)) \
    CALL(int32_t, key_next, (void), ()) \
    CALL(int32_t, key_age, (void), ()) \
    CALL(int32_t, key_list, (int32_t on), (on)) \
    CALL(int32_t, key_entered, (uint64_t window), (window)) \
    CALL(void, key_stop, (void), ()) \
    CALL(void, key_ask, (const char *rows, size_t length), (rows, length)) \
    CALL(int32_t, key_grant, (char *out, size_t room, uint64_t *length), (out, room, length)) \
    CALL(uint64_t, key_notes, (char *out, size_t room), (out, room)) \
    CALL(uint64_t, key_clock, (void), ()) \
    CALL(uint32_t, overlay_place, (void), ()) \
    CALL(int32_t, overlay_show, (uint32_t w, uint32_t h, const uint8_t *rgba, size_t length), (w, h, rgba, length)) \
    CALL(void, overlay_hide, (void), ()) \
    CALL(int32_t, overlay_clickable, (void), ()) \
    CALL(void, overlay_button, (uint32_t x, uint32_t y, uint32_t w, uint32_t h), (x, y, w, h)) \
    CALL(int32_t, overlay_clicked, (void), ()) \
    CALL(void, screen_watch, (void), ()) \
    CALL(void, field_listen, (int32_t on), (on)) \
    CALL(void, field_arm, (uint64_t window), (window)) \
    CALL(void, field_ask, (int32_t find), (find)) \
    CALL(int32_t, field_answer, (char *out, size_t room, uint64_t *length, int32_t *front), (out, room, length, front)) \
    CALL(void, menu_ask, (uint64_t window, const char *name, size_t length), (window, name, length)) \
    CALL(int32_t, menu_answer, (char *out, size_t room, uint64_t *length), (out, room, length)) \
    CALL(int32_t, menu_pick, (uint64_t window), (window))

// What a desktop may lack. The same numbers as in `dictate.blood`.
enum { LACKS_SUPPORT = 0, LACKS_APP_NAMES = 2, LACKS_PASTE = 3 };

typedef struct {
#define MEMBER(result, name, parameters, arguments) result (*name) parameters;
    DESKTOP_CALLS(MEMBER)
#undef MEMBER
    // Why it lacks that, in plain words; empty when it does not.
    const char *(*lacks)(int32_t what);
    // The work of the process that owns the clipboard. It never returns.
    void (*clipboard_serve)(void);
} desktop_t;

// The desktop this session runs. Never null: on one that Thalvi does not support, nothing works.
const desktop_t *desktop(void);

#define DECLARE_HYPRLAND(result, name, parameters, arguments) result hyprland_##name parameters;
#define DECLARE_GNOME(result, name, parameters, arguments) result gnome_##name parameters;
DESKTOP_CALLS(DECLARE_HYPRLAND)
DESKTOP_CALLS(DECLARE_GNOME)
#undef DECLARE_HYPRLAND
#undef DECLARE_GNOME

// The processes that outlive this one or its models.
#define CLIPBOARD_NAME "blood-clipboard"
#define KEY_GUARD_NAME "blood-key-guard"

// Has a forked child begin this program anew as the process `name`, with only its standard input: a fork shares the memory of the
// speech model and would hold it after the app freed it. Returns when that fails.
void helper_begin(const char *name);

const char *gnome_lacks(int32_t what);
void hyprland_clipboard_serve(void);
void gnome_clipboard_serve(void);
// The work of the process that gives the keys back. It never returns.
[[noreturn]] void hyprland_key_guard(void);
