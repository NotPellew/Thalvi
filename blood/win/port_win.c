// Requests from other programs come through a named pipe that only this account can open, never over the network. Its name
// is not Thalvi's, so that a command for one of the two never reaches the other.
#include "../port/port.h"
#include "account_win.h"
#include <stdlib.h>

enum { BUFFER = 64 * 1024, FIRST_PAUSE_MS = 10, LAST_PAUSE_MS = 1000, STOP_MS = 2000 };

typedef struct {
    HANDLE pipe;
    HANDLE event;
} pipe_t;

static SRWLOCK lock = SRWLOCK_INIT;
static CONDITION_VARIABLE woken = CONDITION_VARIABLE_INIT;

uint64_t port_now(void) { return GetTickCount64(); }
void port_lock(void) { AcquireSRWLockExclusive(&lock); }
void port_unlock(void) { ReleaseSRWLockExclusive(&lock); }
void port_wake(void) { WakeAllConditionVariable(&woken); }
void port_wait(int ms) { SleepConditionVariableSRW(&woken, &lock, ms < 0 ? INFINITE : (DWORD)ms, 0); }

typedef struct { void (*work)(void *); void *with; } start_t;

static DWORD WINAPI started(void *given) {
    start_t start = *(start_t *)given;
    HeapFree(GetProcessHeap(), 0, given);
    start.work(start.with);
    return 0;
}

bool port_start(void (*work)(void *), void *with) {
    start_t *start = HeapAlloc(GetProcessHeap(), 0, sizeof *start);
    if (!start) return false;
    *start = (start_t){work, with};
    HANDLE thread = CreateThread(nullptr, 0, started, start, 0, nullptr);
    if (!thread) { HeapFree(GetProcessHeap(), 0, start); return false; }
    CloseHandle(thread);
    return true;
}

int64_t port_file(const char *path, size_t length, uint64_t most, char **bytes) {
    BY_HANDLE_FILE_INFORMATION info;
    wchar_t *name = calloc(length + 1, sizeof *name);
    if (!name || MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, path, (int)length, name, (int)length) == 0) { free(name); return -2; }
    // The path may name a pipe, whose server may learn who asks but not act as them, or a folder, which opens only with a flag.
    HANDLE file = CreateFileW(name, GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, nullptr, OPEN_EXISTING, SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION | FILE_FLAG_BACKUP_SEMANTICS, nullptr);
    DWORD error = GetLastError();
    free(name);
    if (file == INVALID_HANDLE_VALUE) return error == ERROR_FILE_NOT_FOUND || error == ERROR_PATH_NOT_FOUND ? -1 : -2;
    int64_t size = GetFileType(file) != FILE_TYPE_DISK ? -3 : -2;
    if (size == -2 && GetFileInformationByHandle(file, &info)) {
        size = (int64_t)((uint64_t)info.nFileSizeHigh << 32 | info.nFileSizeLow);
        if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) size = -3;
        else if ((uint64_t)size > most) size = -5;
    }
    if (size >= 0 && !(*bytes = malloc((size_t)size + 1))) size = -2;
    int64_t got = 0;
    while (size > got) {
        DWORD more = 0;
        if (!ReadFile(file, *bytes + got, size - got < BUFFER ? (DWORD)(size - got) : BUFFER, &more, nullptr)) size = -2;
        if (more == 0) break;
        got += more;
    }
    CloseHandle(file);
    return size < 0 ? size : got;
}

static pipe_t *pipe_of(HANDLE handle) {
    if (handle == INVALID_HANDLE_VALUE) return nullptr;
    pipe_t *made = HeapAlloc(GetProcessHeap(), HEAP_ZERO_MEMORY, sizeof *made);
    if (made) *made = (pipe_t){.pipe = handle, .event = CreateEventW(nullptr, TRUE, FALSE, nullptr)};
    if (made && made->event) return made;
    if (made) HeapFree(GetProcessHeap(), 0, made);
    CloseHandle(handle);
    return nullptr;
}

