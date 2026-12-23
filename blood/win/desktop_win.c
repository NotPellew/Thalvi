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

// Puts `text` on the clipboard, kept out of the clipboard history and cloud sync.
static int32_t copy(const char *text, size_t length) {
    static const wchar_t *const MARKS[] = {
        L"ExcludeClipboardContentFromMonitorProcessing", L"CanIncludeInClipboardHistory", L"CanUploadToCloudClipboard"};
    static wchar_t wide[65536];
    const DWORD no = 0;
    int units = MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, text, (int)length, wide, ARRAYSIZE(wide) - 1);
    if (units == 0) return last_error();
    wide[units] = 0;
    // Another program can hold the clipboard for a moment.
    int tries = 0;
    while (!OpenClipboard(nullptr)) {
        if (++tries == 20) return last_error();
        Sleep(10);
    }
    bool ok = EmptyClipboard();
    for (size_t i = 0; ok && i < ARRAYSIZE(MARKS); i++) ok = put(RegisterClipboardFormatW(MARKS[i]), &no, sizeof no);
    ok = ok && put(CF_UNICODETEXT, wide, ((size_t)units + 1) * sizeof(wchar_t));
    int32_t result = ok ? S_OK : last_error();
    CloseClipboard();
    return result;
}

// Copies UTF-8 `text`, then presses Ctrl+V if `window` is still in front.
int32_t thalvi_window_paste(uint64_t window, const char *text, size_t length) {
    int32_t copied = copy(text, length);
    if (FAILED(copied)) return copied;
    if (window == 0 || thalvi_window_front() != window) return COPIED;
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
    return COPIED;
}
