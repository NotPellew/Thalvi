// The text field that received a paste, and what an open menu has selected, read through UI Automation.
// An app that hangs can block such a call for a second, so each kind of question has a thread of its own. The
// functions here only leave a question for it or pick up its answer, and never wait.
#include <windows.h>
#include <objbase.h>
#include <oleauto.h>
#include <uiautomation.h>
#include <stdint.h>
#include <string.h>

// The SDK declares these for C but no import library defines all of them.
static const GUID ID_CUIAUTOMATION8 = {0xE22AD333, 0xB25F, 0x460C, {0x83, 0xD0, 0x05, 0x81, 0x10, 0x73, 0x95, 0xC9}};
static const GUID ID_IUIAUTOMATION2 = {0x34723AFF, 0x0C9D, 0x49D0, {0x98, 0x96, 0x7A, 0xB5, 0x2D, 0xF8, 0xCD, 0x8A}};
static const GUID ID_TEXT_PATTERN = {0x32EBA289, 0x3583, 0x42C9, {0x9C, 0x59, 0x3B, 0x6D, 0x9A, 0x1E, 0x9B, 0x6A}};
static const GUID ID_VALUE_PATTERN = {0xA94CD8B1, 0x0844, 0x4CD6, {0x9D, 0x2D, 0x64, 0x05, 0x37, 0xAB, 0x39, 0xE9}};
static const GUID ID_SELECTION_ITEM_PATTERN = {0xA8EFA66A, 0x0FDA, 0x421A, {0x91, 0x94, 0x38, 0x02, 0x1F, 0x35, 0x78, 0xEA}};

// The same numbers as in `field.blood`.
enum { WAITING = 0 };
enum { FIELD_TEXT = 1, FIELD_PROTECTED = 2, FIELD_CLOSED = 3, FIELD_UNREADABLE = 4, FIELD_NO_SERVICE = 5 };
enum { MENU_SELECTED = 1, MENU_NOTHING = 2, MENU_UNREADABLE = 3 };
enum { PICK_PRESSED = 0, PICK_WINDOW_CHANGED = 1, PICK_KEY_HELD = 2, PICK_UNSURE = 3 };

enum {
    MAX_UNITS = 40001,      // One more than 20,000 characters can take.
    TEXT_ROOM = 3 * MAX_UNITS,
    NAME_ROOM = 128,
    MAX_PARENTS = 64,       // A field in a web page is far below its window.
    FIELD_CALL_MS = 1000,   // The longest one call into the app may take.
    MENU_CALL_MS = 250,
};

typedef enum { FORGET, FIND, READ, MENU } ask_t;

typedef struct {
    ask_t ask;
    HWND window;
    wchar_t name[NAME_ROOM];
} question_t;

typedef struct {
    int32_t status;
    bool front;
    size_t length;
    char text[TEXT_ROOM];
} answer_t;

// A question and an answer, between the program and the thread that asks apps.
typedef struct {
    SRWLOCK lock;
    CONDITION_VARIABLE changed;
    bool wanted;
    bool running;
    bool pending;
    uint32_t serial;  // Of the last question. The answer to any other one is dropped.
    question_t question;
    answer_t answer;
    answer_t draft;   // Only the thread uses it.
    DWORD call_ms;
} lane_t;

static lane_t field = {.lock = SRWLOCK_INIT, .changed = CONDITION_VARIABLE_INIT, .call_ms = FIELD_CALL_MS};
static lane_t menu = {.lock = SRWLOCK_INIT, .changed = CONDITION_VARIABLE_INIT, .call_ms = MENU_CALL_MS};

// The field being watched. A control with a window of its own is found again through that for each read, because
// an element held across edits can keep returning the text it had when it was found.
typedef struct {
    IUIAutomationElement *element;
    HWND control;
} held_t;

static void let_go(held_t *held) {
    if (held->element) IUIAutomationElement_Release(held->element);
    *held = (held_t){};
}

