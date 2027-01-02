// The user's keys, from a low-level keyboard hook on a thread of its own. The hook keeps a key it knows
// from the app in front, and passes every other one. It follows Thalvi's `HoldHook`.
#include <windows.h>
#include <stdint.h>

enum { ROWS = 32, EVENTS = 64, ENTERED = 16 };
enum { CTRL = 1, SHIFT = 2, ALT = 4, LOGO = 8 };
enum { ALT_RIGHT = 0x38 };
// What `thalvi_key_next` counts the keys of the open list from, above every row.
enum { LIST_KEYS = 100 };
static const DWORD LISTED[] = {VK_UP, VK_DOWN, VK_RETURN, VK_ESCAPE};
// How long AltGr must be down alone to count: it also types characters such as `@` together with another key.
enum { ALONE_MS = 200 };
// A key that no keyboard has. Tapped before the release of an Alt or Win key whose other key was kept
// from the app, or the app would take that release for a lone press, which opens its menu.
enum { MASK_KEY = 0xE8 };

typedef enum { PASS, SWALLOW, MASK } verdict_t;

typedef struct {
    uint32_t modifiers;
    DWORD scan;
    bool hold;  // Reported once more when the key and its modifiers are up again.
    enum { UP, PASSED, SWALLOWED } main;
    uint32_t masks;  // Alt and Win keys whose next release needs the mask.
    bool holding;
    // For AltGr alone:
    enum { GR_UP, GR_ALONE, GR_CHORDED, GR_CHORD } altgr;
    bool altgr_ctrl;  // The left Ctrl that is down is the one Windows adds to AltGr.
    ULONGLONG waits_from;  // Set while the press may still become a chord.
    KBDLLHOOKSTRUCT previous;
    bool previous_down;
} row_t;

static struct {
    row_t rows[ROWS];
    uint32_t count;
    bool has_altgr;
    // Whose the left Ctrl is, once AltGr has a row: the user's, just down, or the one Windows adds to AltGr. That one comes in
    // the same keystroke, also while the user holds the left Ctrl already.
    enum { USERS, FRESH, ADDED } left_ctrl;
    bool left_ctrl_was_down;
    KBDLLHOOKSTRUCT previous;
    bool previous_down;
    bool list_open;                // The keys of `LISTED` go to the list and not to the app.
    bool kept[ARRAYSIZE(LISTED)];  // Whose press the list got, so their release is not the app's either.
    int32_t events[EVENTS];  // A row's number from 1 on when it went down, and minus that when it came up.
    ULONGLONG times[EVENTS];
    uint32_t first, length;
    ULONGLONG last;  // When the event that `thalvi_key_next` gave last happened.
    HANDLE thread, ready;
    DWORD thread_id, error;
} keys;
// Where Enter was pressed lately, and when. It outlives a change of the keys.
static struct {
    HWND window;
    ULONGLONG time;
} entered[ENTERED];
static SRWLOCK lock = SRWLOCK_INIT;

static bool is_down(int vk) {
    return (GetAsyncKeyState(vk) & 0x8000) != 0;
}

static void report(uint32_t row, bool down) {
    // Nobody asked for a long time, so the oldest matters least.
    if (keys.length == EVENTS) {
        keys.first = (keys.first + 1) % EVENTS;
        keys.length--;
    }
    uint32_t at = (keys.first + keys.length++) % EVENTS;
    keys.events[at] = down ? (int32_t)row + 1 : -(int32_t)row - 1;
    keys.times[at] = GetTickCount64();
}

static uint32_t modifier_of(DWORD vk) {
    switch (vk) {
        case VK_CONTROL: case VK_LCONTROL: case VK_RCONTROL: return CTRL;
        case VK_SHIFT: case VK_LSHIFT: case VK_RSHIFT: return SHIFT;
        case VK_MENU: case VK_LMENU: case VK_RMENU: return ALT;
        case VK_LWIN: case VK_RWIN: return LOGO;
        default: return 0;
    }
}

// The modifiers that are down after `event`. Asked every time: releases on the lock screen reach no hook.
static uint32_t modifiers_after(const KBDLLHOOKSTRUCT *event, bool down) {
    static const DWORD SIDES[] = {VK_LCONTROL, VK_RCONTROL, VK_LSHIFT, VK_RSHIFT, VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN};
    uint32_t held = 0;
    for (size_t i = 0; i < ARRAYSIZE(SIDES); i++) {
        // AltGr belongs to its own row when there is one, and then never counts as Alt.
        if (keys.has_altgr && SIDES[i] == VK_RMENU) continue;
        if (keys.left_ctrl == ADDED && SIDES[i] == VK_LCONTROL) continue;
        // Windows may not have counted this very event yet.
        if (event->vkCode == SIDES[i] ? down : is_down((int)SIDES[i])) held |= modifier_of(SIDES[i]);
    }
    return held;
}

