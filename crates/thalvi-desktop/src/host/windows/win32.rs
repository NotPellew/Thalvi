//! The real Win32 calls behind the host's seam; `unsafe` is allowed only here and in `overlay`.

#![expect(
    unsafe_code,
    reason = "platform: desktop window, clipboard and input operations rely on Win32 FFI; each block states its safety conditions"
)]

mod lock;

use std::cell::RefCell;
use std::ffi::c_void;
use std::io;
use std::mem::size_of;
use std::os::windows::io::AsRawHandle;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use ::windows::Win32::Foundation::{
    CloseHandle, FILETIME, GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM,
};
use ::windows::Win32::Graphics::Gdi::{
    DeleteEnhMetaFile, GetEnhMetaFileBits, HENHMETAFILE, SetEnhMetaFileBits,
};
use ::windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY, TokenIntegrityLevel,
};
use ::windows::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, CONSOLE_MODE, ENABLE_PROCESSED_INPUT,
    ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, SetConsoleMode,
};
use ::windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use ::windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use ::windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThreadId, GetProcessTimes, OpenProcess, OpenProcessToken,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use ::windows::Win32::UI::Accessibility::UnhookWinEvent;
use ::windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, HOT_KEY_MODIFIERS, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS,
    KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VSC_TO_VK, MAPVK_VSC_TO_VK_EX,
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, MapVirtualKeyW, RegisterHotKey,
    SendInput, UnregisterHotKey, VIRTUAL_KEY, VK_RETURN,
};
use ::windows::Win32::UI::Shell::ShellExecuteW;
use ::windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, EnumWindows, GW_OWNER, GWL_EXSTYLE, GetClassNameW, GetForegroundWindow,
    GetMessageW, GetWindow, GetWindowLongW, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, HC_ACTION, IsIconic, IsWindow, IsWindowVisible, KBDLLHOOKSTRUCT,
    LLKHF_EXTENDED, LLKHF_INJECTED, MB_ICONERROR, MB_OK, MSG, MessageBoxW, PostThreadMessageW,
    SW_RESTORE, SW_SHOWNORMAL, SetForegroundWindow, SetWindowsHookExW, ShowWindow,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_HOTKEY, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN,
    WM_SYSKEYUP, WS_EX_TOOLWINDOW,
};
use ::windows::core::{BOOL, HSTRING, PCWSTR, PWSTR, w};

use super::{
    Clip, ClipboardRefusal, CopiedAs, Data, Format, Hwnd, Identity, KeyEvent, Process,
    SNAPSHOT_LIMIT, Unsnapshottable, Win32, Windows, copied_as,
};
use crate::hold::{self, HoldChange, HoldHooks, KeyBind, KeyName, ListHook, ListKey, Verdict};
use crate::host::{HoldWatch, HostError, Modifier};

impl Windows<Real> {
    /// Connects a command to the terminal that started it, which Windows does not do for a GUI program
    /// such as a release build. `false` when its output goes nowhere.
    pub fn attach_terminal() -> bool {
        // Attaching would replace a file or pipe that cmd gave as the output.
        if !io::stdout().as_raw_handle().is_null() {
            return true;
        }
        // SAFETY: takes a process ID and no pointer.
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_ok()
    }

    /// Lets the terminal end this process on Ctrl+C and draw its escape sequences.
    ///
    /// Shells don't wait for a GUI program. Their prompt sets the terminal up for itself again, and
    /// `PowerShell`'s reads Ctrl+C as a key, so a command that keeps running calls this repeatedly.
    pub fn keep_terminal() {
        add_console_mode(&io::stdin(), ENABLE_PROCESSED_INPUT);
        add_console_mode(&io::stdout(), ENABLE_VIRTUAL_TERMINAL_PROCESSING);
    }
}

/// Does nothing when `stream` is no console, such as redirected input.
fn add_console_mode(stream: &impl AsRawHandle, wanted: CONSOLE_MODE) {
    let console = HANDLE(stream.as_raw_handle());
    let mut mode = CONSOLE_MODE::default();
    // SAFETY: a standard handle stays open for the process's life, and `mode` outlives the call.
    if unsafe { GetConsoleMode(console, &raw mut mode) }.is_ok() && !mode.contains(wanted) {
        // SAFETY: as above.
        let _ = unsafe { SetConsoleMode(console, mode | wanted) };
    }
}