// A client whose calls into an app give up after `call_ms`.
static IUIAutomation *open_client(DWORD call_ms) {
    IUIAutomation2 *client = nullptr;
    if (FAILED(CoCreateInstance(&ID_CUIAUTOMATION8, nullptr, CLSCTX_ALL, &ID_IUIAUTOMATION2, (void **)&client))) return nullptr;
    if (FAILED(IUIAutomation2_put_ConnectionTimeout(client, call_ms)) || FAILED(IUIAutomation2_put_TransactionTimeout(client, call_ms)) ||
        FAILED(IUIAutomation2_put_AutoSetFocus(client, FALSE))) {
        IUIAutomation2_Release(client);
        return nullptr;
    }
    return (IUIAutomation *)client;
}

// The top-level window `element` is in, or null.
static HWND window_of(IUIAutomation *client, IUIAutomationElement *element) {
    IUIAutomationTreeWalker *walker = nullptr;
    HWND found = nullptr;
    ULONGLONG until = GetTickCount64() + FIELD_CALL_MS;
    if (FAILED(IUIAutomation_get_ControlViewWalker(client, &walker))) return nullptr;
    IUIAutomationElement_AddRef(element);
    for (int i = 0; element && i < MAX_PARENTS && GetTickCount64() < until; i++) {
        UIA_HWND handle = nullptr;
        if (SUCCEEDED(IUIAutomationElement_get_CurrentNativeWindowHandle(element, &handle)) && handle) {
            found = GetAncestor((HWND)handle, GA_ROOT);
            break;
        }
        IUIAutomationElement *parent = nullptr;
        if (FAILED(IUIAutomationTreeWalker_GetParentElement(walker, element, &parent))) parent = nullptr;
        IUIAutomationElement_Release(element);
        element = parent;
    }
    if (element) IUIAutomationElement_Release(element);
    IUIAutomationTreeWalker_Release(walker);
    return found;
}

// The whole text of `element`: that of its document when it has one, else its value. Null when it shares none.
static BSTR whole_text(IUIAutomationElement *element) {
    IUIAutomationTextPattern *document = nullptr;
    IUIAutomationTextRange *range = nullptr;
    IUIAutomationValuePattern *value = nullptr;
    BSTR text = nullptr;
    // A missing pattern is a null pointer, not an error.
    if (SUCCEEDED(IUIAutomationElement_GetCurrentPatternAs(element, UIA_TextPatternId, &ID_TEXT_PATTERN, (void **)&document)) && document) {
        if (FAILED(IUIAutomationTextPattern_get_DocumentRange(document, &range))) range = nullptr;
        IUIAutomationTextPattern_Release(document);
    }
    if (range) {
        if (FAILED(IUIAutomationTextRange_GetText(range, MAX_UNITS, &text))) text = nullptr;
        IUIAutomationTextRange_Release(range);
        return text;
    }
    if (SUCCEEDED(IUIAutomationElement_GetCurrentPatternAs(element, UIA_ValuePatternId, &ID_VALUE_PATTERN, (void **)&value)) && value) {
        if (FAILED(IUIAutomationValuePattern_get_CurrentValue(value, &text))) text = nullptr;
        IUIAutomationValuePattern_Release(value);
    }
    return text;
}

static void free_text(BSTR text) {
    if (!text) return;
    SecureZeroMemory(text, SysStringByteLen(text));
    SysFreeString(text);
}

// Puts `text` into `answer`; false when there is none or too much of it.
static bool keep_text(answer_t *answer, BSTR text) {
    UINT units = text ? SysStringLen(text) : 0;
    if (!text || units > MAX_UNITS) return false;
    answer->length = units ? (size_t)WideCharToMultiByte(CP_UTF8, 0, text, (int)units, answer->text, sizeof answer->text, nullptr, nullptr) : 0;
    return units == 0 || answer->length > 0;
}

// Asks whether it is a password field before anything of its text is asked for.
static int32_t read_element(IUIAutomationElement *element, answer_t *answer) {
    BOOL password = FALSE;
    if (FAILED(IUIAutomationElement_get_CurrentIsPassword(element, &password))) return FIELD_UNREADABLE;
    if (password) return FIELD_PROTECTED;
    BSTR text = whole_text(element);
    bool kept = keep_text(answer, text);
    free_text(text);
    return kept ? FIELD_TEXT : FIELD_UNREADABLE;
}

