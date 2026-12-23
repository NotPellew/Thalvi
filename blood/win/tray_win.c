// The tray icon and its menu, on a thread of their own because a menu blocks while it is open.
#include <windows.h>
#include <shellapi.h>
#include <stdint.h>
#include <string.h>

enum { SIDE = 32, CHANGED = WM_APP, CLICKED = WM_APP + 1 };
enum { PAUSED = 1, CAN_CANCEL = 2, CAN_COPY = 4 };
// The same numbers as in `tray.blood`.
enum { PAUSE = 1, CANCEL, COPY, SETTINGS, QUIT };

static struct {
    uint8_t pixels[SIDE * SIDE * 4];
    wchar_t title[128];
    uint32_t flags;
    uint32_t clicked;  // One bit for each item chosen and not asked for yet.
} state;
static SRWLOCK lock = SRWLOCK_INIT;
static HWND window;
static HANDLE thread, ready;
static UINT taskbar_created;
static HICON icon;

static HICON make_icon(const uint8_t *rgba) {
    BITMAPV5HEADER header = {.bV5Size = sizeof header, .bV5Width = SIDE, .bV5Height = -SIDE, .bV5Planes = 1, .bV5BitCount = 32,
        .bV5Compression = BI_BITFIELDS, .bV5RedMask = 0xFF0000, .bV5GreenMask = 0xFF00, .bV5BlueMask = 0xFF, .bV5AlphaMask = 0xFF000000};
    void *bits = nullptr;
    HBITMAP color = CreateDIBSection(nullptr, (BITMAPINFO *)&header, DIB_RGB_COLORS, &bits, nullptr, 0);
    HBITMAP mask = CreateBitmap(SIDE, SIDE, 1, 1, nullptr);
    HICON made = nullptr;
    if (color && mask) {
        uint8_t *bgra = bits;
        for (size_t i = 0; i < SIDE * SIDE * 4; i += 4) {
            bgra[i] = rgba[i + 2];
            bgra[i + 1] = rgba[i + 1];
            bgra[i + 2] = rgba[i];
            bgra[i + 3] = rgba[i + 3];
        }
        made = CreateIconIndirect(&(ICONINFO){.fIcon = TRUE, .hbmMask = mask, .hbmColor = color});
    }
    if (color) DeleteObject(color);
    if (mask) DeleteObject(mask);
    return made;
}

static void refresh(DWORD message) {
    NOTIFYICONDATAW data = {.cbSize = sizeof data, .hWnd = window, .uID = 1, .uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE | NIF_SHOWTIP,
        .uCallbackMessage = CLICKED};
    AcquireSRWLockShared(&lock);
    HICON next = make_icon(state.pixels);
    lstrcpynW(data.szTip, state.title, ARRAYSIZE(data.szTip));
    ReleaseSRWLockShared(&lock);
    data.hIcon = next;
    Shell_NotifyIconW(message, &data);
    if (icon) DestroyIcon(icon);
    icon = next;
}

static void choose(int item) {
    AcquireSRWLockExclusive(&lock);
    state.clicked |= 1u << item;
    // Whoever pauses or quits does not want the dictation that goes on either.
    if ((item == PAUSE || item == QUIT) && state.flags & CAN_CANCEL) state.clicked |= 1u << CANCEL;
    ReleaseSRWLockExclusive(&lock);
}

static void show_menu(void) {
    wchar_t title[ARRAYSIZE(state.title)];
    HMENU menu = CreatePopupMenu();
    POINT at;
    if (!menu) return;
    AcquireSRWLockShared(&lock);
    lstrcpynW(title, state.title, ARRAYSIZE(title));
    uint32_t flags = state.flags;
    ReleaseSRWLockShared(&lock);
    AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, title);
    AppendMenuW(menu, MF_STRING, PAUSE, flags & PAUSED ? L"Resume listening" : L"Pause listening");
    AppendMenuW(menu, MF_STRING | (flags & CAN_CANCEL ? 0 : MF_GRAYED), CANCEL, L"Cancel capture");
    AppendMenuW(menu, MF_STRING | (flags & CAN_COPY ? 0 : MF_GRAYED), COPY, L"Copy last dictation");
    AppendMenuW(menu, MF_STRING, SETTINGS, L"Settings\u2026");
    AppendMenuW(menu, MF_STRING, QUIT, L"Quit");
    GetCursorPos(&at);
    // Without this the menu stays open when the user clicks elsewhere.
    SetForegroundWindow(window);
    int item = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, at.x, at.y, 0, window, nullptr);
    PostMessageW(window, WM_NULL, 0, 0);
    DestroyMenu(menu);
    if (item > 0) choose(item);
}

