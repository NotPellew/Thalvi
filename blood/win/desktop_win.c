// Pasting and switching apps.
#include <windows.h>
#include <shellapi.h>
#include <shlobj.h>
#include <dwmapi.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

enum { PASTED = 0, COPIED = 1 };
enum { NOT_OPEN = 1, NOT_FOCUSED = 2, NO_SUCH_KEY = 3 };

static int32_t last_error(void) {
    DWORD code = GetLastError();
    return code ? HRESULT_FROM_WIN32(code) : E_FAIL;
}

// The file name of the program `window` belongs to, such as "Code.exe"; empty when Windows does not tell.
static void program_of(HWND window, wchar_t *name, DWORD room) {
    wchar_t path[1024];
    DWORD pid = 0, length = ARRAYSIZE(path);
    name[0] = 0;
    GetWindowThreadProcessId(window, &pid);
    HANDLE process = pid ? OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid) : nullptr;
    if (!process) return;
    if (QueryFullProcessImageNameW(process, 0, path, &length)) {
        const wchar_t *slash = wcsrchr(path, L'\\');
        lstrcpynW(name, slash ? slash + 1 : path, (int)room);
    }
    CloseHandle(process);
}

typedef struct {
    const wchar_t *names;  // Lines, each ended by a line break; without them any app but Explorer counts.
    HWND found;
} search_t;

static BOOL CALLBACK match_window(HWND window, LPARAM at) {
    search_t *search = (search_t *)at;
    wchar_t name[MAX_PATH];
    BOOL cloaked = FALSE;
    if (!IsWindowVisible(window) || GetWindow(window, GW_OWNER) || (GetWindowLongW(window, GWL_EXSTYLE) & WS_EX_TOOLWINDOW)) return TRUE;
    DwmGetWindowAttribute(window, DWMWA_CLOAKED, &cloaked, sizeof cloaked);
    if (cloaked) return TRUE;
    program_of(window, name, ARRAYSIZE(name));
    if (!search->names && *name && lstrcmpiW(name, L"explorer.exe") != 0) {
        search->found = window;
        return FALSE;
    }
    for (const wchar_t *line = search->names; line && *name && *line;) {
        const wchar_t *end = wcschr(line, L'\n');
        if (!end) break;
        if (CompareStringOrdinal(line, (int)(end - line), name, -1, TRUE) == CSTR_EQUAL) {
            search->found = window;
            return FALSE;
        }
        line = end + 1;
    }
    return TRUE;
}

// The app window with one of these programs that was used last, or null.
static HWND find_window(const wchar_t *names) {
    search_t search = {.names = names};
    EnumWindows(match_window, (LPARAM)&search);
    return search.found;
}

// Whether `window` is the desktop or a part of the taskbar.
static bool is_shell(HWND window) {
    static const wchar_t *const SHELL[] = {
        L"Progman", L"WorkerW", L"Shell_TrayWnd", L"Shell_SecondaryTrayWnd", L"TopLevelWindowForOverflowXamlIsland"};
    wchar_t class[64], name[MAX_PATH];
    if (!GetClassNameW(window, class, ARRAYSIZE(class))) return false;
    for (size_t i = 0; i < ARRAYSIZE(SHELL); i++) {
        if (lstrcmpW(class, SHELL[i]) != 0) continue;
        program_of(window, name, ARRAYSIZE(name));
        return lstrcmpiW(name, L"explorer.exe") == 0;
    }
    return false;
}

// Brings `window` to the front; false when it is not there within 200 ms.
static bool focus(HWND window) {
    // Windows lets only the program that made the last input switch windows. This input does nothing else.
    INPUT nothing = {.type = INPUT_MOUSE};
    if (IsIconic(window)) ShowWindow(window, SW_RESTORE);
    SendInput(1, &nothing, sizeof nothing);
    SetForegroundWindow(window);
    for (int tries = 0; GetForegroundWindow() != window; tries++) {
        if (tries == 20) return false;
        Sleep(10);
    }
    return true;
}

// The window in front, or the app used last while the desktop or the taskbar is in front. 0 without one.
uint64_t thalvi_window_front(void) {
    HWND front = GetForegroundWindow();
    return (uint64_t)(uintptr_t)(front && is_shell(front) ? find_window(nullptr) : front);
}

// Whether `window` can be typed into now. A click on the desktop or the taskbar does not count as a change.
static bool reach(uint64_t window) {
    HWND wanted = (HWND)(uintptr_t)window, front = GetForegroundWindow();
    return wanted && (front == wanted || (front && is_shell(front) && IsWindow(wanted) && focus(wanted)));
}