static int32_t read_held(IUIAutomation *client, HWND window, const held_t *held, answer_t *answer) {
    IUIAutomationElement *element = held->element;
    // Looked at before the text, so text read after the window lost the focus is known to be the last.
    answer->front = GetForegroundWindow() == window;
    if (!IsWindow(window)) return FIELD_CLOSED;
    if (!element) return FIELD_UNREADABLE;
    if (!held->control) return read_element(element, answer);
    element = nullptr;
    if (FAILED(IUIAutomation_ElementFromHandle(client, held->control, &element)) || !element) return FIELD_UNREADABLE;
    int32_t status = read_element(element, answer);
    IUIAutomationElement_Release(element);
    return status;
}

// Holds the element that has the focus if it is in `window`.
static void find_field(IUIAutomation *client, HWND window, held_t *held) {
    IUIAutomationElement *element = nullptr;
    UIA_HWND control = nullptr;
    let_go(held);
    // Whatever has the focus in another window is none of this program's business.
    if (GetForegroundWindow() != window) return;
    if (FAILED(IUIAutomation_GetFocusedElement(client, &element)) || !element) return;
    if (window_of(client, element) != window) {
        IUIAutomationElement_Release(element);
        return;
    }
    if (FAILED(IUIAutomationElement_get_CurrentNativeWindowHandle(element, &control))) control = nullptr;
    *held = (held_t){.element = element, .control = (HWND)control};
}

// Everything called `name` below `root`, or everything when it is null.
static IUIAutomationElementArray *all_below(IUIAutomation *client, IUIAutomationElement *root, const wchar_t *name) {
    IUIAutomationCondition *condition = nullptr;
    IUIAutomationElementArray *found = nullptr;
    if (name) {
        VARIANT wanted = {.vt = VT_BSTR, .bstrVal = SysAllocString(name)};
        if (FAILED(IUIAutomation_CreatePropertyCondition(client, UIA_NamePropertyId, wanted, &condition))) condition = nullptr;
        VariantClear(&wanted);
    } else if (FAILED(IUIAutomation_CreateTrueCondition(client, &condition))) {
        condition = nullptr;
    }
    if (!condition) return nullptr;
    if (FAILED(IUIAutomationElement_FindAll(root, TreeScope_Descendants, condition, &found))) found = nullptr;
    IUIAutomationCondition_Release(condition);
    return found;
}

static bool is_kind(IUIAutomationElement *element, CONTROLTYPEID kind) {
    CONTROLTYPEID actual = 0;
    return SUCCEEDED(IUIAutomationElement_get_CurrentControlType(element, &actual)) && actual == kind;
}

static bool is_list(IUIAutomationElement *element) { return is_kind(element, UIA_ListControlTypeId); }

static bool is_selected_item(IUIAutomationElement *element) {
    IUIAutomationSelectionItemPattern *item = nullptr;
    BOOL selected = FALSE;
    if (!is_kind(element, UIA_ListItemControlTypeId)) return false;
    if (FAILED(IUIAutomationElement_GetCurrentPatternAs(element, UIA_SelectionItemPatternId, &ID_SELECTION_ITEM_PATTERN, (void **)&item)) || !item) return false;
    if (FAILED(IUIAutomationSelectionItemPattern_get_CurrentIsSelected(item, &selected))) selected = FALSE;
    IUIAutomationSelectionItemPattern_Release(item);
    return selected;
}

// The first of `all` that `fits`, or null. Lets go of `all`.
static IUIAutomationElement *first(IUIAutomationElementArray *all, bool (*fits)(IUIAutomationElement *)) {
    IUIAutomationElement *found = nullptr;
    int count = 0;
    if (!all) return nullptr;
    if (FAILED(IUIAutomationElementArray_get_Length(all, &count))) count = 0;
    for (int i = 0; i < count && !found; i++) {
        IUIAutomationElement *element = nullptr;
        if (FAILED(IUIAutomationElementArray_GetElement(all, i, &element)) || !element) continue;
        if (fits(element)) found = element;
        else IUIAutomationElement_Release(element);
    }
    IUIAutomationElementArray_Release(all);
    return found;
}