/// The live Windows desktop.
pub struct Real;

fn handle(window: Hwnd) -> HWND {
    HWND(window as *mut c_void)
}

/// Closes a kernel handle when dropped.
struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the handle came from a successful open call and is closed exactly once, here.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Who runs process `pid`, or `None` when it is gone or Windows will not say.
/// Shows `message` in an error box titled `title` and waits until it is closed.
pub(super) fn message_box(title: &str, message: &str) {
    // SAFETY: both texts are `HSTRING`s, null-terminated and alive for the whole call, and no
    // owner window is given.
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(message),
            &HSTRING::from(title),
            MB_OK | MB_ICONERROR,
        );
    }
}

pub(super) fn process_by_pid(pid: u32) -> Option<Process> {
    // SAFETY: OpenProcess takes plain values; the handle it returns is owned by `Owned`.
    let process =
        Owned(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?);

    let mut times = [FILETIME::default(); 4];
    let [created, exited, kernel, user] = &mut times;
    // SAFETY: the handle is a live process handle and the four pointers are distinct, valid FILETIMEs.
    unsafe { GetProcessTimes(process.0, created, exited, kernel, user) }.ok()?;
    let started = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);

    let mut path = [0u16; 1024];
    let mut length = u32::try_from(path.len()).ok()?;
    // SAFETY: `path` has `length` writable units and `length` is updated to the units written.
    unsafe {
        QueryFullProcessImageNameW(
            process.0,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &raw mut length,
        )
    }
    .ok()?;
    let path = String::from_utf16_lossy(path.get(..usize::try_from(length).ok()?)?);
    let executable = path.rsplit('\\').next()?.to_owned();

    Some(Process {
        identity: Identity {
            pid,
            started,
            executable,
        },
        integrity: integrity_of(process.0),
    })
}

/// The mandatory integrity level (RID) of a process, or `None` when Windows will not say.
fn integrity_of(process: HANDLE) -> Option<u32> {
    let mut token = HANDLE::default();
    // SAFETY: `process` is a live process handle and `token` is a valid out pointer.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut token) }.ok()?;
    let token = Owned(token);

    let mut needed = 0u32;
    // SAFETY: a null buffer of length 0 only asks for the size, which is written to `needed`.
    let _ = unsafe { GetTokenInformation(token.0, TokenIntegrityLevel, None, 0, &raw mut needed) };
    // u64 units keep the buffer aligned for the pointer inside TOKEN_MANDATORY_LABEL.
    let mut buffer = vec![0u64; usize::try_from(needed).ok()?.div_ceil(size_of::<u64>())];
    if buffer.is_empty() {
        return None;
    }
    // SAFETY: `buffer` holds at least `needed` writable bytes.
    unsafe {
        GetTokenInformation(
            token.0,
            TokenIntegrityLevel,
            Some(buffer.as_mut_ptr().cast::<c_void>()),
            needed,
            &raw mut needed,
        )
    }
    .ok()?;
    // SAFETY: Windows filled `buffer` with a TOKEN_MANDATORY_LABEL whose SID points into it, and
    // the buffer outlives these reads.
    unsafe {
        let label = &*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>();
        let sub_authorities = *GetSidSubAuthorityCount(label.Label.Sid);
        let last = u32::from(sub_authorities.checked_sub(1)?);
        Some(*GetSidSubAuthority(label.Label.Sid, last))
    }
}

/// Whether the user sees `window` as an app window, not a tool window or a dialog's owner chain.
fn is_app_window(window: HWND) -> bool {
    // SAFETY: these calls only read state of a window handle; a stale handle makes them fail.
    unsafe {
        let extended = GetWindowLongW(window, GWL_EXSTYLE).cast_unsigned();
        IsWindowVisible(window).as_bool()
            && extended & WS_EX_TOOLWINDOW.0 == 0
            && GetWindow(window, GW_OWNER).is_err()
    }
}

unsafe extern "system" fn collect_window(window: HWND, windows: LPARAM) -> BOOL {
    if is_app_window(window) {
        // SAFETY: `windows` is the `&mut Vec<Hwnd>` that `app_windows` passed to EnumWindows,
        // which stays alive and unaliased for the whole enumeration.
        let windows = unsafe { &mut *(windows.0 as *mut Vec<Hwnd>) };
        windows.push(window.0 as Hwnd);
    }
    BOOL::from(true)
}