static bool put(UINT format, const void *data, size_t size) {
    HGLOBAL memory = GlobalAlloc(GMEM_MOVEABLE, size);
    if (!memory) return false;
    void *target = GlobalLock(memory);
    if (target) {
        memcpy(target, data, size);
        GlobalUnlock(memory);
        // Windows owns the memory once this succeeds.
        if (SetClipboardData(format, memory)) return true;
    }
    GlobalFree(memory);
    return false;
}

// Another program can hold the clipboard for a moment.
static bool open_clipboard(void) {
    for (int tries = 0; tries < 20; tries++) {
        if (OpenClipboard(nullptr)) return true;
        Sleep(10);
    }
    return false;
}

enum { MAX_FORMATS = 128, MAX_BYTES = 32 << 20 };

// What a paste replaced on the clipboard, waiting to be put back.
static struct {
    struct { UINT format; HANDLE data; } clips[MAX_FORMATS];
    size_t count;
    DWORD written;  // The clipboard's sequence number once it held the dictation.
    bool pending;
    bool complete;
    size_t bytes;
    uint64_t took;  // Microseconds that copying it here took.
} before;

static void release(UINT format, HANDLE data) {
    if (!data) return;
    if (format == CF_ENHMETAFILE) DeleteEnhMetaFile(data);
    else GlobalFree(data);
}

static void forget(void) {
    for (size_t i = 0; i < before.count; i++) release(before.clips[i].format, before.clips[i].data);
    before.count = before.bytes = before.took = 0;
    before.pending = before.complete = false;
}

// Whether Windows makes `format` from another one the open clipboard holds.
static bool is_synthesized(UINT format) {
    switch (format) {
    case CF_TEXT: case CF_OEMTEXT: return IsClipboardFormatAvailable(CF_UNICODETEXT);
    case CF_BITMAP: case CF_PALETTE: return IsClipboardFormatAvailable(CF_DIB) || IsClipboardFormatAvailable(CF_DIBV5);
    case CF_METAFILEPICT: return IsClipboardFormatAvailable(CF_ENHMETAFILE);
    default: return false;
    }
}

// Whether `format` is a handle that only the program which copied it can duplicate.
static bool is_opaque(UINT format) {
    switch (format) {
    case CF_BITMAP: case CF_PALETTE: case CF_METAFILEPICT: case CF_OWNERDISPLAY:
    case CF_DSPBITMAP: case CF_DSPMETAFILEPICT: case CF_DSPENHMETAFILE: return true;
    default: return format >= CF_PRIVATEFIRST && format <= CF_GDIOBJLAST;
    }
}

static HANDLE duplicate(UINT format, size_t *room) {
    HANDLE data = GetClipboardData(format);
    if (!data) return nullptr;
    if (format == CF_ENHMETAFILE) return CopyEnhMetaFileW(data, nullptr);
    size_t size = GlobalSize(data);
    const void *source = size <= *room ? GlobalLock(data) : nullptr;
    if (!source) return nullptr;
    HGLOBAL memory = GlobalAlloc(GMEM_MOVEABLE, size);
    void *target = memory ? GlobalLock(memory) : nullptr;
    if (target) {
        memcpy(target, source, size);
        GlobalUnlock(memory);
        *room -= size;
    } else if (memory) {
        GlobalFree(memory);
        memory = nullptr;
    }
    GlobalUnlock(data);
    return memory;
}

static uint64_t now_us(void) {
    LARGE_INTEGER now, frequency;
    QueryPerformanceCounter(&now);
    QueryPerformanceFrequency(&frequency);
    return (uint64_t)(now.QuadPart / frequency.QuadPart * 1000000 + now.QuadPart % frequency.QuadPart * 1000000 / frequency.QuadPart);
}

// Copies everything on the open clipboard into `before`, or marks it incomplete.
static void remember_all(void) {
    size_t room = MAX_BYTES;
    SetLastError(ERROR_SUCCESS);
    for (UINT format = 0; (format = EnumClipboardFormats(format));) {
        if (is_synthesized(format)) continue;
        if (is_opaque(format) || before.count == MAX_FORMATS) return;
        HANDLE data = duplicate(format, &room);
        if (!data) return;
        before.clips[before.count].format = format;
        before.clips[before.count++].data = data;
        before.bytes = MAX_BYTES - room;
        SetLastError(ERROR_SUCCESS);
    }
    before.complete = GetLastError() == ERROR_SUCCESS;
}

static void remember(void) {
    forget();
    uint64_t begun = now_us();
    remember_all();
    before.took = now_us() - begun;
}

