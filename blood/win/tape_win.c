// Records what the computer plays and the microphone at once, as 16 kHz mono, through WASAPI, and follows the default devices.
// Each packet keeps the moment it was heard, so that both sides stay together. Also what a recording needs besides sound: an
// orderly end when it is told to stop, notifications, and the state of a Thalvi that runs meanwhile.
#include <windows.h>
#include <audioclient.h>
#include <mmdeviceapi.h>
#include <mmreg.h>
#include <objbase.h>
#include <sddl.h>
#include <shellapi.h>
#include <shlobj.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

// The SDK declares these for C but no import library defines all of them.
static const GUID ID_DEVICE_ENUMERATOR = {0xBCDE0395, 0xE52F, 0x467C, {0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E}};
static const GUID ID_IDEVICE_ENUMERATOR = {0xA95664D2, 0x9614, 0x4F35, {0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6}};
static const GUID ID_IAUDIO_CLIENT = {0x1CB9AD4C, 0xDBFA, 0x4C32, {0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2}};
static const GUID ID_IAUDIO_CAPTURE = {0xC8ADBD64, 0xE71E, 0x48A0, {0xA4, 0xDE, 0x18, 0x5C, 0x39, 0x5C, 0xD3, 0x17}};
static const GUID ID_DOCUMENTS = {0xFDD39AD0, 0x238F, 0x46AF, {0xAD, 0xB4, 0x6C, 0x85, 0x48, 0x03, 0x69, 0xC7}};

enum { SIDES = 2, RATE = 16000 };
// What waits while the disk is slow: 30 seconds for each side. Beyond that audio is lost, and the track is silent there.
enum { ROOM = 30 * RATE, MARKS = 4096 };
enum { TURN_MS = 10, DEVICES_MS = 1000, ASK_MS = 400 };
// Gaps that are filled here, in samples: more than 20 ms, at most a second. The track fills only longer ones than 0.2 s, and
// between two sounds of a program Windows leaves many shorter ones. The echo is found by how both tracks lie to each other.
enum { GAP = RATE / 50, LONGEST_GAP = RATE };
// A second of audio waits in Windows, in 100 ns units.
#define BUFFER_TIME 10000000

// Audio that was heard `at` microseconds after the start.
typedef struct {
    uint64_t at;
    uint32_t count;
} mark_t;

typedef struct {
    // Only the recording thread uses these.
    IAudioClient *client;
    IAudioCaptureClient *capture;
    wchar_t *device;
    // Whether the recording thread is to open it again.
    atomic_bool again;
    // The samples kept, and the silence between them, since the start.
    uint64_t next;
    // The lock is for the rest.
    SRWLOCK lock;
    bool runs;
    // Why there is no stream; it stays until there is one.
    char reason[256];
    size_t at, count, mark, marks;
    int16_t samples[ROOM];
    mark_t heard[MARKS];
} side_t;

static side_t *sides;
static HANDLE thread, over;
// Of the performance counter, in microseconds.
static uint64_t start;

static uint64_t counter(void) {
    LARGE_INTEGER now, second;
    QueryPerformanceCounter(&now);
    QueryPerformanceFrequency(&second);
    uint64_t ticks = (uint64_t)now.QuadPart, rate = (uint64_t)second.QuadPart;
    return ticks / rate * 1000000 + ticks % rate * 1000000 / rate;
}

// Microseconds since the recording started.
uint64_t thalvi_tape_now(void) { return counter() - start; }

static void tell(side_t *side, bool runs, const char *reason) {
    AcquireSRWLockExclusive(&side->lock);
    side->runs = runs;
    lstrcpynA(side->reason, reason, sizeof side->reason);
    ReleaseSRWLockExclusive(&side->lock);
}

static void let_go(side_t *side) {
    if (side->client) IAudioClient_Stop(side->client);
    if (side->capture) IAudioCaptureClient_Release(side->capture);
    if (side->client) IAudioClient_Release(side->client);
    CoTaskMemFree(side->device);
    side->client = nullptr;
    side->capture = nullptr;
    side->device = nullptr;
}

