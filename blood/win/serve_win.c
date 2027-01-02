// The Whisper helper, on a port that this program opens and keeps for as long as anything can be sent to it. So no other program gets
// the port, also not while the model loads or once the helper has ended. As in Thalvi's `host/windows/helper.rs`.
#include <winsock2.h>
#include <windows.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
    SOCKET port;
    HANDLE job, process, errors;
} Helper;

// Which of Vulkan's cards ggml sees, by their places in its list.
#define CARDS L"GGML_VK_VISIBLE_DEVICES"

// `text` in UTF-16, for the caller to free.
static wchar_t *wide(const char *text, size_t length) {
    int room = length && length < 32768 ? MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, text, (int)length, nullptr, 0) : 0;
    wchar_t *out = room ? calloc((size_t)room + 1, sizeof *out) : nullptr;
    if (out) MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, text, (int)length, out, room);
    return out;
}

// Adds `arg` to a command line so that the C runtime reads it as it is.
static wchar_t *quoted(wchar_t *at, const wchar_t *arg) {
    size_t slashes = 0;
    *at++ = L'"';
    for (; *arg; ++arg) {
        if (*arg == L'"') for (++slashes; slashes; --slashes) *at++ = L'\\';
        slashes = *arg == L'\\' ? slashes + 1 : 0;
        *at++ = *arg;
    }
    for (; slashes; --slashes) *at++ = L'\\';
    *at++ = L'"';
    return at;
}

// The command line for `program` and `args`, each of which ends with a zero.
static wchar_t *command_line(const wchar_t *program, const char *args, size_t length) {
    wchar_t *line = calloc(2 * (wcslen(program) + length) + 3 * (length + 1) + 1, sizeof *line);
    wchar_t *at = line ? quoted(line, program) : nullptr;
    for (size_t from = 0; at && from < length; from += strlen(args + from) + 1) {
        wchar_t *arg = wide(args + from, strlen(args + from));
        if (!arg) { free(line); return nullptr; }
        *at++ = L' ';
        // Some programs, such as `cmd`, know their switches only without quotation marks.
        if (!*arg || wcspbrk(arg, L" \t\"")) at = quoted(at, arg);
        else for (const wchar_t *c = arg; *c; ++c) *at++ = *c;
        free(arg);
    }
    return line;
}