// Replaces what the open clipboard holds with `before`.
static bool put_back(void) {
    bool ok = before.complete && EmptyClipboard();
    for (size_t i = 0; ok && i < before.count; i++) {
        ok = SetClipboardData(before.clips[i].format, before.clips[i].data) != nullptr;
        // Windows owns the data now.
        if (ok) before.clips[i].data = nullptr;
    }
    forget();
    return ok;
}

// What became of what a paste replaced. The same numbers as in `dictate.blood`.
enum { PUT_BACK = 0, LOST = 1, NEWER = 2, NOTHING_KEPT = 3 };

// Puts back what the last paste replaced, unless something newer was copied since. `told` gets how many formats that was and how
// many bytes, how many formats could not be kept, and the microseconds it took to read them.
int32_t thalvi_clipboard_restore(uint64_t *told, size_t room) {
    const uint64_t facts[] = {before.count, before.bytes, 0, before.took};
    memcpy(told, facts, (room < ARRAYSIZE(facts) ? room : ARRAYSIZE(facts)) * sizeof *facts);
    if (!before.pending) return NOTHING_KEPT;
    if (!before.complete || !open_clipboard()) {
        forget();
        return LOST;
    }
    int32_t result = NEWER;
    if (GetClipboardSequenceNumber() == before.written) result = put_back() ? PUT_BACK : LOST;
    else forget();
    CloseClipboard();
    return result;
}

// Puts `data` on the clipboard, kept out of the clipboard history and cloud sync, and remembers what it replaces.
static int32_t offer(UINT format, const void *data, size_t size) {
    static const wchar_t *const MARKS[] = {
        L"ExcludeClipboardContentFromMonitorProcessing", L"CanIncludeInClipboardHistory", L"CanUploadToCloudClipboard"};
    const DWORD no = 0;
    if (!open_clipboard()) return last_error();
    // The dictation before this one may still be there, waiting for what it replaced.
    if (!before.pending || GetClipboardSequenceNumber() != before.written) remember();
    bool ok = EmptyClipboard();
    for (size_t i = 0; ok && i < ARRAYSIZE(MARKS); i++) ok = put(RegisterClipboardFormatW(MARKS[i]), &no, sizeof no);
    ok = ok && put(format, data, size);
    int32_t result = ok ? S_OK : last_error();
    if (!ok) put_back();
    CloseClipboard();
    // Closing raises the number once more.
    before.written = GetClipboardSequenceNumber();
    before.pending = ok;
    return result;
}

static int32_t copy(const char *text, size_t length) {
    static wchar_t wide[65536];
    int units = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, text, (int)length, wide, ARRAYSIZE(wide) - 1);
    if (units == 0) return last_error();
    // Some programs show a lone line feed as no break at all.
    int breaks = 0;
    for (int i = 0; i < units; i++) breaks += wide[i] == L'\n';
    if (units + breaks >= (int)ARRAYSIZE(wide)) return E_OUTOFMEMORY;
    for (int from = units, to = units + breaks; from < to;) {
        wide[--to] = wide[--from];
        if (wide[from] == L'\n') wide[--to] = L'\r';
    }
    units += breaks;
    wide[units] = 0;
    return offer(CF_UNICODETEXT, wide, ((size_t)units + 1) * sizeof(wchar_t));
}

// Waits until the user holds no modifier, which would join the keys sent; false when they hold one on.
static bool hands_off(void) {
    static const int MODIFIERS[] = {VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN};
    for (int tries = 0; tries < 100; tries++) {
        bool held = false;
        for (size_t i = 0; i < ARRAYSIZE(MODIFIERS); i++) held |= (GetAsyncKeyState(MODIFIERS[i]) & 0x8000) != 0;
        if (!held) return true;
        Sleep(10);
    }
    return false;
}

// Presses `keys` together, in order, and lets them go again. A partly sent chord leaves no key down.
static bool press(const WORD *keys, UINT count) {
    INPUT inputs[16] = {};
    if (count == 0 || 2 * count > ARRAYSIZE(inputs) || !hands_off()) return false;
    for (UINT i = 0; i < count; i++) {
        inputs[i] = (INPUT){.type = INPUT_KEYBOARD, .ki = {.wVk = keys[i]}};
        inputs[2 * count - 1 - i] = (INPUT){.type = INPUT_KEYBOARD, .ki = {.wVk = keys[i], .dwFlags = KEYEVENTF_KEYUP}};
    }
    UINT sent = SendInput(2 * count, inputs, sizeof inputs[0]);
    if (sent == 2 * count) return true;
    if (sent > 0) SendInput(count, &inputs[count], sizeof inputs[0]);
    return false;
}