// Tells the left Ctrl that Windows adds to AltGr from the user's.
static void track_left_ctrl(const KBDLLHOOKSTRUCT *event, bool down) {
    bool together = keys.previous_down && keys.previous.time == event->time, counted = is_down(VK_LCONTROL);
    if (keys.left_ctrl == ADDED && !counted) keys.left_ctrl = USERS;
    if (down && event->vkCode == VK_LCONTROL) {
        if (counted && keys.left_ctrl_was_down && keys.left_ctrl != ADDED) keys.left_ctrl = USERS;
        else keys.left_ctrl = together && keys.previous.vkCode == VK_RMENU ? ADDED : FRESH;
    } else if (down && event->vkCode == VK_RMENU && keys.left_ctrl == FRESH && together && keys.previous.vkCode == VK_LCONTROL) {
        keys.left_ctrl = ADDED;
    }
    keys.left_ctrl_was_down = event->vkCode == VK_LCONTROL ? down : counted;
    keys.previous = *event;
    keys.previous_down = down;
}

static void end_if_clear(uint32_t at, uint32_t held) {
    row_t *row = &keys.rows[at];
    if (!row->holding || row->main == SWALLOWED || (held & row->modifiers)) return;
    // Text pasted while a modifier is still down would reach the app as a shortcut.
    row->holding = false;
    report(at, false);
}

static verdict_t on_key(uint32_t at, const KBDLLHOOKSTRUCT *event, bool down) {
    row_t *row = &keys.rows[at];
    uint32_t held = modifiers_after(event, down);
    bool altgrs = keys.has_altgr && (event->vkCode == VK_RMENU || (event->vkCode == VK_LCONTROL && keys.left_ctrl == ADDED));
    // AltGr with a key types, whatever else is down.
    bool types = keys.left_ctrl == ADDED && !(held & CTRL);
    uint32_t modifier = altgrs ? 0 : modifier_of(event->vkCode);
    verdict_t verdict = PASS;
    if (modifier) {
        if (!down && !(held & modifier) && (row->masks & modifier)) {
            row->masks &= ~modifier;
            verdict = MASK;
        }
    } else if (event->scanCode == row->scan && !(event->flags & LLKHF_EXTENDED)) {
        if (!down) {
            if (row->main == SWALLOWED) verdict = SWALLOW;
            row->main = UP;
        } else if (row->main == SWALLOWED) {
            return SWALLOW;
        } else if (row->main == UP && held == row->modifiers && !types) {
            row->main = SWALLOWED;
            row->masks |= row->modifiers & (ALT | LOGO);
            if (!row->holding) report(at, true);
            row->holding = row->hold;
            return SWALLOW;
        } else {
            row->main = PASSED;
        }
    }
    end_if_clear(at, held);
    return verdict;
}

// AltGr alone stays the app's, since it may still type a character together with the next key.
static verdict_t on_altgr(uint32_t at, const KBDLLHOOKSTRUCT *event, bool down) {
    static const int OTHERS[] = {VK_LCONTROL, VK_RCONTROL, VK_LSHIFT, VK_RSHIFT, VK_LMENU, VK_LWIN, VK_RWIN};
    row_t *row = &keys.rows[at];
    bool together = row->previous_down && row->previous.time == event->time;
    bool after_ctrl = together && row->previous.vkCode == VK_LCONTROL;
    bool after_altgr = together && row->previous.vkCode == VK_RMENU;
    row->previous = *event;
    row->previous_down = down;
    if (event->vkCode == VK_RMENU) {
        if (down && row->altgr == GR_UP) {
            row->altgr_ctrl = after_ctrl;
            row->altgr = GR_ALONE;
            for (size_t i = 0; i < ARRAYSIZE(OTHERS); i++) {
                if (is_down(OTHERS[i]) && !(after_ctrl && OTHERS[i] == VK_LCONTROL)) row->altgr = GR_CHORD;
            }
            if (row->altgr == GR_ALONE) row->waits_from = GetTickCount64();
        } else if (!down) {
            bool alone = row->altgr == GR_ALONE;
            // A press that never counted has no end either.
            if (row->holding) report(at, false);
            row->holding = row->altgr_ctrl = false;
            row->waits_from = 0;
            row->altgr = GR_UP;
            return alone ? MASK : PASS;
        }
    } else if (down && row->altgr == GR_ALONE) {
        if (event->vkCode == VK_LCONTROL && (row->altgr_ctrl || after_altgr)) {
            row->altgr_ctrl = true;
        } else {
            row->altgr = GR_CHORDED;
            row->waits_from = 0;
        }
    }
    return PASS;
}