static void fail(side_t *side, HRESULT why) {
    char code[64];
    let_go(side);
    const char *reason = code;
    if (why == HRESULT_FROM_WIN32(ERROR_NOT_FOUND)) reason = side == &sides[0] ? "there is no output device" : "there is no microphone";
    else if (why == AUDCLNT_E_DEVICE_INVALIDATED) reason = "the device is gone";
    else if (why == AUDCLNT_E_DEVICE_IN_USE) reason = "another program has the device to itself";
    else if (why == E_ACCESSDENIED) reason = "Windows does not allow it; see Settings, Privacy & security, Microphone";
    else if (why == AUDCLNT_E_SERVICE_NOT_RUNNING) reason = "the Windows Audio service is not running";
    else wsprintfA(code, "Windows error %08x", (unsigned)why);
    tell(side, false, reason);
}

static void keep(side_t *side, uint64_t at, const int16_t *samples, size_t count) {
    AcquireSRWLockExclusive(&side->lock);
    if (side->count + count <= ROOM && side->marks < MARKS) {
        for (size_t i = 0; i < count; i++) side->samples[(side->at + side->count + i) % ROOM] = samples ? samples[i] : 0;
        side->heard[(side->mark + side->marks) % MARKS] = (mark_t){at, (uint32_t)count};
        side->count += count;
        side->marks++;
    }
    ReleaseSRWLockExclusive(&side->lock);
}

// Takes what Windows has for `side`. While nothing plays, the computer's side gets nothing at all, which the track fills with
// silence.
static HRESULT take(side_t *side) {
    BYTE *data;
    UINT32 frames;
    DWORD flags;
    UINT64 heard;
    HRESULT hr;
    while ((hr = IAudioCaptureClient_GetBuffer(side->capture, &data, &frames, &flags, nullptr, &heard)) == S_OK) {
        uint64_t now = counter();
        // When the first sample was heard, on the counter's clock, in 100 ns.
        uint64_t at = heard / 10;
        if (flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR || at > now) at = now - (uint64_t)frames * 1000000 / RATE;
        // What waited in the device from before the start is not part of the recording.
        if (at >= start) {
            uint64_t first = (at - start) * RATE / 1000000;
            uint64_t gap = first > side->next ? first - side->next : 0;
            if (gap > GAP && gap <= LONGEST_GAP) keep(side, side->next * 1000000 / RATE, nullptr, gap);
            if (gap > GAP) side->next = first;
            keep(side, at - start, flags & AUDCLNT_BUFFERFLAGS_SILENT ? nullptr : (const int16_t *)data, frames);
            side->next += frames;
        }
        hr = IAudioCaptureClient_ReleaseBuffer(side->capture, frames);
        if (FAILED(hr)) return hr;
    }
    return hr;
}

static HRESULT open_stream(side_t *side, IMMDevice *device) {
    WAVEFORMATEX mono = {.wFormatTag = WAVE_FORMAT_PCM, .nChannels = 1, .nSamplesPerSec = RATE, .nAvgBytesPerSec = RATE * sizeof(int16_t),
        .nBlockAlign = sizeof(int16_t), .wBitsPerSample = 16};
    DWORD flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    if (side == &sides[0]) flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
    HRESULT hr = IMMDevice_Activate(device, &ID_IAUDIO_CLIENT, CLSCTX_ALL, nullptr, (void **)&side->client);
    if (SUCCEEDED(hr)) hr = IAudioClient_Initialize(side->client, AUDCLNT_SHAREMODE_SHARED, flags, BUFFER_TIME, 0, &mono, nullptr);
    if (SUCCEEDED(hr)) hr = IAudioClient_GetService(side->client, &ID_IAUDIO_CAPTURE, (void **)&side->capture);
    if (SUCCEEDED(hr)) hr = IAudioClient_Start(side->client);
    return hr;
}

// Records `side` from the default device, unless it does already.
static void follow(side_t *side, IMMDeviceEnumerator *devices) {
    IMMDevice *device = nullptr;
    wchar_t *id = nullptr;
    HRESULT hr = IMMDeviceEnumerator_GetDefaultAudioEndpoint(devices, side == &sides[0] ? eRender : eCapture, eConsole, &device);
    if (SUCCEEDED(hr)) hr = IMMDevice_GetId(device, &id);
    if (SUCCEEDED(hr) && !(side->client && lstrcmpW(side->device, id) == 0)) {
        let_go(side);
        hr = open_stream(side, device);
        if (SUCCEEDED(hr)) {
            side->device = id;
            id = nullptr;
            tell(side, true, "");
        }
    }
    if (FAILED(hr)) fail(side, hr);
    CoTaskMemFree(id);
    if (device) IMMDevice_Release(device);
}