// Copies UTF-8 `text`, then presses Ctrl+V if `window` is still in front. Text that was not pasted stays on
// the clipboard for good.
int32_t thalvi_window_paste(uint64_t window, const char *text, size_t length) {
    static const WORD PASTE[] = {VK_CONTROL, 'V'};
    int32_t copied = copy(text, length);
    if (FAILED(copied)) return copied;
    if (reach(window) && press(PASTE, ARRAYSIZE(PASTE))) return PASTED;
    forget();
    return COPIED;
}

// Copies the file at `path`, then presses Ctrl+V if `window` is still in front. It stays on the clipboard.
int32_t thalvi_window_paste_file(uint64_t window, const char *path, size_t length) {
    static const WORD PASTE[] = {VK_CONTROL, 'V'};
    struct { DROPFILES head; wchar_t names[1024]; } drop = {.head = {.pFiles = sizeof(DROPFILES), .fWide = TRUE}};
    // The list of names ends with a second zero.
    int units = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, path, (int)length, drop.names, ARRAYSIZE(drop.names) - 2);
    if (units == 0) return last_error();
    for (int i = 0; i < units; i++) if (drop.names[i] == L'/') drop.names[i] = L'\\';
    int32_t copied = offer(CF_HDROP, &drop, sizeof drop.head + ((size_t)units + 2) * sizeof(wchar_t));
    if (FAILED(copied)) return copied;
    forget();
    return reach(window) && press(PASTE, ARRAYSIZE(PASTE)) ? PASTED : COPIED;
}

// Presses Enter if `window` is still in front.
int32_t thalvi_window_enter(uint64_t window) {
    static const WORD ENTER[] = {VK_RETURN};
    return reach(window) && press(ENTER, ARRAYSIZE(ENTER)) ? 0 : 1;
}

// Whatever the last paste or Enter did, it did at once.
int32_t thalvi_window_settled(void) {
    return 0;
}

// Windows asks nobody before a key is pressed.
void thalvi_window_paste_keys(int32_t) {}

// Windows lacks nothing that Thalvi needs.
uint64_t thalvi_app_lacks(int32_t, char *, size_t) {
    return 0;
}

// Writes the name of the window's program as UTF-8 and returns its length.
uint64_t thalvi_window_name(uint64_t window, char *out, size_t room) {
    wchar_t name[MAX_PATH];
    program_of((HWND)(uintptr_t)window, name, ARRAYSIZE(name));
    int length = WideCharToMultiByte(CP_UTF8, 0, name, lstrlenW(name), out, (int)room, nullptr, nullptr);
    return length > 0 ? (uint64_t)length : 0;
}

// Writes the title of `window` as UTF-8 and returns its length.
uint64_t thalvi_window_title(uint64_t window, char *out, size_t room) {
    wchar_t title[512];
    int units = GetWindowTextW((HWND)(uintptr_t)window, title, ARRAYSIZE(title));
    int length = units > 0 ? WideCharToMultiByte(CP_UTF8, 0, title, units, out, (int)room, nullptr, nullptr) : 0;
    return length > 0 ? (uint64_t)length : 0;
}

// Whether `window` is a terminal: the console host or Windows Terminal.
int32_t thalvi_window_terminal(uint64_t window) {
    wchar_t class[64];
    if (!GetClassNameW((HWND)(uintptr_t)window, class, ARRAYSIZE(class))) return 0;
    return lstrcmpW(class, L"ConsoleWindowClass") == 0 || lstrcmpW(class, L"CASCADIA_HOSTING_WINDOW_CLASS") == 0;
}

// The virtual key called `name`, or 0.
static WORD key_named(const char *name, size_t length) {
    static const struct { const char *name; WORD key; } KEYS[] = {
        {"ctrl", VK_CONTROL}, {"shift", VK_SHIFT}, {"alt", VK_MENU}, {"logo", VK_LWIN}, {"return", VK_RETURN},
        {"enter", VK_RETURN}, {"tab", VK_TAB}, {"escape", VK_ESCAPE}, {"space", VK_SPACE}, {"backspace", VK_BACK}};
    if (length == 1 && ((name[0] >= 'a' && name[0] <= 'z') || (name[0] >= 'A' && name[0] <= 'Z'))) return (WORD)(name[0] & ~0x20);
    if (length == 1 && name[0] >= '0' && name[0] <= '9') return (WORD)name[0];
    for (size_t i = 0; i < ARRAYSIZE(KEYS); i++) {
        if (strlen(KEYS[i].name) == length && _strnicmp(KEYS[i].name, name, length) == 0) return KEYS[i].key;
    }
    int number = (length == 2 || length == 3) && (name[0] | 0x20) == 'f' ? atoi(name + 1) : 0;
    return number >= 1 && number <= 24 ? (WORD)(VK_F1 + number - 1) : 0;
}