// Reads the name of the selected item in the list called `name` in `window`.
static int32_t read_menu(IUIAutomation *client, HWND window, const wchar_t *name, answer_t *answer) {
    IUIAutomationElement *root = nullptr;
    BSTR text = nullptr;
    if (FAILED(IUIAutomation_ElementFromHandle(client, window, &root)) || !root) return MENU_NOTHING;
    // Other controls, such as a sidebar button, can share the menu's name.
    IUIAutomationElement *list = first(all_below(client, root, name), is_list);
    // The items can sit in groups.
    IUIAutomationElement *item = list ? first(all_below(client, list, nullptr), is_selected_item) : nullptr;
    bool kept = item && SUCCEEDED(IUIAutomationElement_get_CurrentName(item, &text)) && keep_text(answer, text);
    free_text(text);
    if (item) IUIAutomationElement_Release(item);
    if (list) IUIAutomationElement_Release(list);
    IUIAutomationElement_Release(root);
    return kept ? MENU_SELECTED : MENU_NOTHING;
}

static void answer_question(IUIAutomation *client, const question_t *question, held_t *held, answer_t *answer) {
    answer->status = question->ask == MENU ? MENU_UNREADABLE : FIELD_NO_SERVICE;
    if (question->ask == FORGET) let_go(held);
    if (!client) return;
    if (question->ask == FIND) find_field(client, question->window, held);
    if (question->ask == FIND || question->ask == READ) answer->status = read_held(client, question->window, held, answer);
    if (question->ask == MENU) answer->status = read_menu(client, question->window, question->name, answer);
}

static void wipe(answer_t *answer) {
    SecureZeroMemory(answer->text, answer->length);
    answer->length = 0;
    answer->status = WAITING;
    answer->front = false;
}

static DWORD WINAPI serve(void *at) {
    lane_t *lane = at;
    held_t held = {};
    HRESULT com = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
    IUIAutomation *client = SUCCEEDED(com) ? open_client(lane->call_ms) : nullptr;
    AcquireSRWLockExclusive(&lane->lock);
    while (true) {
        while (lane->wanted && !lane->pending) SleepConditionVariableSRW(&lane->changed, &lane->lock, INFINITE, 0);
        if (!lane->wanted) break;
        question_t question = lane->question;
        uint32_t serial = lane->serial;
        lane->pending = false;
        ReleaseSRWLockExclusive(&lane->lock);
        answer_question(client, &question, &held, &lane->draft);
        AcquireSRWLockExclusive(&lane->lock);
        if (serial == lane->serial && question.ask != FORGET) {
            wipe(&lane->answer);
            memcpy(lane->answer.text, lane->draft.text, lane->draft.length);
            lane->answer.length = lane->draft.length;
            lane->answer.front = lane->draft.front;
            lane->answer.status = lane->draft.status;
        }
        wipe(&lane->draft);
    }
    // Whoever wants a thread from here on starts another one.
    ReleaseSRWLockExclusive(&lane->lock);
    let_go(&held);
    if (client) IUIAutomation_Release(client);
    if (SUCCEEDED(com)) CoUninitialize();
    AcquireSRWLockExclusive(&lane->lock);
    bool again = lane->wanted;
    lane->running = false;
    ReleaseSRWLockExclusive(&lane->lock);
    return again ? serve(at) : 0;
}

// Starts the thread of `lane` if it is not there yet, with the lock held.
static void start(lane_t *lane) {
    lane->wanted = true;
    if (lane->running) return;
    HANDLE thread = CreateThread(nullptr, 0, serve, lane, 0, nullptr);
    lane->running = thread != nullptr;
    if (thread) CloseHandle(thread);
}