static DWORD WINAPI record(void *) {
    IMMDeviceEnumerator *devices = nullptr;
    HRESULT hr = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    bool com = SUCCEEDED(hr);
    if (com) hr = CoCreateInstance(&ID_DEVICE_ENUMERATOR, nullptr, CLSCTX_ALL, &ID_IDEVICE_ENUMERATOR, (void **)&devices);
    if (FAILED(hr)) {
        for (int i = 0; i < SIDES; i++) fail(&sides[i], hr);
    } else {
        ULONGLONG looked = 0;
        do {
            ULONGLONG now = GetTickCount64();
            for (int i = 0; i < SIDES; i++) {
                if (!atomic_exchange(&sides[i].again, false)) continue;
                let_go(&sides[i]);
                tell(&sides[i], false, "");
                looked = 0;
            }
            if (now - looked >= DEVICES_MS) {
                looked = now;
                for (int i = 0; i < SIDES; i++) follow(&sides[i], devices);
            }
            for (int i = 0; i < SIDES; i++) {
                if (!sides[i].capture) continue;
                hr = take(&sides[i]);
                if (FAILED(hr)) fail(&sides[i], hr);
            }
        } while (WaitForSingleObject(over, TURN_MS) == WAIT_TIMEOUT);
        for (int i = 0; i < SIDES; i++) let_go(&sides[i]);
        IMMDeviceEnumerator_Release(devices);
    }
    if (com) CoUninitialize();
    return 0;
}

// The recording thread looks after the devices itself.
void thalvi_tape_tend(void) {}

// For a side that is open but delivers nothing.
void thalvi_tape_reopen(uint32_t which) {
    if (thread) atomic_store(&sides[which % SIDES].again, true);
}

void thalvi_tape_stop(void) {
    if (!thread) return;
    SetEvent(over);
    WaitForSingleObject(thread, INFINITE);
    CloseHandle(thread);
    CloseHandle(over);
    thread = nullptr;
}

// Starts recording both sides; the moment of this call is 0. `thalvi_tape_state` tells how each side does.
int32_t thalvi_tape_start(void) {
    // Zeros are a free SRWLOCK.
    if (!sides) sides = calloc(SIDES, sizeof *sides);
    over = sides ? CreateEventW(nullptr, TRUE, FALSE, nullptr) : nullptr;
    if (!over) return 1;
    for (int i = 0; i < SIDES; i++) sides[i].next = 0;
    start = counter();
    thread = CreateThread(nullptr, 0, record, nullptr, 0, nullptr);
    if (!thread) CloseHandle(over);
    return thread ? 0 : 1;
}

// 1 when `which` is being recorded, 0 while it is being opened, and -1 when that failed; then `out` gets the reason.
int32_t thalvi_tape_state(uint32_t which, char *out, size_t room, uint64_t *length) {
    side_t *side = &sides[which % SIDES];
    AcquireSRWLockShared(&side->lock);
    size_t size = strlen(side->reason);
    *length = size < room ? size : room;
    memcpy(out, side->reason, *length);
    int32_t state = side->runs ? 1 : size > 0 ? -1 : 0;
    ReleaseSRWLockShared(&side->lock);
    return state;
}

// Copies the next packet of `which` and returns its length, 0 without one. `at` is when it was heard. One that does not fit is
// handed out in parts.
uint64_t thalvi_tape_read(uint32_t which, uint64_t *at, int16_t *out, size_t room) {
    side_t *side = &sides[which % SIDES];
    size_t count = 0;
    AcquireSRWLockExclusive(&side->lock);
    if (side->marks > 0) {
        mark_t *mark = &side->heard[side->mark];
        count = mark->count < room ? mark->count : room;
        *at = mark->at;
        for (size_t i = 0; i < count; i++) out[i] = side->samples[(side->at + i) % ROOM];
        side->at = (side->at + count) % ROOM;
        side->count -= count;
        mark->at += count * 1000000 / RATE;
        mark->count -= (uint32_t)count;
        if (mark->count == 0) {
            side->mark = (side->mark + 1) % MARKS;
            side->marks--;
        }
    }
    ReleaseSRWLockExclusive(&side->lock);
    return count;
}