// Notes that Enter was pressed in the window in front, in place of the oldest press.
static void note_enter(void) {
    HWND front = GetForegroundWindow();
    uint32_t at = 0;
    AcquireSRWLockExclusive(&lock);
    for (uint32_t i = 0; i < ENTERED; i++) {
        if (entered[i].window == front) {
            at = i;
            break;
        }
        if (entered[i].time < entered[at].time) at = i;
    }
    entered[at].window = front;
    entered[at].time = GetTickCount64();
    ReleaseSRWLockExclusive(&lock);
}

// Whether the keyboard is on the desktop of the lock screen or of an administrator prompt, which this program may not open.
static bool on_secure_desktop(void) {
    HDESK desktop = OpenInputDesktop(0, FALSE, DESKTOP_READOBJECTS);
    if (!desktop) return GetLastError() == ERROR_ACCESS_DENIED;
    CloseDesktop(desktop);
    return false;
}

// Takes every key as up once the user's desktop is back: the hook hears no key that came up on the other one.
static void CALLBACK on_desktop_switch(HWINEVENTHOOK, DWORD, HWND, LONG, LONG, DWORD, DWORD) {
    if (on_secure_desktop()) return;
    AcquireSRWLockExclusive(&lock);
    for (uint32_t i = 0; i < keys.count; i++) {
        row_t *row = &keys.rows[i];
        if (row->holding) report(i, false);
        *row = (row_t){.modifiers = row->modifiers, .scan = row->scan, .hold = row->hold};
    }
    ZeroMemory(keys.kept, sizeof keys.kept);
    keys.left_ctrl = USERS;
    keys.left_ctrl_was_down = keys.previous_down = false;
    ReleaseSRWLockExclusive(&lock);
}

// Whether the open list, or one that was open, takes the key. One that is down already or comes with a modifier stays the app's.
static bool on_list(const KBDLLHOOKSTRUCT *event, bool down) {
    static const int MODIFIERS[] = {VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN};
    for (uint32_t i = 0; i < ARRAYSIZE(LISTED); i++) {
        if (event->vkCode != LISTED[i]) continue;
        if (keys.kept[i]) {
            keys.kept[i] = down;
            return true;
        }
        if (!keys.list_open || !down || is_down((int)LISTED[i])) return false;
        for (size_t m = 0; m < ARRAYSIZE(MODIFIERS); m++) {
            if (is_down(MODIFIERS[m])) return false;
        }
        keys.kept[i] = true;
        report(LIST_KEYS + i, true);
        return true;
    }
    return false;
}

static LRESULT CALLBACK hook(int code, WPARAM message, LPARAM at) {
    const KBDLLHOOKSTRUCT *event = (const KBDLLHOOKSTRUCT *)at;
    bool down = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
    bool sent = event->flags & LLKHF_INJECTED;
    if (code == HC_ACTION && !sent) {
        AcquireSRWLockExclusive(&lock);
        bool listed = on_list(event, down);
        ReleaseSRWLockExclusive(&lock);
        if (listed) return 1;
    }
    // One that a program sends, such as the on-screen keyboard, starts a line as well.
    if (code == HC_ACTION && down && event->vkCode == VK_RETURN) note_enter();
    // What programs send, this one's pasting included, is no key press.
    if (code != HC_ACTION || sent) return CallNextHookEx(nullptr, code, message, at);
    verdict_t verdict = PASS;
    AcquireSRWLockExclusive(&lock);
    if (keys.has_altgr) track_left_ctrl(event, down);
    for (uint32_t i = 0; i < keys.count; i++) {
        verdict_t next = keys.rows[i].scan == ALT_RIGHT ? on_altgr(i, event, down) : on_key(i, event, down);
        if (next == SWALLOW || verdict == PASS) verdict = next;
    }
    ReleaseSRWLockExclusive(&lock);
    if (verdict == MASK) {
        DWORD extended = event->flags & LLKHF_EXTENDED ? KEYEVENTF_EXTENDEDKEY : 0;
        INPUT inputs[] = {
            {.type = INPUT_KEYBOARD, .ki = {.wVk = MASK_KEY}},
            {.type = INPUT_KEYBOARD, .ki = {.wVk = MASK_KEY, .dwFlags = KEYEVENTF_KEYUP}},
            {.type = INPUT_KEYBOARD, .ki = {.wVk = (WORD)event->vkCode, .dwFlags = KEYEVENTF_KEYUP | extended}}};
        // Without its replay, as toward an elevated window, the release itself must go through.
        if (SendInput(ARRAYSIZE(inputs), inputs, sizeof inputs[0]) == ARRAYSIZE(inputs)) return 1;
    }
    return verdict == SWALLOW ? 1 : CallNextHookEx(nullptr, code, message, at);
}