fn input(event: KeyEvent) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if event.release {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(event.key),
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// A virtual key that no key sends, tapped between a swallowed hold key and the release of its Alt
/// or Win so the focused app does not take that release for a lone press that opens its menu.
const MASK_KEY: u16 = 0xE8;

type OnChange = Box<dyn Fn(usize, HoldChange) + Send>;
type OnListKey = Box<dyn Fn(ListKey) + Send>;
type OnEnter = Box<dyn Fn() + Send>;

/// Whether the list of recent dictations is open, so the hook takes its keys.
static LIST_OPEN: AtomicBool = AtomicBool::new(false);

/// What the keyboard hook procedure works with; it runs on the thread that installed the hook.
struct Rules {
    hooks: HoldHooks,
    rows: usize,
    on_change: OnChange,
    list: ListHook,
    on_list_key: OnListKey,
    on_enter: OnEnter,
}

mod switch;

thread_local! {
    static RULES: RefCell<Option<Rules>> = const { RefCell::new(None) };
}

fn virtual_input(code: u16, release: bool, extended: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if release {
        flags |= KEYEVENTF_KEYUP;
    }
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(code),
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Taps the unused key, then lets the release of `modifier` through behind it; says how many of
/// the events went in.
fn mask_release(modifier: u16, extended: bool) -> usize {
    let inputs = [
        virtual_input(MASK_KEY, false, false),
        virtual_input(MASK_KEY, true, false),
        virtual_input(modifier, true, extended),
    ];
    let Ok(size) = i32::try_from(size_of::<INPUT>()) else {
        return 0;
    };
    // SAFETY: `inputs` is a valid slice of INPUT structures and `size` is the size of one. The hook
    // skips these events, which are marked as injected.
    unsafe { SendInput(&inputs, size) as usize }
}

/// Whether the keyboard holds `vk` down right now.
fn physically_down(vk: u16) -> bool {
    // SAFETY: GetAsyncKeyState takes a plain key code.
    unsafe { GetAsyncKeyState(i32::from(vk)) }.cast_unsigned() & 0x8000 != 0
}

/// The low-level keyboard hook: keeps the hold key from the focused app, passes every other key.
unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION.cast_signed() {
        // SAFETY: for HC_ACTION, `lparam` points to a KBDLLHOOKSTRUCT that lives until this
        // procedure returns.
        let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let message = u32::try_from(wparam.0).unwrap_or(0);
        let down = matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN);
        if down || matches!(message, WM_KEYUP | WM_SYSKEYUP) {
            let extended = info.flags.0 & LLKHF_EXTENDED.0 != 0;
            let event = hold::KeyEvent {
                vk: u16::try_from(info.vkCode).unwrap_or(0),
                scan_code: u16::try_from(info.scanCode).unwrap_or(0),
                extended,
                down,
                injected: info.flags.0 & LLKHF_INJECTED.0 != 0,
                time: info.time,
            };
            let decision = RULES.with(|rules| {
                let mut rules = rules.try_borrow_mut().ok()?;
                let rules = rules.as_mut()?;
                let (verdict, changes) = rules.hooks.on_event(event, physically_down);
                for (row, change) in changes {
                    (rules.on_change)(row, change);
                }
                let open = LIST_OPEN.load(Ordering::SeqCst);
                let (listed, key) = rules.list.on_event(event, open, physically_down);
                if let Some(key) = key {
                    (rules.on_list_key)(key);
                }
                let verdict = if listed == Verdict::Swallow {
                    listed
                } else {
                    verdict
                };
                if down && event.vk == VK_RETURN.0 && verdict != Verdict::Swallow {
                    (rules.on_enter)();
                }
                Some(verdict)
            });
            match decision {
                Some(Verdict::Swallow) => return LRESULT(1),
                Some(Verdict::Mask) => {
                    if Verdict::after_mask(mask_release(event.vk, extended)) == Verdict::Swallow {
                        return LRESULT(1);
                    }
                }
                Some(Verdict::Pass) | None => {}
            }
        }
    }
    // SAFETY: the arguments are the ones this procedure was called with.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Stops a dedicated message loop and waits for its thread to unregister its input source.
struct MessageThread {
    id: u32,
    join: Option<JoinHandle<()>>,
}

impl Drop for MessageThread {
    fn drop(&mut self) {
        // SAFETY: plain values; the thread runs a message loop that ends on WM_QUIT.
        let _ = unsafe { PostThreadMessageW(self.id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

/// Starts the keyboard hook for `keys` on a thread of its own, reporting each change to `on_change`
/// each key of the open list to `on_list_key`, and each Enter an app gets to `on_enter`.
pub(super) fn watch_hold_keys(
    keys: Vec<KeyBind>,
    on_change: OnChange,
    on_list_key: OnListKey,
    on_enter: OnEnter,
) -> Result<HoldWatch, HostError> {
    let (ready_tx, ready) = std::sync::mpsc::channel();
    let join = std::thread::Builder::new()
        .name("thalvi-hold-key".to_owned())
        .spawn(move || {
            let rows = keys.len();
            RULES.with(|rules| {
                *rules.borrow_mut() = Some(Rules {
                    hooks: HoldHooks::new(&keys),
                    rows,
                    on_change,
                    list: ListHook::default(),
                    on_list_key,
                    on_enter,
                });
            });
            // SAFETY: `keyboard_hook` has the signature the hook requires and, as a low-level
            // hook, needs no module handle.
            let installed =
                unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), None, 0) };
            let hook = match installed {
                Ok(hook) => hook,
                Err(error) => {
                    let _ = ready_tx.send(Err(error.to_string()));
                    return;
                }
            };
            let switches = switch::watch_desktop_switches();
            // SAFETY: no arguments.
            let _ = ready_tx.send(Ok(unsafe { GetCurrentThreadId() }));
            let mut message = MSG::default();
            // Windows calls both hooks from inside this wait. GetMessageW returns 0 on WM_QUIT.
            // SAFETY: `message` is a valid MSG.
            while unsafe { GetMessageW(&raw mut message, None, 0, 0) }.0 > 0 {}
            // SAFETY: `switches` came from this thread's call above and is removed once.
            let _ = unsafe { UnhookWinEvent(switches) };
            // SAFETY: `hook` came from the successful call above and is removed once.
            let _ = unsafe { UnhookWindowsHookEx(hook) };
            RULES.with(|rules| {
                if let Some(rules) = rules.borrow_mut().take() {
                    // A key still held when watching ends must not stay down.
                    for row in 0..rules.rows {
                        (rules.on_change)(row, HoldChange::Up);
                    }
                }
            });
        })
        .map_err(|error| refused(&error.to_string()))?;
    match ready.recv() {
        Ok(Ok(id)) => Ok(HoldWatch::new(MessageThread {
            id,
            join: Some(join),
        })),
        Ok(Err(reason)) => Err(refused(&reason)),
        Err(_) => Err(refused("the keyboard hook thread stopped")),
    }
}

fn refused(reason: &str) -> HostError {
    HostError::Unsupported(format!(
        "Windows refused the keyboard hook for the dictation key: {reason}"
    ))
}

/// The hot key id the Control key registers under, on the thread that watches it.
const CONTROL_HOTKEY: i32 = 0x0001;

type OnPress = Box<dyn Fn() + Send + Sync>;

/// The modifier flags the Control key's hot key needs: every modifier the key names, and never a
/// repeat while the key is held down.
fn control_modifiers(key: &KeyName) -> HOT_KEY_MODIFIERS {
    let mut modifiers = MOD_NOREPEAT;
    for modifier in key.modifiers() {
        modifiers |= match modifier {
            Modifier::Ctrl => MOD_CONTROL,
            Modifier::Shift => MOD_SHIFT,
            Modifier::Alt => MOD_ALT,
            Modifier::Logo => MOD_WIN,
        };
    }
    modifiers
}

/// The virtual key the physical key `key` types in the keyboard layout in use; 0 when the layout
/// names none, which Windows refuses to register.
fn virtual_key(key: &KeyName) -> u32 {
    let scan = u32::from(key.scan_code());
    // `AltGr` is an extended key: its scan code needs the prefix that tells it from the left Alt.
    let (scan, kind) = if key.is_altgr() {
        (scan | 0xE000, MAPVK_VSC_TO_VK_EX)
    } else {
        (scan, MAPVK_VSC_TO_VK)
    };
    // SAFETY: plain values.
    unsafe { MapVirtualKeyW(scan, kind) }
}

/// Starts the Control key `key` as a Windows hot key on a thread of its own, reporting each press
/// to `on_press`. Dropping the watch unregisters the key.
pub(super) fn watch_control_key(key: &KeyName, on_press: OnPress) -> Result<HoldWatch, HostError> {
    let name = key.to_string();
    let modifiers = control_modifiers(key);
    let vk = virtual_key(key);
    let (ready_tx, ready) = std::sync::mpsc::channel();
    let join = std::thread::Builder::new()
        .name("thalvi-control-key".to_owned())
        .spawn(move || {
            // SAFETY: no owner window ties the hot key to this thread; the id, modifiers and key
            // are plain values.
            if let Err(error) = unsafe { RegisterHotKey(None, CONTROL_HOTKEY, modifiers, vk) } {
                let _ = ready_tx.send(Err(error.to_string()));
                return;
            }
            // SAFETY: no arguments.
            let _ = ready_tx.send(Ok(unsafe { GetCurrentThreadId() }));
            let mut message = MSG::default();
            // Windows reports each press as a WM_HOTKEY inside this wait. GetMessageW returns 0
            // on WM_QUIT.
            // SAFETY: `message` is a valid MSG.
            while unsafe { GetMessageW(&raw mut message, None, 0, 0) }.0 > 0 {
                if message.message == WM_HOTKEY {
                    on_press();
                }
            }
            // SAFETY: the hot key was registered on this thread and is removed once.
            let _ = unsafe { UnregisterHotKey(None, CONTROL_HOTKEY) };
        })
        .map_err(|error| control_refused(&name, &error.to_string()))?;
    match ready.recv() {
        Ok(Ok(id)) => Ok(HoldWatch::new(MessageThread {
            id,
            join: Some(join),
        })),
        Ok(Err(reason)) => Err(control_refused(&name, &reason)),
        Err(_) => Err(control_refused(&name, "the hot key thread stopped")),
    }
}

/// Why Windows would not take the Control key, in the words the setting shows.
fn control_refused(key: &str, reason: &str) -> HostError {
    HostError::Unsupported(format!(
        "Windows refused the Control key {key}: {reason}. Pick another key."
    ))
}

/// Holds the clipboard open; closes it when dropped.
struct Clipboard;

impl Clipboard {
    fn open() -> Option<Self> {
        // Another program, such as a clipboard manager, may hold it for a moment.
        for _ in 0..10 {
            // SAFETY: a null owner window is allowed; success is paired with CloseClipboard in Drop.
            if unsafe { OpenClipboard(None) }.is_ok() {
                return Some(Self);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        None
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: this process opened the clipboard in `open`.
        let _ = unsafe { CloseClipboard() };
    }
}

/// Hands the open clipboard a copy of `bytes` as data in `format`.
fn set_data(format: u32, bytes: &[u8]) -> bool {
    // SAFETY: the block is allocated for `bytes.len()` bytes, locked while copied into, and either
    // owned by the clipboard after SetClipboardData succeeds or freed here when it fails.
    unsafe {
        let Ok(memory) = GlobalAlloc(GMEM_MOVEABLE, bytes.len()) else {
            return false;
        };
        let destination = GlobalLock(memory);
        if destination.is_null() {
            let _ = GlobalFree(Some(memory));
            return false;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), destination.cast::<u8>(), bytes.len());
        let _ = GlobalUnlock(memory);
        let accepted = SetClipboardData(format, Some(HANDLE(memory.0))).is_ok();
        if !accepted {
            let _ = GlobalFree(Some(HGLOBAL(memory.0)));
        }
        accepted
    }
}

/// Hands the open clipboard an enhanced metafile made from `bits`.
fn set_metafile(format: u32, bits: &[u8]) -> bool {
    // SAFETY: `bits` outlives the call; the metafile is owned by the clipboard once
    // SetClipboardData succeeds, and deleted here when it fails.
    unsafe {
        let metafile = SetEnhMetaFileBits(bits);
        if metafile.is_invalid() {
            return false;
        }
        let accepted = SetClipboardData(format, Some(HANDLE(metafile.0))).is_ok();
        if !accepted {
            let _ = DeleteEnhMetaFile(Some(metafile));
        }
        accepted
    }
}

/// Empties the open clipboard and puts `clips` on it, in order.
fn write(clips: &[Clip]) -> Result<(), ClipboardRefusal> {
    // SAFETY: the clipboard is open, as EmptyClipboard requires.
    if unsafe { EmptyClipboard() }.is_err() {
        return Err(ClipboardRefusal::NotEmptied);
    }
    for clip in clips {
        let (format, failed) = match clip.format {
            Format::Id(id) => (id, ClipboardRefusal::Refused),
            // SAFETY: the name is a valid NUL-terminated wide string that outlives the call.
            Format::Mark(name) => (
                unsafe { RegisterClipboardFormatW(&HSTRING::from(name)) },
                ClipboardRefusal::Unmarked,
            ),
        };
        let accepted = format != 0
            && match &clip.data {
                Data::Bytes(bytes) => set_data(format, bytes),
                Data::EnhancedMetafile(bits) => set_metafile(format, bits),
            };
        if !accepted {
            return Err(failed);
        }
    }
    Ok(())
}

/// The bytes of the open clipboard's global memory block in `format`.
fn global_bytes(format: u32) -> Option<Vec<u8>> {
    // SAFETY: the clipboard is open; the handle stays owned by the clipboard and is only read
    // while locked, for the size Windows reports.
    unsafe {
        let memory = HGLOBAL(GetClipboardData(format).ok()?.0);
        let size = GlobalSize(memory);
        let source = GlobalLock(memory);
        if source.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(source.cast::<u8>(), size).to_vec();
        let _ = GlobalUnlock(memory);
        Some(bytes)
    }
}

/// The bits of the open clipboard's enhanced metafile.
fn metafile_bits(format: u32) -> Option<Vec<u8>> {
    // SAFETY: the clipboard is open and owns the metafile; GetEnhMetaFileBits writes at most
    // the buffer's length.
    unsafe {
        let metafile = HENHMETAFILE(GetClipboardData(format).ok()?.0);
        let size = GetEnhMetaFileBits(metafile, None);
        let mut bits = vec![0u8; usize::try_from(size).ok()?];
        (size != 0 && GetEnhMetaFileBits(metafile, Some(&mut bits)) == size).then_some(bits)
    }
}

/// Every format the open clipboard lists, in its order.
fn listed_formats() -> Vec<u32> {
    let mut formats = Vec::new();
    let mut format = 0;
    loop {
        // SAFETY: the clipboard is open; 0 starts the enumeration and ends it.
        format = unsafe { EnumClipboardFormats(format) };
        if format == 0 {
            return formats;
        }
        formats.push(format);
    }
}

impl Win32 for Real {
    fn list_keys(&self, on: bool) {
        LIST_OPEN.store(on, Ordering::SeqCst);
    }

    fn foreground(&self) -> Option<Hwnd> {
        // SAFETY: GetForegroundWindow takes no arguments.
        let window = unsafe { GetForegroundWindow() };
        (!window.0.is_null()).then_some(window.0 as Hwnd)
    }

    fn title(&self, window: Hwnd) -> String {
        let window = handle(window);
        // SAFETY: a stale handle returns 0, so nothing is read.
        let length = unsafe { GetWindowTextLengthW(window) };
        if length <= 0 {
            return String::new();
        }
        let mut buffer = vec![0u16; usize::try_from(length).unwrap_or(0).saturating_add(1)];
        // SAFETY: `buffer` has room for the text and a null, and outlives the call.
        let written = unsafe { GetWindowTextW(window, &mut buffer) };
        if written <= 0 {
            return String::new();
        }
        let end = usize::try_from(written).unwrap_or(0).min(buffer.len());
        String::from_utf16_lossy(&buffer[..end])
    }

    fn class(&self, window: Hwnd) -> String {
        // Window class names are at most 256 characters.
        let mut buffer = [0u16; 256];
        // SAFETY: a stale handle returns 0, so nothing is read; `buffer` outlives the call.
        let written = unsafe { GetClassNameW(handle(window), &mut buffer) };
        let end = usize::try_from(written).unwrap_or(0).min(buffer.len());
        String::from_utf16_lossy(&buffer[..end])
    }

    fn process(&self, window: Hwnd) -> Option<Process> {
        let window = handle(window);
        let mut pid = 0u32;
        // SAFETY: both calls tolerate a stale handle; `pid` is a valid out pointer.
        let owner = unsafe {
            IsWindow(Some(window)).as_bool()
                && GetWindowThreadProcessId(window, Some(&raw mut pid)) != 0
        };
        if owner && pid != 0 {
            process_by_pid(pid)
        } else {
            None
        }
    }

    fn app_windows(&self) -> Vec<Hwnd> {
        let mut windows = Vec::new();
        // SAFETY: the callback only reads `windows` through the pointer, which outlives the call.
        let _ = unsafe { EnumWindows(Some(collect_window), LPARAM(&raw mut windows as isize)) };
        windows
    }

    fn minimized(&self, window: Hwnd) -> bool {
        // SAFETY: a stale window handle makes the query return false.
        unsafe { IsIconic(handle(window)).as_bool() }
    }

    fn restore(&self, window: Hwnd) {
        // SAFETY: the handle is opaque and a closed window makes the operation fail.
        unsafe {
            let _ = ShowWindow(handle(window), SW_RESTORE);
        }
    }

    fn foreground_window(&self, window: Hwnd) {
        // SAFETY: the handle is opaque and a closed window makes the operation fail.
        unsafe {
            let _ = SetForegroundWindow(handle(window));
        }
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }

    fn own_integrity(&self) -> Option<u32> {
        // SAFETY: GetCurrentProcess returns a pseudo-handle that needs no closing.
        integrity_of(unsafe { GetCurrentProcess() })
    }

    fn send_input(&self, events: &[KeyEvent]) -> usize {
        let inputs: Vec<INPUT> = events.iter().copied().map(input).collect();
        let Ok(size) = i32::try_from(size_of::<INPUT>()) else {
            return 0;
        };
        // SAFETY: `inputs` is a valid slice of INPUT structures and `size` is the size of one.
        unsafe { SendInput(&inputs, size) as usize }.min(events.len())
    }

    fn clipboard_sequence(&self) -> u32 {
        // SAFETY: no arguments.
        unsafe { GetClipboardSequenceNumber() }
    }

    fn snapshot_clipboard(&self) -> Result<Vec<Clip>, Unsnapshottable> {
        let _clipboard = Clipboard::open().ok_or(Unsnapshottable::Busy)?;
        let listed = listed_formats();
        let mut clips = Vec::new();
        let mut total = 0usize;
        for &format in &listed {
            let data = match copied_as(format, &listed) {
                CopiedAs::Synthesized => continue,
                CopiedAs::Handle => return Err(Unsnapshottable::Handle(format)),
                CopiedAs::Bytes => global_bytes(format).map(Data::Bytes),
                CopiedAs::EnhancedMetafile => metafile_bits(format).map(Data::EnhancedMetafile),
            }
            .ok_or(Unsnapshottable::Unreadable(format))?;
            total = total.saturating_add(data.len());
            if total > SNAPSHOT_LIMIT {
                return Err(Unsnapshottable::TooLarge);
            }
            clips.push(Clip {
                format: Format::Id(format),
                data,
            });
        }
        Ok(clips)
    }

    fn set_clipboard(&self, clips: &[Clip]) -> Result<u32, ClipboardRefusal> {
        let clipboard = Clipboard::open().ok_or(ClipboardRefusal::Busy)?;
        write(clips)?;
        // Windows raises the sequence number again when the clipboard closes.
        drop(clipboard);
        Ok(self.clipboard_sequence())
    }

    fn restore_clipboard(&self, clips: &[Clip], written: u32) -> Result<bool, ClipboardRefusal> {
        let _clipboard = Clipboard::open().ok_or(ClipboardRefusal::Busy)?;
        if self.clipboard_sequence() != written {
            return Ok(false);
        }
        write(clips).map(|()| true)
    }

    fn open_url(&self, url: &str) -> bool {
        let wide: Vec<u16> = url.encode_utf16().chain([0]).collect();
        // SAFETY: both strings are NUL-terminated and outlive the call.
        let result = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                PCWSTR(wide.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        // ShellExecuteW reports success as a value above 32.
        result.0 as usize > 32
    }

    fn selected_in_list(&self, window: Hwnd, list: &str) -> Option<String> {
        super::field::selected(window, list)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use ::windows::Win32::System::Ole::CF_HDROP;
    use ::windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    use super::super::{Windows, clipboard::MARKS, dictation};
    use super::*;
    use crate::host::{CopyKind, Host, Restored};

    fn registered(name: &str) -> u32 {
        // SAFETY: the name is a NUL-terminated wide string that outlives the call.
        unsafe { RegisterClipboardFormatW(&HSTRING::from(name)) }
    }

    /// Whether `clips` hold `format` starting with `bytes`; Windows may round a block's size up.
    fn holds(clips: &[Clip], format: u32, bytes: &[u8]) -> bool {
        clips.iter().any(|clip| {
            clip.format == Format::Id(format)
                && matches!(&clip.data, Data::Bytes(held) if held.starts_with(bytes))
        })
    }

    fn text(text: &str) -> Clip {
        dictation(text).pop().unwrap()
    }

    fn utf16(text: &str) -> Vec<u8> {
        text.encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect()
    }

    #[test]
    fn the_real_clipboard_takes_a_marked_copy_and_gets_back_what_it_held() {
        let users = Real.snapshot_clipboard().expect(
            "this test puts the clipboard back afterwards, so it needs one it can copy; \
             copy some text and run it again",
        );
        let checked = std::panic::catch_unwind(clipboard_round_trips);
        let now = Real.clipboard_sequence();
        assert_eq!(Real.restore_clipboard(&users, now), Ok(true));
        if let Err(panic) = checked {
            std::panic::resume_unwind(panic);
        }
    }

    fn clipboard_round_trips() {
        let html = Clip {
            format: Format::Id(registered("HTML Format")),
            data: Data::Bytes(b"<b>mine</b>\0".to_vec()),
        };
        let mine = [html, text("mine")];
        let unicode = 13;
        let desktop = Windows::new(Real).unwrap();

        desktop.copy("dictated", CopyKind::Dictation).unwrap();
        let copied = Real.snapshot_clipboard().unwrap();
        for mark in MARKS {
            assert!(holds(&copied, registered(mark), &[0; 4]), "{mark}");
        }
        assert!(holds(&copied, unicode, &utf16("dictated")));

        let recording = r"C:\Temp\Thälvi voice 🎤.wav";
        desktop.copy_audio(Path::new(recording), None).unwrap();
        let copied = Real.snapshot_clipboard().unwrap();
        for mark in MARKS {
            assert!(holds(&copied, registered(mark), &[0; 4]), "{mark}");
        }
        assert!(!holds(&copied, unicode, &[]));
        {
            let _clipboard = Clipboard::open().unwrap();
            // SAFETY: the clipboard owns this file list while open, and the buffer outlives the read.
            unsafe {
                let files = HDROP(GetClipboardData(CF_HDROP.0.into()).unwrap().0);
                assert_eq!(DragQueryFileW(files, u32::MAX, None), 1);
                let mut path = [0; 260];
                let len = DragQueryFileW(files, 0, Some(&mut path)) as usize;
                assert_eq!(String::from_utf16(&path[..len]).unwrap(), recording);
            }
        }

        for newer in [false, true] {
            assert_eq!(
                Real.restore_clipboard(&mine, Real.clipboard_sequence()),
                Ok(true)
            );
            let pending = desktop.replace_clipboard(None, "dictated").unwrap();
            *desktop.pending() = Some(pending);
            if newer {
                assert_eq!(
                    Real.restore_clipboard(&[text("newer")], Real.clipboard_sequence()),
                    Ok(true)
                );
            }

            let restored = desktop.restore_clipboard().unwrap();

            let now = Real.snapshot_clipboard().unwrap();
            if newer {
                assert_eq!(restored, Restored::Newer);
                assert!(holds(&now, unicode, &utf16("newer")));
            } else {
                assert!(matches!(restored, Restored::Back { .. }), "{restored:?}");
                assert!(holds(&now, registered("HTML Format"), b"<b>mine</b>\0"));
                assert!(holds(&now, unicode, &utf16("mine")));
                for mark in MARKS {
                    assert!(!holds(&now, registered(mark), &[]), "{mark}");
                }
            }
        }
    }

    #[test]
    fn the_control_keys_modifiers_cover_every_modifier_and_never_repeat() {
        for (name, expected) in [
            ("F11", MOD_NOREPEAT),
            ("Ctrl+Shift+F11", MOD_NOREPEAT | MOD_CONTROL | MOD_SHIFT),
            ("Alt+KeyC", MOD_NOREPEAT | MOD_ALT),
            ("Win+F11", MOD_NOREPEAT | MOD_WIN),
        ] {
            let key = hold::KeyName::parse(name).unwrap();
            assert_eq!(control_modifiers(&key), expected, "{name}");
        }
    }
}