// Leaves `question` for the thread, with the lock held. It replaces any question before it.
static void ask(lane_t *lane, const question_t *question) {
    wipe(&lane->answer);
    lane->serial++;
    lane->question = *question;
    lane->pending = lane->wanted && lane->running;
    if (!lane->pending && question->ask != FORGET) lane->answer.status = question->ask == MENU ? MENU_UNREADABLE : FIELD_NO_SERVICE;
    WakeConditionVariable(&lane->changed);
}

// Picks up the answer to the last question. Text that does not fit into `out` leaves `too_long` behind.
static int32_t pick_up(lane_t *lane, int32_t too_long, char *out, size_t room, uint64_t *length, int32_t *front) {
    *length = 0;
    AcquireSRWLockExclusive(&lane->lock);
    int32_t status = lane->answer.status;
    if (front) *front = lane->answer.front;
    if (lane->answer.length > room) {
        status = too_long;
    } else {
        memcpy(out, lane->answer.text, lane->answer.length);
        *length = lane->answer.length;
    }
    wipe(&lane->answer);
    ReleaseSRWLockExclusive(&lane->lock);
    return status;
}

// Starts or stops the thread that reads fields.
void thalvi_field_listen(int32_t on) {
    AcquireSRWLockExclusive(&field.lock);
    ask(&field, &(question_t){.ask = FORGET});
    if (on) start(&field);
    else field.wanted = false;
    ReleaseSRWLockExclusive(&field.lock);
    WakeConditionVariable(&field.changed);
}

// Notes that a paste into `window` follows, and lets go of the field before it.
void thalvi_field_arm(uint64_t window) {
    AcquireSRWLockExclusive(&field.lock);
    ask(&field, &(question_t){.ask = FORGET, .window = (HWND)(uintptr_t)window});
    ReleaseSRWLockExclusive(&field.lock);
}

// Asks for the text of the armed window's field: the one that has the focus now if `find`, else the one found last.
void thalvi_field_ask(int32_t find) {
    AcquireSRWLockExclusive(&field.lock);
    ask(&field, &(question_t){.ask = find ? FIND : READ, .window = field.question.window});
    ReleaseSRWLockExclusive(&field.lock);
}

int32_t thalvi_field_answer(char *out, size_t room, uint64_t *length, int32_t *front) {
    return pick_up(&field, FIELD_UNREADABLE, out, room, length, front);
}

// Asks for the selected item of the list called `name` in `window`.
void thalvi_menu_ask(uint64_t window, const char *name, size_t length) {
    question_t question = {.ask = MENU, .window = (HWND)(uintptr_t)window};
    int units = MultiByteToWideChar(CP_UTF8, 0, name, (int)length, question.name, NAME_ROOM - 1);
    question.name[units] = 0;
    AcquireSRWLockExclusive(&menu.lock);
    start(&menu);
    ask(&menu, &question);
    ReleaseSRWLockExclusive(&menu.lock);
}

int32_t thalvi_menu_answer(char *out, size_t room, uint64_t *length) {
    return pick_up(&menu, MENU_NOTHING, out, room, length, nullptr);
}

// Presses Tab if `window` is in front and the user holds no key that would join it.
int32_t thalvi_menu_pick(uint64_t window) {
    static const int MODIFIERS[] = {VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN};
    INPUT inputs[] = {
        {.type = INPUT_KEYBOARD, .ki = {.wVk = VK_TAB}},
        {.type = INPUT_KEYBOARD, .ki = {.wVk = VK_TAB, .dwFlags = KEYEVENTF_KEYUP}}};
    if (!window || GetForegroundWindow() != (HWND)(uintptr_t)window) return PICK_WINDOW_CHANGED;
    for (size_t i = 0; i < ARRAYSIZE(MODIFIERS); i++) if (GetAsyncKeyState(MODIFIERS[i]) & 0x8000) return PICK_KEY_HELD;
    UINT sent = SendInput(ARRAYSIZE(inputs), inputs, sizeof inputs[0]);
    if (sent == 1) SendInput(1, &inputs[1], sizeof inputs[1]);
    return sent == ARRAYSIZE(inputs) ? PICK_PRESSED : PICK_UNSURE;
}
