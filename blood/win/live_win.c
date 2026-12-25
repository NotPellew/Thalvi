// A piece of memory in which the running program shows the settings window's helper what goes on. Writing to it
// never waits for the reader. It is never on disk, and only this account can open it.
#include <windows.h>
#include <sddl.h>
#include <stdatomic.h>
#include <stdint.h>
#include <string.h>

enum { SLOTS = 3, ROOM = 1 << 18 };

typedef struct {
    // Odd while the text is being written.
    _Atomic uint32_t turn;
    uint32_t length;
    char text[ROOM];
} slot_t;

typedef struct {
    // The bits of a float.
    _Atomic uint32_t level;
    _Atomic uint32_t wishes;
    slot_t slots[SLOTS];
} live_t;

static HANDLE memory;
static live_t *live;

// One name for each data folder, so that a second program with its own folder has its own memory.
static void name_of(const char *folder, size_t length, wchar_t name[64]) {
    uint64_t hash = 0xcbf29ce484222325;
    for (size_t i = 0; i < length; i++) hash = (hash ^ (uint8_t)folder[i]) * 0x100000001b3;
    wsprintfW(name, L"Local\\thalvi-blood-%08x%08x", (uint32_t)(hash >> 32), (uint32_t)hash);
}

// Access for this account and nobody else; the caller frees it.
static PSECURITY_DESCRIPTOR only_me(void) {
    HANDLE token;
    union {
        TOKEN_USER user;
        BYTE room[sizeof(TOKEN_USER) + SECURITY_MAX_SID_SIZE];
    } me;
    DWORD size;
    LPWSTR sid = nullptr;
    PSECURITY_DESCRIPTOR access = nullptr;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token)) return nullptr;
    if (GetTokenInformation(token, TokenUser, &me, sizeof me, &size) && ConvertSidToStringSidW(me.user.User.Sid, &sid)) {
        wchar_t rule[256];
        wsprintfW(rule, L"D:P(A;;GA;;;%s)", sid);
        ConvertStringSecurityDescriptorToSecurityDescriptorW(rule, SDDL_REVISION_1, &access, nullptr);
        LocalFree(sid);
    }
    CloseHandle(token);
    return access;
}

// Makes the memory that belongs to `folder`. Nonzero when that failed; then nothing is shown.
int32_t thalvi_live_open(const char *folder, size_t length) {
    wchar_t name[64];
    name_of(folder, length, name);
    SECURITY_ATTRIBUTES access = {.nLength = sizeof access, .lpSecurityDescriptor = only_me()};
    if (!access.lpSecurityDescriptor) return 1;
    // A reader holds the memory of a program that has ended for a moment only. What stays longer is somebody else's.
    for (int i = 0; i < 20 && !memory; i++) {
        memory = CreateFileMappingW(INVALID_HANDLE_VALUE, &access, PAGE_READWRITE, 0, sizeof(live_t), name);
        if (!memory || GetLastError() != ERROR_ALREADY_EXISTS) break;
        CloseHandle(memory);
        memory = nullptr;
        Sleep(5);
    }
    LocalFree(access.lpSecurityDescriptor);
    if (memory) live = MapViewOfFile(memory, FILE_MAP_ALL_ACCESS, 0, 0, sizeof(live_t));
    return live ? 0 : 1;
}

void thalvi_live_close(void) {
    if (live) UnmapViewOfFile(live);
    if (memory) CloseHandle(memory);
    live = nullptr;
    memory = nullptr;
}

void thalvi_live_level(float level) {
    uint32_t bits;
    memcpy(&bits, &level, sizeof bits);
    if (live) atomic_store_explicit(&live->level, bits, memory_order_relaxed);
}

// Puts `text` into a slot. Nonzero when it does not fit; then the old one stays.
int32_t thalvi_live_tell(uint32_t slot, const char *text, size_t length) {
    if (!live || slot >= SLOTS || length > ROOM) return 1;
    slot_t *s = &live->slots[slot];
    atomic_fetch_add(&s->turn, 1);
    memcpy(s->text, text, length);
    s->length = (uint32_t)length;
    atomic_fetch_add(&s->turn, 1);
    return 0;
}

// What was wished for since the last call, a bit each.
uint32_t thalvi_live_wishes(void) {
    return live ? atomic_exchange(&live->wishes, 0) : 0;
}

static live_t *look(const char *folder, size_t length, HANDLE *held) {
    wchar_t name[64];
    name_of(folder, length, name);
    *held = OpenFileMappingW(FILE_MAP_ALL_ACCESS, FALSE, name);
    live_t *seen = *held ? MapViewOfFile(*held, FILE_MAP_ALL_ACCESS, 0, 0, sizeof(live_t)) : nullptr;
    if (*held && !seen) CloseHandle(*held);
    return seen;
}

static void look_away(live_t *seen, HANDLE held) {
    UnmapViewOfFile(seen);
    CloseHandle(held);
}

// Copies a slot of the program that runs with `folder` and returns the length, or -1 when none runs.
// -2 when the text changed all the time.
int64_t thalvi_live_look(const char *folder, size_t length, uint32_t slot, float *level, char *out, size_t room) {
    HANDLE held;
    live_t *seen = slot < SLOTS ? look(folder, length, &held) : nullptr;
    if (!seen) return -1;
    uint32_t bits = atomic_load(&seen->level);
    memcpy(level, &bits, sizeof bits);
    int64_t got = -2;
    slot_t *s = &seen->slots[slot];
    for (int i = 0; i < 100 && got < 0; i++) {
        uint32_t turn = atomic_load(&s->turn);
        uint32_t size = s->length;
        if (turn % 2 == 0 && size <= ROOM && size <= room) {
            memcpy(out, s->text, size);
            atomic_thread_fence(memory_order_seq_cst);
            if (atomic_load(&s->turn) == turn) got = size;
        }
        if (got < 0) SwitchToThread();
    }
    look_away(seen, held);
    return got;
}

// Wishes for `wish` from the program that runs with `folder`, and takes back `not`. Nonzero when none runs.
int32_t thalvi_live_wish(const char *folder, size_t length, uint32_t wish, uint32_t not) {
    HANDLE held;
    live_t *seen = look(folder, length, &held);
    if (!seen) return 1;
    atomic_fetch_and(&seen->wishes, ~not);
    atomic_fetch_or(&seen->wishes, wish);
    look_away(seen, held);
    return 0;
}

// Whether `window` is an app of the user's and not Thalvi's settings. The desktop and the taskbar are never the one in front.
int32_t thalvi_live_app(uint64_t window) {
    wchar_t path[1024];
    DWORD owner = 0, size = ARRAYSIZE(path);
    GetWindowThreadProcessId((HWND)(uintptr_t)window, &owner);
    HANDLE process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, owner);
    if (!process) return 1;
    bool known = QueryFullProcessImageNameW(process, 0, path, &size);
    CloseHandle(process);
    const wchar_t *name = known ? wcsrchr(path, L'\\') : nullptr;
    return !name || lstrcmpiW(name + 1, L"thalvi-settings.exe") != 0;
}
