// Starting without a terminal, and quitting from another process.
#define _CRT_SECURE_NO_WARNINGS  // _open is fine for NUL.
#include <windows.h>
#include <fcntl.h>
#include <io.h>
#include <stdint.h>
#include <string.h>
#include <tlhelp32.h>

enum { OTHERS = 32, QUIT_MS = 10000, ASK_MS = 250 };
// The tray menu's item, as in `tray_win.c`.
enum { QUIT = 5 };

static bool heard = true;

static bool usable(DWORD which) {
    HANDLE handle = GetStdHandle(which);
    return handle && handle != INVALID_HANDLE_VALUE && GetFileType(handle) != FILE_TYPE_UNKNOWN;
}

// Whether a terminal or another program gets what this one prints. Without one, printing would fail, so it goes nowhere.
int32_t thalvi_start_output(void) {
    heard = usable(STD_ERROR_HANDLE);
    bool out = usable(STD_OUTPUT_HANDLE);
    if (heard && out) return 1;
    int nowhere = _open("NUL", _O_WRONLY | _O_BINARY);
    if (nowhere < 0) return heard;
    if (!out) _dup2(nowhere, 1);
    if (!heard) _dup2(nowhere, 2);
    if (nowhere > 2) _close(nowhere);
    return heard;
}

// Says why the app ends when nobody can read it in a terminal.
void thalvi_start_alert(const char *text, size_t length) {
    wchar_t wide[1024];
    if (heard) return;
    int units = MultiByteToWideChar(CP_UTF8, 0, text, (int)length, wide, ARRAYSIZE(wide) - 1);
    wide[units] = 0;
    MessageBoxW(nullptr, wide, L"Thalvi in Blood", MB_OK | MB_ICONWARNING | MB_SETFOREGROUND);
}

typedef struct {
    wchar_t title[128], text[4096];
} notice_t;

static DWORD WINAPI show_notice(void *at) {
    notice_t *notice = at;
    MessageBoxW(nullptr, notice->text, notice->title, MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND);
    HeapFree(GetProcessHeap(), 0, notice);
    return 0;
}

// Tells news while the app goes on. The box does not outlive the app.
void thalvi_start_notice(const char *title, size_t title_length, const char *text, size_t length) {
    if (heard) return;
    notice_t *notice = HeapAlloc(GetProcessHeap(), HEAP_ZERO_MEMORY, sizeof *notice);
    if (!notice) return;
    MultiByteToWideChar(CP_UTF8, 0, title, (int)title_length, notice->title, ARRAYSIZE(notice->title) - 1);
    if (MultiByteToWideChar(CP_UTF8, 0, text, (int)length, notice->text, ARRAYSIZE(notice->text) - 1) == 0) {
        lstrcpyW(notice->text, L"Some settings in desktop.json could not be read. The settings window names them.");
    }
    HANDLE thread = CreateThread(nullptr, 0, show_notice, notice, 0, nullptr);
    if (thread) CloseHandle(thread); else HeapFree(GetProcessHeap(), 0, notice);
}

typedef struct {
    DWORD ids[OTHERS];
    HANDLE handles[OTHERS];
    DWORD count;
} others_t;

static BOOL CALLBACK ask(HWND window, LPARAM at) {
    const others_t *others = (const others_t *)at;
    wchar_t class[64];
    DWORD owner = 0;
    GetWindowThreadProcessId(window, &owner);
    for (DWORD i = 0; i < others->count; i++) {
        if (others->ids[i] != owner) continue;
        // The dictating program quits from its tray icon, and the settings window saves as it closes.
        if (GetClassNameW(window, class, ARRAYSIZE(class)) && lstrcmpW(class, L"ThalviBloodTray") == 0) PostMessageW(window, WM_COMMAND, QUIT, 0);
        else if (IsWindowVisible(window) && !(GetWindowLongW(window, GWL_EXSTYLE) & WS_EX_TOOLWINDOW)) PostMessageW(window, WM_CLOSE, 0, 0);
    }
    return TRUE;
}

// The other processes of the programs in this one's folder. A Blood installed or built elsewhere is not among them.
static void find_others(others_t *others) {
    wchar_t own[1024], path[1024];
    DWORD length = GetModuleFileNameW(nullptr, own, ARRAYSIZE(own));
    const wchar_t *name = length > 0 && length < ARRAYSIZE(own) ? wcsrchr(own, L'\\') : nullptr;
    HANDLE all = name ? CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) : INVALID_HANDLE_VALUE;
    if (all == INVALID_HANDLE_VALUE) return;
    PROCESSENTRY32W entry = {.dwSize = sizeof entry};
    for (BOOL more = Process32FirstW(all, &entry); more && others->count < OTHERS; more = Process32NextW(all, &entry)) {
        if (entry.th32ProcessID == GetCurrentProcessId()) continue;
        if (lstrcmpiW(entry.szExeFile, L"thalvi.exe") != 0 && lstrcmpiW(entry.szExeFile, L"thalvi-settings.exe") != 0) continue;
        HANDLE process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, entry.th32ProcessID);
        if (!process) continue;
        DWORD size = ARRAYSIZE(path);
        const wchar_t *file = QueryFullProcessImageNameW(process, 0, path, &size) ? wcsrchr(path, L'\\') : nullptr;
        if (file && CompareStringOrdinal(own, (int)(name - own), path, (int)(file - path), TRUE) == CSTR_EQUAL) {
            others->ids[others->count] = entry.th32ProcessID;
            others->handles[others->count++] = process;
        } else {
            CloseHandle(process);
        }
    }
    CloseHandle(all);
}

// Has the other processes of this installation quit, and waits for them. Nonzero when one is still there after ten seconds.
int32_t thalvi_start_quit(void) {
    others_t others = {};
    find_others(&others);
    ULONGLONG begun = GetTickCount64();
    bool gone = others.count == 0;
    // Asked again and again: one that is just starting has no window yet.
    while (!gone && GetTickCount64() - begun < QUIT_MS) {
        EnumWindows(ask, (LPARAM)&others);
        gone = WaitForMultipleObjects(others.count, others.handles, TRUE, ASK_MS) < WAIT_OBJECT_0 + others.count;
    }
    for (DWORD i = 0; i < others.count; i++) CloseHandle(others.handles[i]);
    return gone ? 0 : 1;
}

// Writes the languages that Windows shows its menus in, the user's first choice first, one to a line, and returns their length.
uint64_t thalvi_start_languages(char *out, size_t room) {
    wchar_t names[1024];
    ULONG count = 0, units = ARRAYSIZE(names);
    size_t length = 0;
    if (!GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &count, names, &units)) return 0;
    // Tags are plain ASCII.
    for (ULONG i = 0; i + 1 < units && length < room; ++i) out[length++] = names[i] ? (char)names[i] : '\n';
    return length;
}