static LRESULT CALLBACK handle(HWND at, UINT message, WPARAM wide, LPARAM low) {
    if (message == CHANGED) {
        refresh(NIM_MODIFY);
    } else if (message == CLICKED) {
        if (LOWORD(low) == WM_RBUTTONUP || LOWORD(low) == WM_LBUTTONUP) show_menu();
    } else if (message == WM_COMMAND && LOWORD(wide) == QUIT) {
        // From `thalvi quit`.
        choose(QUIT);
    } else if (message == taskbar_created) {
        // Explorer started anew and forgot every icon.
        refresh(NIM_ADD);
    } else if (message == WM_CLOSE) {
        Shell_NotifyIconW(NIM_DELETE, &(NOTIFYICONDATAW){.cbSize = sizeof(NOTIFYICONDATAW), .hWnd = at, .uID = 1});
        DestroyWindow(at);
    } else if (message == WM_DESTROY) {
        PostQuitMessage(0);
    } else {
        return DefWindowProcW(at, message, wide, low);
    }
    return 0;
}

static DWORD WINAPI run(void *) {
    // Not const: Windows writes to it.
    WNDCLASSEXW class = {.cbSize = sizeof class, .lpfnWndProc = handle, .lpszClassName = L"ThalviBloodTray"};
    MSG message;
    taskbar_created = RegisterWindowMessageW(L"TaskbarCreated");
    RegisterClassExW(&class);
    // Not a message-only window: those are not told about a new taskbar.
    window = CreateWindowExW(WS_EX_TOOLWINDOW, class.lpszClassName, L"Thalvi", WS_POPUP, 0, 0, 0, 0, nullptr, nullptr, nullptr, nullptr);
    if (window) refresh(NIM_ADD);
    SetEvent(ready);
    if (!window) return 0;
    while (GetMessageW(&message, nullptr, 0, 0) > 0) DispatchMessageW(&message);
    return 0;
}

// Shows 32 x 32 RGBA `pixels` with `title`; the first call adds the icon. Nonzero when there is no tray.
int32_t thalvi_tray_show(const uint8_t *pixels, size_t size, const char *title, size_t length, uint32_t flags) {
    if (size != sizeof state.pixels) return 1;
    AcquireSRWLockExclusive(&lock);
    memcpy(state.pixels, pixels, size);
    int units = MultiByteToWideChar(CP_UTF8, 0, title, (int)length, state.title, ARRAYSIZE(state.title) - 1);
    state.title[units] = 0;
    state.flags = flags;
    ReleaseSRWLockExclusive(&lock);
    if (!thread) {
        ready = CreateEventW(nullptr, TRUE, FALSE, nullptr);
        thread = ready ? CreateThread(nullptr, 0, run, nullptr, 0, nullptr) : nullptr;
        if (thread) WaitForSingleObject(ready, INFINITE);
        if (ready) CloseHandle(ready);
    } else if (window) {
        PostMessageW(window, CHANGED, 0, 0);
    }
    return window ? 0 : 1;
}

// Whether `item` was chosen since the last call.
uint32_t thalvi_tray_clicked(uint32_t item) {
    AcquireSRWLockExclusive(&lock);
    uint32_t bit = 1u << item, clicked = (state.clicked & bit) != 0;
    state.clicked &= ~bit;
    ReleaseSRWLockExclusive(&lock);
    return clicked;
}

void thalvi_tray_close(void) {
    if (!thread) return;
    if (window) PostMessageW(window, WM_CLOSE, 0, 0);
    WaitForSingleObject(thread, 2000);
    CloseHandle(thread);
    thread = nullptr;
    window = nullptr;
}