static SOCKET hold(uint32_t *port) {
    WSADATA data;
    if (WSAStartup(MAKEWORD(2, 2), &data)) return INVALID_SOCKET;
    SOCKET held = WSASocketW(AF_INET, SOCK_STREAM, IPPROTO_TCP, nullptr, 0, WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT);
    struct sockaddr_in at = {.sin_family = AF_INET, .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    int size = sizeof at;
    BOOL alone = TRUE;
    if (held != INVALID_SOCKET && (setsockopt(held, SOL_SOCKET, SO_EXCLUSIVEADDRUSE, (const char *)&alone, sizeof alone) ||
                                   bind(held, (struct sockaddr *)&at, sizeof at) || listen(held, SOMAXCONN) || getsockname(held, (struct sockaddr *)&at, &size))) {
        closesocket(held);
        held = INVALID_SOCKET;
    }
    if (held == INVALID_SOCKET) WSACleanup();
    *port = ntohs(at.sin_port);
    return held;
}

void thalvi_serve_stop(uint64_t handle) {
    Helper *h = (Helper *)handle;
    if (h->process) {
        TerminateProcess(h->process, 1);
        WaitForSingleObject(h->process, INFINITE);
        CloseHandle(h->process);
    }
    if (h->job) CloseHandle(h->job);
    if (h->errors) CloseHandle(h->errors);
    // Last, so that the port stays taken until nobody serves on it.
    if (h->port != INVALID_SOCKET) { closesocket(h->port); WSACleanup(); }
    free(h);
}

// Starts `program` with `args`, and unless `card` is negative with only that one of Vulkan's cards to see. Returns 0, or the system's number for
// what went wrong.
int32_t thalvi_serve_start(const char *program, size_t program_length, const char *args, size_t length, int32_t card, uint64_t *handle, uint32_t *port) {
    Helper *h = calloc(1, sizeof *h);
    if (!h) return ERROR_OUTOFMEMORY;
    SECURITY_ATTRIBUTES inherited = {.nLength = sizeof inherited, .bInheritHandle = TRUE};
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION limits = {.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE};
    HANDLE given[3] = {0}, input = nullptr;
    SIZE_T room = 0;
    InitializeProcThreadAttributeList(nullptr, 1, 0, &room);
    STARTUPINFOEXW start = {.StartupInfo.cb = sizeof start, .StartupInfo.dwFlags = STARTF_USESTDHANDLES, .lpAttributeList = calloc(1, room)};
    PROCESS_INFORMATION made = {0};
    WSAPROTOCOL_INFOW copy;
    DWORD wrote = 0;
    wchar_t *path = wide(program, program_length), *line;
    // `cmd` would take a slash in its own path for a switch.
    for (wchar_t *c = path; c && *c; ++c) if (*c == L'/') *c = L'\\';
    line = path ? command_line(path, args, length) : nullptr;
    h->port = hold(port);
    bool listed = false;
    bool ok = h->port != INVALID_SOCKET && line && start.lpAttributeList && (h->job = CreateJobObjectW(nullptr, nullptr)) &&
              SetInformationJobObject(h->job, JobObjectExtendedLimitInformation, &limits, sizeof limits) && CreatePipe(&given[0], &input, nullptr, 4096) &&
              CreatePipe(&h->errors, &given[1], nullptr, 65536) &&
              // Only the helper's ends: no program gets this one's.
              SetHandleInformation(given[0], HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) && SetHandleInformation(given[1], HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) &&
              (given[2] = CreateFileW(L"NUL", GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, &inherited, OPEN_EXISTING, 0, nullptr)) != INVALID_HANDLE_VALUE &&
              (listed = InitializeProcThreadAttributeList(start.lpAttributeList, 1, 0, &room)) &&
              // Nothing else that happens to be inheritable goes to it.
              UpdateProcThreadAttribute(start.lpAttributeList, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, given, sizeof given, nullptr, nullptr);
    if (ok) {
        start.StartupInfo.hStdInput = given[0];
        start.StartupInfo.hStdError = given[1];
        start.StartupInfo.hStdOutput = given[2];
        // Who set this by hand has chosen.
        bool chooses = card >= 0 && !GetEnvironmentVariableW(CARDS, nullptr, 0) && GetLastError() == ERROR_ENVVAR_NOT_FOUND;
        wchar_t place[12];
        if (chooses) SetEnvironmentVariableW(CARDS, _itow(card, place, 10));
        ok = CreateProcessW(path, line, nullptr, nullptr, TRUE, CREATE_NO_WINDOW | CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT, nullptr, nullptr, &start.StartupInfo, &made);
        DWORD why = GetLastError();
        if (chooses) SetEnvironmentVariableW(CARDS, nullptr);
        SetLastError(why);
    }
    if (ok) {
        h->process = made.hProcess;
        // It opens its copy of the port with this, which no other process can.
        ok = AssignProcessToJobObject(h->job, h->process) && !WSADuplicateSocketW(h->port, made.dwProcessId, &copy) &&
             WriteFile(input, &copy, sizeof copy, &wrote, nullptr) && wrote == sizeof copy && ResumeThread(made.hThread) != (DWORD)-1;
    }
    DWORD failed = ok ? 0 : GetLastError();
    if (made.hThread) CloseHandle(made.hThread);
    if (listed) DeleteProcThreadAttributeList(start.lpAttributeList);
    free(start.lpAttributeList);
    for (int i = 0; i < 3; ++i) if (given[i] && given[i] != INVALID_HANDLE_VALUE) CloseHandle(given[i]);
    if (input) CloseHandle(input);
    free(path);
    free(line);
    if (ok) { *handle = (uint64_t)h; return 0; }
    thalvi_serve_stop((uint64_t)h);
    return failed ? (int32_t)failed : ERROR_GEN_FAILURE;
}

// What it has written and nobody has read yet; 0 when that is nothing.
uint64_t thalvi_serve_said(uint64_t handle, char *out, size_t room) {
    Helper *h = (Helper *)handle;
    DWORD ready = 0, got = 0;
    if (!PeekNamedPipe(h->errors, nullptr, 0, nullptr, &ready, nullptr) || !ready) return 0;
    return ReadFile(h->errors, out, (DWORD)(ready < room ? ready : room), &got, nullptr) ? got : 0;
}

// Whether it has ended, and its exit code.
int32_t thalvi_serve_ended(uint64_t handle, int64_t *code) {
    Helper *h = (Helper *)handle;
    DWORD with = 0;
    if (WaitForSingleObject(h->process, 0) != WAIT_OBJECT_0) return 0;
    *code = GetExitCodeProcess(h->process, &with) ? (int64_t)with : -1;
    return 1;
}