static atomic_int ended;
static HANDLE told;
static char farewell[1024];
static atomic_size_t farewell_length;

static void end(int how) {
    size_t length = atomic_load(&farewell_length);
    if (length > 0) {
        DWORD written;
        WriteFile(GetStdHandle(STD_ERROR_HANDLE), farewell, (DWORD)length, &written, nullptr);
        ExitProcess(1);
    }
    atomic_store(&ended, how);
}

static BOOL WINAPI on_console(DWORD event) {
    bool asked = event == CTRL_C_EVENT || event == CTRL_BREAK_EVENT;
    end(asked ? 1 : 2);
    // The terminal goes away. Windows ends the program when this returns, or after five seconds; it ends by itself before.
    if (!asked) Sleep(INFINITE);
    return TRUE;
}

static void name_of(uint64_t process, wchar_t name[64]) { wsprintfW(name, L"Local\\thalvi-blood-call-%u", (unsigned)process); }

static DWORD WINAPI listen(void *) {
    while (WaitForSingleObject(told, INFINITE) == WAIT_OBJECT_0) end(1);
    return 0;
}

// From now on Ctrl+C and `thalvi_tape_tell` only make `thalvi_tape_ended` say so.
void thalvi_tape_attend(void) {
    if (told) return;
    wchar_t name[64];
    name_of(GetCurrentProcessId(), name);
    SetConsoleCtrlHandler(on_console, TRUE);
    told = CreateEventW(nullptr, FALSE, FALSE, name);
    HANDLE listener = told ? CreateThread(nullptr, 0, listen, nullptr, 0, nullptr) : nullptr;
    if (listener) CloseHandle(listener);
}

// Has the recording of `process` end, as Ctrl+C does. Nonzero when there is none.
int32_t thalvi_tape_tell(uint64_t process) {
    wchar_t name[64];
    name_of(process, name);
    HANDLE event = OpenEventW(EVENT_MODIFY_STATE, FALSE, name);
    bool set = event && SetEvent(event);
    if (event) CloseHandle(event);
    return set ? 0 : 1;
}

// 1 after Ctrl+C, 2 when the terminal is going away, 0 before. When Windows shuts down, the program just ends, and the sound
// is on the disk but for the last second.
int32_t thalvi_tape_ended(void) { return atomic_load(&ended); }

// From now on both end the program at once, with `text` as its last words. Everything it leaves behind is on disk.
void thalvi_tape_farewell(const char *text, size_t length) {
    if (length > sizeof farewell) length = sizeof farewell;
    memcpy(farewell, text, length);
    atomic_store(&farewell_length, length);
}

static void widen(const char *text, size_t length, wchar_t *out, int room) {
    int units = MultiByteToWideChar(CP_UTF8, 0, text, (int)length, out, room - 1);
    out[units] = 0;
}

// In `tray_win.c`.
HWND thalvi_tray_window(void);

static NOTIFYICONDATAW note = {.cbSize = sizeof note, .uID = 1};
static ULONGLONG noted;

static void take_note_away(void) {
    // Windows drops the notification with its icon, so the last one stays for a moment. A terminal says it anyway.
    ULONGLONG shown = GetTickCount64() - noted;
    DWORD mode;
    if (shown < 4000 && !GetConsoleMode(GetStdHandle(STD_OUTPUT_HANDLE), &mode)) Sleep((DWORD)(4000 - shown));
    Shell_NotifyIconW(NIM_DELETE, &note);
}

// Shows a notification, for a recording that a key started or stopped.
void thalvi_tape_notify(const char *title, size_t title_length, const char *text, size_t length) {
    // The recorder's own icon says it. Only what goes wrong before there is one needs another.
    if (!note.hWnd && (note.hWnd = thalvi_tray_window())) atexit(take_note_away);
    if (!note.hWnd) {
        note.hWnd = CreateWindowExW(WS_EX_TOOLWINDOW, L"STATIC", L"Thalvi", WS_POPUP, 0, 0, 0, 0, nullptr, nullptr, nullptr, nullptr);
        if (!note.hWnd) return;
        wchar_t own[1024];
        GetModuleFileNameW(nullptr, own, ARRAYSIZE(own));
        ExtractIconExW(own, 0, nullptr, &note.hIcon, 1);
        if (!note.hIcon) note.hIcon = LoadIconW(nullptr, (LPCWSTR)IDI_INFORMATION);
        lstrcpynW(note.szTip, L"Thalvi in Blood records a call", ARRAYSIZE(note.szTip));
        note.uFlags = NIF_ICON | NIF_TIP;
        Shell_NotifyIconW(NIM_ADD, &note);
        atexit(take_note_away);
    }
    widen(title, title_length, note.szInfoTitle, ARRAYSIZE(note.szInfoTitle));
    widen(text, length, note.szInfo, ARRAYSIZE(note.szInfo));
    // No sound: it would be part of the recording.
    note.dwInfoFlags = NIIF_USER | NIIF_NOSOUND;
    note.uFlags = NIF_INFO;
    Shell_NotifyIconW(NIM_MODIFY, &note);
    noted = GetTickCount64();
}