// What the other end has not read yet stays there for it.
void port_hang_up(void *line) {
    pipe_t *pipe = line;
    CloseHandle(pipe->pipe);
    CloseHandle(pipe->event);
    HeapFree(GetProcessHeap(), 0, pipe);
}

// Waits for what began with `how`, at most `ms`. Returns its bytes, 0 when the other end is gone, or -1.
static int64_t ended(pipe_t *pipe, OVERLAPPED *how, BOOL done, int ms) {
    DWORD bytes = 0, error = done ? ERROR_SUCCESS : GetLastError();
    if (error == ERROR_IO_PENDING) {
        if (WaitForSingleObject(pipe->event, (DWORD)ms) != WAIT_OBJECT_0) CancelIoEx(pipe->pipe, how);
        error = ERROR_SUCCESS;
    }
    if (error == ERROR_SUCCESS && GetOverlappedResult(pipe->pipe, how, &bytes, TRUE)) return bytes;
    if (error == ERROR_SUCCESS) error = GetLastError();
    return error == ERROR_BROKEN_PIPE || error == ERROR_PIPE_NOT_CONNECTED ? 0 : -1;
}

int64_t port_read(void *line, char *out, size_t room, int ms) {
    pipe_t *pipe = line;
    OVERLAPPED how = {.hEvent = pipe->event};
    return ended(pipe, &how, ReadFile(pipe->pipe, out, room < BUFFER ? (DWORD)room : BUFFER, nullptr, &how), ms);
}

bool port_write(void *line, const char *text, size_t length, int ms) {
    pipe_t *pipe = line;
    uint64_t end = port_now() + (uint64_t)ms, now;
    while (length > 0) {
        if ((now = port_now()) >= end) return false;
        OVERLAPPED how = {.hEvent = pipe->event};
        int64_t wrote = ended(pipe, &how, WriteFile(pipe->pipe, text, length < BUFFER ? (DWORD)length : BUFFER, nullptr, &how), (int)(end - now));
        if (wrote <= 0) return false;
        text += wrote;
        length -= (size_t)wrote;
    }
    return true;
}

// --- The app's side.

static wchar_t own_name[320];
static HANDLE acceptor, stop;

static bool name_of(const char *folder, size_t length, wchar_t name[320]) {
    account_t me;
    LPWSTR sid;
    if (!account_of(GetCurrentProcess(), &me) || !ConvertSidToStringSidW(me.user.User.Sid, &sid)) return false;
    uint64_t number = folder_number(folder, length);
    wsprintfW(name, L"\\\\.\\pipe\\thalvi-blood-%s-%08x%08x", sid, (uint32_t)(number >> 32), (uint32_t)number);
    LocalFree(sid);
    return true;
}

// One instance of the pipe, for one client. The first must be the very first, or another program's pipe would be joined.
static pipe_t *instance(bool first) {
    SECURITY_ATTRIBUTES access = {.nLength = sizeof access, .lpSecurityDescriptor = only_me()};
    if (!access.lpSecurityDescriptor) return nullptr;
    HANDLE made = CreateNamedPipeW(own_name, PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | (first ? FILE_FLAG_FIRST_PIPE_INSTANCE : 0),
        PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, PIPE_UNLIMITED_INSTANCES, BUFFER, BUFFER, 0, &access);
    LocalFree(access.lpSecurityDescriptor);
    return pipe_of(made);
}

static DWORD WINAPI talk(void *line) {
    port_talk(line);
    return 0;
}