// Brings the app with one of these programs to the front, then presses its shortcut. All lists are lines.
int32_t thalvi_app_focus(const char *, size_t, const char *programs, size_t programs_length, const char *keys, size_t keys_length) {
    wchar_t names[4096];
    WORD chord[8];
    UINT count = 0;
    for (size_t at = 0; at < keys_length;) {
        const char *end = memchr(keys + at, '\n', keys_length - at);
        size_t length = end ? (size_t)(end - keys) - at : keys_length - at;
        if (count == ARRAYSIZE(chord) || !(chord[count++] = key_named(keys + at, length))) return NO_SUCH_KEY;
        at += length + 1;
    }
    int units = MultiByteToWideChar(CP_UTF8, 0, programs, (int)programs_length, names, ARRAYSIZE(names) - 1);
    names[units] = 0;
    HWND window = *names ? find_window(names) : nullptr;
    if (!window) return NOT_OPEN;
    if (!focus(window)) return NOT_FOCUSED;
    return count == 0 || press(chord, count) ? 0 : NOT_FOCUSED;
}

// Opens a web address in the default browser.
// Starts the settings window, which is next to this program, or in `settings` where both are built.
// It opens at `page` unless that is empty.
int32_t thalvi_app_settings(const char *page, size_t length) {
    static const wchar_t *const PLACES[] = {L"thalvi-settings.exe", L"settings\\thalvi-settings.exe"};
    wchar_t path[1024], arguments[64] = L"--page ";
    DWORD size = GetModuleFileNameW(nullptr, path, ARRAYSIZE(path));
    wchar_t *name = size > 0 && size < ARRAYSIZE(path) ? wcsrchr(path, L'\\') : nullptr;
    if (!name) return 1;
    int start = lstrlenW(arguments);
    int units = length > 0 ? MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, page, (int)length, arguments + start, ARRAYSIZE(arguments) - 1 - start) : 0;
    if (length > 0 && units == 0) return 1;
    arguments[start + units] = 0;
    for (size_t i = 0; i < ARRAYSIZE(PLACES); i++) {
        if (name + 1 + lstrlenW(PLACES[i]) >= path + ARRAYSIZE(path)) return 1;
        lstrcpyW(name + 1, PLACES[i]);
        if (GetFileAttributesW(path) != INVALID_FILE_ATTRIBUTES) return (INT_PTR)ShellExecuteW(nullptr, L"open", path, length > 0 ? arguments : nullptr, nullptr, SW_SHOWNORMAL) > 32 ? 0 : 1;
    }
    return 1;
}

// Runs this program's `transcript` with `arguments`, a line each, on its own; nonzero when it cannot be started. The names of
// recordings have no quotation marks.
int32_t thalvi_app_transcript(const char *arguments, size_t length) {
    wchar_t path[1024], text[1024], command[3072];
    STARTUPINFOW how = {.cb = sizeof how};
    PROCESS_INFORMATION started;
    DWORD size = GetModuleFileNameW(nullptr, path, ARRAYSIZE(path));
    int units = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, arguments, (int)length, text, ARRAYSIZE(text) - 1);
    if (size == 0 || size >= ARRAYSIZE(path) || units == 0) return 1;
    text[units] = 0;
    lstrcpyW(command, L"\"");
    lstrcatW(command, path);
    lstrcatW(command, L"\" transcript \"");
    wchar_t *at = command + lstrlenW(command);
    for (const wchar_t *c = text; *c && at < command + ARRAYSIZE(command) - 5; c++) {
        if (*c != L'\n') { *at++ = *c; continue; }
        *at++ = L'"';
        *at++ = L' ';
        *at++ = L'"';
    }
    *at++ = L'"';
    *at = 0;
    // Without a console it asks in a window.
    if (!CreateProcessW(path, command, nullptr, nullptr, FALSE, DETACHED_PROCESS, nullptr, nullptr, &how, &started)) return 1;
    CloseHandle(started.hThread);
    CloseHandle(started.hProcess);
    return 0;
}

int32_t thalvi_url_open(const char *url, size_t length) {
    wchar_t wide[4096];
    int units = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, url, (int)length, wide, ARRAYSIZE(wide) - 1);
    if (units == 0) return 1;
    wide[units] = 0;
    // Success is a value above 32.
    return (INT_PTR)ShellExecuteW(nullptr, L"open", wide, nullptr, nullptr, SW_SHOWNORMAL) > 32 ? 0 : 1;
}