// The pipe of the released Thalvi, one for each account.
static bool pipe_name(wchar_t *name) {
    HANDLE token;
    union {
        TOKEN_USER user;
        BYTE room[sizeof(TOKEN_USER) + SECURITY_MAX_SID_SIZE];
    } me;
    DWORD size;
    LPWSTR sid = nullptr;
    if (!OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token)) return false;
    if (GetTokenInformation(token, TokenUser, &me, sizeof me, &size) && ConvertSidToStringSidW(me.user.User.Sid, &sid)) {
        wsprintfW(name, L"\\\\.\\pipe\\thalvi-%s", sid);
        LocalFree(sid);
    }
    CloseHandle(token);
    return sid;
}

// Waits for a transfer until `deadline` and returns its length, 0 when it failed or took longer.
static DWORD transferred(HANDLE pipe, OVERLAPPED *work, BOOL begun, ULONGLONG deadline) {
    DWORD size = 0;
    ULONGLONG now = GetTickCount64();
    if (!begun && GetLastError() != ERROR_IO_PENDING) return 0;
    if (WaitForSingleObject(work->hEvent, now < deadline ? (DWORD)(deadline - now) : 0) != WAIT_OBJECT_0) CancelIoEx(pipe, work);
    return GetOverlappedResult(pipe, work, &size, TRUE) ? size : 0;
}

// Asks the released Thalvi, which runs beside or instead of this one, for its state. Returns the answer's length, -1 when it
// does not run, and -2 when it does not say.
int64_t thalvi_tape_ask(char *out, size_t room) {
    static const char request[] = "{\"command\":\"state\"}\n";
    static wchar_t name[256];
    if (!name[0] && !pipe_name(name)) return -2;
    HANDLE pipe = CreateFileW(name, GENERIC_READ | GENERIC_WRITE, 0, nullptr, OPEN_EXISTING,
        FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION, nullptr);
    // One that is busy is asked again in a moment anyway.
    if (pipe == INVALID_HANDLE_VALUE) return GetLastError() == ERROR_FILE_NOT_FOUND ? -1 : -2;
    int64_t result = -2;
    ULONGLONG deadline = GetTickCount64() + ASK_MS;
    OVERLAPPED work = {.hEvent = CreateEventW(nullptr, TRUE, FALSE, nullptr)};
    if (work.hEvent) {
        BOOL begun = WriteFile(pipe, request, sizeof request - 1, nullptr, &work);
        if (transferred(pipe, &work, begun, deadline) == sizeof request - 1) {
            size_t length = 0;
            DWORD got = 1;
            const char *stop = nullptr;
            while (got > 0 && length < room && !stop) {
                begun = ReadFile(pipe, out + length, (DWORD)(room - length), nullptr, &work);
                got = transferred(pipe, &work, begun, deadline);
                length += got;
                stop = memchr(out, '\n', length);
            }
            if (stop) result = stop - out;
        }
        CloseHandle(work.hEvent);
    }
    CloseHandle(pipe);
    return result;
}

// Writes the path of the user's Documents folder, which may have been moved, and returns its length.
uint64_t thalvi_tape_documents(char *out, size_t room) {
    wchar_t *path = nullptr;
    int length = 0;
    if (SUCCEEDED(SHGetKnownFolderPath(&ID_DOCUMENTS, 0, nullptr, &path)))
        length = WideCharToMultiByte(CP_UTF8, 0, path, -1, out, (int)room, nullptr, nullptr);
    CoTaskMemFree(path);
    return length > 0 ? (uint64_t)length - 1 : 0;
}
