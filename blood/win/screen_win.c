// The screen lock, which Windows tells a hidden window of a thread of its own.
#include <windows.h>
#include <stdint.h>
#include <wtsapi32.h>

static volatile LONG changes;  // Odd while the screen is locked.

static LRESULT CALLBACK on_message(HWND window, UINT message, WPARAM what, LPARAM more) {
    if (message != WM_WTSSESSION_CHANGE) return DefWindowProcW(window, message, what, more);
    // Only this thread changes it.
    if (what == (changes % 2 ? WTS_SESSION_UNLOCK : WTS_SESSION_LOCK)) InterlockedIncrement(&changes);
    return 0;
}

static DWORD WINAPI follow(void *) {
    const WNDCLASSW class = {.lpfnWndProc = on_message, .hInstance = GetModuleHandleW(nullptr), .lpszClassName = L"ThalviBloodScreenLock"};
    MSG message;
    RegisterClassW(&class);
    HWND window = CreateWindowExW(0, class.lpszClassName, nullptr, WS_POPUP, 0, 0, 0, 0, nullptr, nullptr, class.hInstance, nullptr);
    if (!window || !WTSRegisterSessionNotification(window, NOTIFY_FOR_THIS_SESSION)) return 1;
    while (GetMessageW(&message, nullptr, 0, 0) > 0) DispatchMessageW(&message);
    return 0;
}

void thalvi_screen_watch(void) {
    HANDLE thread = CreateThread(nullptr, 0, follow, nullptr, 0, nullptr);
    if (thread) CloseHandle(thread);
}

uint32_t thalvi_screen_changes(void) {
    return (uint32_t)InterlockedCompareExchange(&changes, 0, 0);
}