// Whether a client came; false when the app ends or this instance is of no more use.
static bool came(pipe_t *waiting) {
    OVERLAPPED how = {.hEvent = waiting->event};
    DWORD none;
    if (ConnectNamedPipe(waiting->pipe, &how)) return true;
    DWORD error = GetLastError();
    // One that is gone again counts too: its thread finds that out.
    if (error == ERROR_PIPE_CONNECTED || error == ERROR_NO_DATA) return true;
    if (error != ERROR_IO_PENDING) return false;
    bool stopped = WaitForMultipleObjects(2, (HANDLE[]){stop, waiting->event}, FALSE, INFINITE) == WAIT_OBJECT_0;
    if (stopped) CancelIoEx(waiting->pipe, &how);
    return GetOverlappedResult(waiting->pipe, &how, &none, TRUE) && !stopped;
}

static DWORD WINAPI take_all(void *first) {
    pipe_t *waiting = first;
    DWORD pause = FIRST_PAUSE_MS;
    while (true) {
        bool client = waiting && came(waiting);
        if (WaitForSingleObject(stop, 0) == WAIT_OBJECT_0) break;
        // The next one is there before this one is answered, so that the name never goes away.
        pipe_t *next = instance(false);
        HANDLE thread = nullptr;
        if (client && port_enter()) {
            thread = CreateThread(nullptr, 0, talk, waiting, 0, nullptr);
            if (!thread) port_leave();
        }
        if (thread) CloseHandle(thread);
        else if (waiting) port_hang_up(waiting);
        waiting = next;
        if (client && next) { pause = FIRST_PAUSE_MS; continue; }
        if (WaitForSingleObject(stop, pause) == WAIT_OBJECT_0) break;
        pause = pause * 2 < LAST_PAUSE_MS ? pause * 2 : LAST_PAUSE_MS;
    }
    if (waiting) port_hang_up(waiting);
    return 0;
}

// Takes requests for the app that runs with the data folder `folder`. Nonzero when that is not possible.
int32_t thalvi_port_open(const char *folder, size_t length) {
    if (!name_of(folder, length, own_name)) return 1;
    pipe_t *first = instance(true);
    stop = first ? CreateEventW(nullptr, TRUE, FALSE, nullptr) : nullptr;
    if (stop) {
        port_began();
        acceptor = CreateThread(nullptr, 0, take_all, first, 0, nullptr);
    }
    if (acceptor) return 0;
    if (first) port_hang_up(first);
    return 1;
}

void thalvi_port_close(void) {
    if (!acceptor) return;
    SetEvent(stop);
    WaitForSingleObject(acceptor, STOP_MS);
    CloseHandle(acceptor);
    acceptor = nullptr;
    port_finish();
}

// --- The other side.

// Whether the pipe is served by this account: another one may have made it first.
static bool is_mine(HANDLE pipe) {
    ULONG id;
    account_t me, other;
    HANDLE process = GetNamedPipeServerProcessId(pipe, &id) ? OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, id) : nullptr;
    if (!process) return false;
    bool mine = account_of(process, &other) && account_of(GetCurrentProcess(), &me) && EqualSid(me.user.User.Sid, other.user.User.Sid);
    CloseHandle(process);
    return mine;
}

void *port_call(const char *folder, size_t length, int ms, int64_t *why) {
    wchar_t name[320];
    uint64_t end = port_now() + (uint64_t)ms, now;
    if (!name_of(folder, length, name)) return nullptr;
    while (true) {
        // The server may learn who asks, but not act as them.
        HANDLE pipe = CreateFileW(name, GENERIC_READ | GENERIC_WRITE, 0, nullptr, OPEN_EXISTING, FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION, nullptr);
        if (pipe != INVALID_HANDLE_VALUE) {
            if (is_mine(pipe)) return pipe_of(pipe);
            CloseHandle(pipe);
            *why = -3;
            return nullptr;
        }
        DWORD error = GetLastError();
        if (error == ERROR_FILE_NOT_FOUND) *why = -1;
        if (error != ERROR_PIPE_BUSY) return nullptr;
        *why = -4;
        if ((now = port_now()) >= end) return nullptr;
        WaitNamedPipeW(name, (DWORD)(end - now));
    }
}