static DWORD WINAPI watch(void *) {
    MSG message;
    HHOOK installed = SetWindowsHookExW(WH_KEYBOARD_LL, hook, GetModuleHandleW(nullptr), 0);
    keys.error = installed ? ERROR_SUCCESS : GetLastError();
    // Gives this thread the queue that `thalvi_key_stop` posts to.
    PeekMessageW(&message, nullptr, WM_USER, WM_USER, PM_NOREMOVE);
    SetEvent(keys.ready);
    if (!installed) return 0;
    HWINEVENTHOOK switches = SetWinEventHook(EVENT_SYSTEM_DESKTOPSWITCH, EVENT_SYSTEM_DESKTOPSWITCH, nullptr, on_desktop_switch, 0, 0, WINEVENT_OUTOFCONTEXT);
    // Windows calls both from inside this wait.
    while (GetMessageW(&message, nullptr, 0, 0) > 0) {}
    if (switches) UnhookWinEvent(switches);
    UnhookWindowsHookEx(installed);
    return 0;
}

// Adds a key before `thalvi_key_start`: its place on the keyboard as a scan code, the modifiers it needs,
// and whether its release matters. The first key added is row 0.
void thalvi_key_add(uint32_t modifiers, uint32_t scan, uint32_t hold) {
    if (keys.count == ROWS) return;
    keys.has_altgr |= scan == ALT_RIGHT;
    keys.rows[keys.count++] = (row_t){.modifiers = modifiers, .scan = scan, .hold = hold != 0};
}

// Nonzero when this desktop gives out no keys.
int32_t thalvi_key_start(void) {
    keys.ready = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    if (!keys.ready) return 1;
    keys.thread = CreateThread(nullptr, 0, watch, nullptr, 0, &keys.thread_id);
    if (keys.thread) WaitForSingleObject(keys.ready, INFINITE);
    CloseHandle(keys.ready);
    if (keys.thread && !keys.error) return 0;
    if (keys.thread) CloseHandle(keys.thread);
    keys.thread = nullptr;
    return 1;
}

// Why a row does not work; 0 when it does. Windows refuses none.
int32_t thalvi_key_refused(uint32_t) {
    return 0;
}

// Has Up, Down, Enter and Escape work the list of recent dictations and not the app, or no longer. Nonzero when that cannot be.
int32_t thalvi_key_list(int32_t on) {
    AcquireSRWLockExclusive(&lock);
    keys.list_open = on != 0;
    ReleaseSRWLockExclusive(&lock);
    return 0;
}

// What happened next: a row's number from 1 on when its key went down, minus that when it came up, and
// 0 for nothing. The keys of the open list are 101 to 104.
int32_t thalvi_key_next(void) {
    int32_t event = 0;
    AcquireSRWLockExclusive(&lock);
    for (uint32_t i = 0; i < keys.count; i++) {
        row_t *row = &keys.rows[i];
        if (!row->waits_from || GetTickCount64() - row->waits_from < ALONE_MS) continue;
        row->waits_from = 0;
        row->holding = row->hold;
        report(i, true);
    }
    if (keys.length > 0) {
        event = keys.events[keys.first];
        keys.last = keys.times[keys.first];
        keys.first = (keys.first + 1) % EVENTS;
        keys.length--;
    }
    ReleaseSRWLockExclusive(&lock);
    return event;
}

// How many milliseconds ago the last event of `thalvi_key_next` happened; negative when nobody knows.
int32_t thalvi_key_age(void) {
    return (int32_t)(GetTickCount64() - keys.last);
}

// How many milliseconds ago Enter was last pressed in `window`; negative when nobody saw it.
int32_t thalvi_key_entered(uint64_t window) {
    int32_t age = -1;
    AcquireSRWLockExclusive(&lock);
    for (uint32_t i = 0; i < ENTERED; i++) {
        if (window != 0 && (uint64_t)(uintptr_t)entered[i].window == window) age = (int32_t)(GetTickCount64() - entered[i].time);
    }
    ReleaseSRWLockExclusive(&lock);
    return age;
}

// Gives all keys back and forgets them.
void thalvi_key_stop(void) {
    if (keys.thread) {
        PostThreadMessageW(keys.thread_id, WM_QUIT, 0, 0);
        WaitForSingleObject(keys.thread, INFINITE);
        CloseHandle(keys.thread);
    }
    ZeroMemory(&keys, sizeof keys);
}

// Windows gives a key without asking the user.

void thalvi_key_ask(const char *, size_t) {}

int32_t thalvi_key_grant(char *, size_t, uint64_t *) {
    return 0;
}

uint64_t thalvi_key_notes(char *, size_t) {
    return 0;
}

uint64_t thalvi_key_clock(void) {
    return 0;
}
