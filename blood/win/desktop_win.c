// The dictation key and pasting. Every key call comes from the thread that registered the key.
#include <windows.h>
#include <stdint.h>
#include <string.h>

enum { KEY_ID = 1 };
enum { PASTED = 0, COPIED = 1 };

static int32_t last_error(void) {
    DWORD code = GetLastError();
    return code ? HRESULT_FROM_WIN32(code) : E_FAIL;
}

// Takes the virtual key `vk` away from every other program. Fails when another one has it.
int32_t thalvi_key_register(uint32_t vk) {
    return RegisterHotKey(nullptr, KEY_ID, MOD_NOREPEAT, vk) ? S_OK : last_error();
}

void thalvi_key_unregister(void) {
    UnregisterHotKey(nullptr, KEY_ID);
}

// Whether the key was pressed since the last call.
uint32_t thalvi_key_pressed(void) {
    MSG message;
    uint32_t pressed = 0;
    while (PeekMessageW(&message, nullptr, WM_HOTKEY, WM_HOTKEY, PM_REMOVE)) pressed = 1;
    return pressed;
}

uint32_t thalvi_key_held(uint32_t vk) {
    return (GetAsyncKeyState((int)vk) & 0x8000) != 0;
}

uint64_t thalvi_window_front(void) {
    return (uint64_t)(uintptr_t)GetForegroundWindow();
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
} before;

static void release(UINT format, HANDLE data) {
    if (!data) return;
    if (format == CF_ENHMETAFILE) DeleteEnhMetaFile(data);
    else GlobalFree(data);
}

static void forget(void) {
    for (size_t i = 0; i < before.count; i++) release(before.clips[i].format, before.clips[i].data);
    before.count = 0;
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

// Copies everything on the open clipboard into `before`, or marks it incomplete.
static void remember(void) {
    forget();
    size_t room = MAX_BYTES;
    SetLastError(ERROR_SUCCESS);
    for (UINT format = 0; (format = EnumClipboardFormats(format));) {
        if (is_synthesized(format)) continue;
        if (is_opaque(format) || before.count == MAX_FORMATS) return;
        HANDLE data = duplicate(format, &room);
        if (!data) return;
        before.clips[before.count].format = format;
        before.clips[before.count++].data = data;
        SetLastError(ERROR_SUCCESS);
    }
    before.complete = GetLastError() == ERROR_SUCCESS;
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

// Puts back what the last paste replaced, unless something newer was copied since. Positive when that
// was impossible.
int32_t thalvi_clipboard_restore(void) {
    if (!before.pending) return 0;
    if (!before.complete || !open_clipboard()) {
        forget();
        return 1;
    }
    bool ok = true;
    if (GetClipboardSequenceNumber() == before.written) ok = put_back();
    else forget();
    CloseClipboard();
    return !ok;
}

// Puts `text` on the clipboard, kept out of the clipboard history and cloud sync, and remembers what it replaces.
static int32_t copy(const char *text, size_t length) {
    static const wchar_t *const MARKS[] = {
        L"ExcludeClipboardContentFromMonitorProcessing", L"CanIncludeInClipboardHistory", L"CanUploadToCloudClipboard"};
    static wchar_t wide[65536];
    const DWORD no = 0;
    int units = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, text, (int)length, wide, ARRAYSIZE(wide) - 1);
    if (units == 0) return last_error();
    wide[units] = 0;
    if (!open_clipboard()) return last_error();
    // The dictation before this one may still be there, waiting for what it replaced.
    if (!before.pending || GetClipboardSequenceNumber() != before.written) remember();
    bool ok = EmptyClipboard();
    for (size_t i = 0; ok && i < ARRAYSIZE(MARKS); i++) ok = put(RegisterClipboardFormatW(MARKS[i]), &no, sizeof no);
    ok = ok && put(CF_UNICODETEXT, wide, ((size_t)units + 1) * sizeof(wchar_t));
    int32_t result = ok ? S_OK : last_error();
    if (!ok) put_back();
    CloseClipboard();
    // Closing raises the number once more.
    before.written = GetClipboardSequenceNumber();
    before.pending = ok;
    return result;
}

// Copies UTF-8 `text`, then presses Ctrl+V if `window` is still in front. Text that was not pasted stays on
// the clipboard for good.
int32_t thalvi_window_paste(uint64_t window, const char *text, size_t length) {
    int32_t copied = copy(text, length);
    if (FAILED(copied)) return copied;
    if (window == 0 || thalvi_window_front() != window) {
        forget();
        return COPIED;
    }
    INPUT keys[4] = {
        {.type = INPUT_KEYBOARD, .ki = {.wVk = VK_CONTROL}},
        {.type = INPUT_KEYBOARD, .ki = {.wVk = 'V'}},
        {.type = INPUT_KEYBOARD, .ki = {.wVk = 'V', .dwFlags = KEYEVENTF_KEYUP}},
        {.type = INPUT_KEYBOARD, .ki = {.wVk = VK_CONTROL, .dwFlags = KEYEVENTF_KEYUP}},
    };
    UINT sent = SendInput(ARRAYSIZE(keys), keys, sizeof keys[0]);
    if (sent == ARRAYSIZE(keys)) return PASTED;
    // A partly sent chord must not leave Ctrl down.
    if (sent > 0) SendInput(1, &keys[3], sizeof keys[0]);
    forget();
    return COPIED;
}
