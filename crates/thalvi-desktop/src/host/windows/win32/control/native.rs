//! Live console proof and the dedicated Raw Input message pump.

mod guided;

use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTS_INFO_CLASS, WTS_SESSIONSTATE_LOCK, WTS_SESSIONSTATE_UNLOCK,
    WTSActive, WTSClientProtocolType, WTSFreeMemory, WTSGetActiveConsoleSessionId, WTSINFOEXW,
    WTSQuerySessionInformationW, WTSSessionInfoEx,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, GetThreadDesktop,
    GetUserObjectInformationW, OpenInputDesktop, UOI_IO,
};
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::Input::{
    GetRawInputData, GetRegisteredRawInputDevices, HRAWINPUT, MOUSE_MOVE_ABSOLUTE, RAWINPUT,
    RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT, RIDEV_INPUTSINK, RIDEV_REMOVE, RIM_TYPEKEYBOARD,
    RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DispatchMessageW, GetMessageW, HWND_MESSAGE, MSG, PM_REMOVE, PeekMessageW,
    PostThreadMessageW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_INPUT, WM_QUIT,
};
use windows::core::{BOOL, PWSTR, w};

use super::super::{Hwnd, Real, Win32};
use super::{Console, Input, Refusal, TAG, Watch, generic_key, key_target};

fn session_info<T>(
    session: u32,
    class: WTS_INFO_CLASS,
    read: impl FnOnce(PWSTR, u32) -> T,
) -> Option<T> {
    let mut buffer = PWSTR::null();
    let mut bytes = 0;
    // SAFETY: WTS writes the allocated buffer and its length into live outputs.
    unsafe { WTSQuerySessionInformationW(None, session, class, &raw mut buffer, &raw mut bytes) }
        .ok()?;
    if buffer.is_null() {
        return None;
    }
    let result = read(buffer, bytes);
    // SAFETY: the query succeeded and the buffer is no longer used.
    unsafe { WTSFreeMemory(buffer.0.cast()) };
    Some(result)
}

fn input_desktop() -> windows::core::Result<bool> {
    let mut active = BOOL::default();
    // SAFETY: close only the handle opened here; the thread desktop is borrowed.
    unsafe {
        let input = OpenInputDesktop(DESKTOP_CONTROL_FLAGS::default(), false, DESKTOP_READOBJECTS)?;
        CloseDesktop(input)?;
        let current = GetThreadDesktop(GetCurrentThreadId())?;
        GetUserObjectInformationW(
            HANDLE(current.0),
            UOI_IO,
            Some((&raw mut active).cast()),
            win_size::<BOOL>(),
            None,
        )?;
    }
    Ok(active.as_bool())
}

fn check(window: Hwnd) -> Result<(), Refusal> {
    let mut id = 0;
    // SAFETY: the process is current and id is writable.
    let session = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &raw mut id) }
        .ok()
        .map(|()| id);
    let protocol = session_info(id, WTSClientProtocolType, |buffer, bytes| {
        // SAFETY: WTSClientProtocolType supplies a USHORT on success.
        (bytes == win_size::<u16>()).then(|| unsafe { buffer.0.read_unaligned() })
    })
    .flatten();
    let unlocked = session_info(id, WTSSessionInfoEx, |buffer, bytes| {
        if bytes < win_size::<WTSINFOEXW>() {
            return None;
        }
        // SAFETY: WTSSessionInfoEx returned a complete structure; only read level 1.
        unsafe {
            let info = buffer.0.cast::<WTSINFOEXW>().read_unaligned();
            if info.Level != 1 {
                return None;
            }
            let state = info.Data.WTSInfoExLevel1;
            if state.SessionId != id || state.SessionState != WTSActive {
                return None;
            }
            match state.SessionFlags.cast_unsigned() {
                WTS_SESSIONSTATE_LOCK => Some(false),
                WTS_SESSIONSTATE_UNLOCK => Some(true),
                _ => None,
            }
        }
    })
    .flatten();
    Console {
        session,
        // SAFETY: no arguments or caller-owned resources.
        active: unsafe { WTSGetActiveConsoleSessionId() },
        protocol,
        unlocked,
        input_desktop: input_desktop().unwrap_or(false),
        own: Real.own_integrity(),
        target: Real.process(window).and_then(|process| process.integrity),
    }
    .check()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pause {
    Keyboard,
    Pointer,
    Unavailable,
}

enum Command {
    Check,
    Release,
    Resume,
    Echo(Input),
    Failed,
}

type Query = (Command, Sender<Result<(), Refusal>>);
const TIMEOUT: Duration = Duration::from_millis(250);

/// Start at the end of capture with the virtual keys registered for Control.
/// The callback must immediately discard pending work and grants without blocking.
pub struct Listener {
    id: u32,
    queries: Sender<Query>,
}

/// Only a fresh observation can issue work. A resume requires exclusive access to the listener.
pub struct Request<'a> {
    listener: &'a Listener,
}

impl Listener {
    /// Recheck the target and physical takeover on the thread dispatching the primitive.
    pub(crate) fn check_target(&self, window: Hwnd) -> Result<(), Refusal> {
        check(window)?;
        self.query(Command::Check)
    }
    /// Pass the registered virtual key and generic modifier codes (left Win for either Win key).
    pub fn start(
        toggle: u16,
        modifiers: Vec<u16>,
        on_pause: impl Fn() + Send + 'static,
    ) -> Result<Self, Refusal> {
        Self::start_notifying(toggle, modifiers, move |_| on_pause())
    }

    fn start_notifying(
        toggle: u16,
        modifiers: Vec<u16>,
        on_pause: impl Fn(Pause) + Send + 'static,
    ) -> Result<Self, Refusal> {
        let (ready, started) = mpsc::sync_channel(0);
        let (queries, incoming) = mpsc::channel();
        thread::Builder::new()
            .name("control-input".into())
            .spawn(move || {
                if listen(toggle, modifiers, &on_pause, &ready, &incoming).is_err() {
                    on_pause(Pause::Unavailable);
                }
            })
            .map_err(|_| Refusal::Listener)?;
        let id = started
            .recv_timeout(TIMEOUT)
            .map_err(|_| Refusal::Listener)?;
        Ok(Self { id, queries })
    }

    fn query(&self, command: Command) -> Result<(), Refusal> {
        let (reply, result) = mpsc::channel();
        self.queries
            .send((command, reply))
            .map_err(|_| Refusal::Listener)?;
        // SAFETY: this private thread message carries no pointers.
        unsafe { PostThreadMessageW(self.id, WM_APP, WPARAM(0), LPARAM(0)) }
            .map_err(|_| Refusal::Listener)?;
        result
            .recv_timeout(TIMEOUT)
            .map_err(|_| Refusal::Listener)?
    }

    /// Only call on an explicit toggle or overlay resume, after dropping interrupted work.
    pub fn resume<T>(
        &mut self,
        window: Hwnd,
        observe: impl FnOnce() -> Result<T, Refusal>,
    ) -> Result<(Request<'_>, T), Refusal> {
        self.query(Command::Resume)?;
        self.observe(window, observe)
    }

    /// Begin a request only after observing the target on the active desktop.
    pub fn observe<T>(
        &mut self,
        window: Hwnd,
        observe: impl FnOnce() -> Result<T, Refusal>,
    ) -> Result<(Request<'_>, T), Refusal> {
        let request = Request { listener: self };
        let observed = request.dispatch(window, observe)??;
        self.query(Command::Check)?;
        Ok((request, observed))
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        // SAFETY: the message has no payload and addresses only this pump.
        let _ = unsafe { PostThreadMessageW(self.id, WM_QUIT, WPARAM(0), LPARAM(0)) };
    }
}

impl Request<'_> {
    /// Run one non-input primitive after fresh console and listener checks.
    /// Never inject input from the closure. Use [`Self::key`] for keyboard transitions.
    pub fn dispatch<T>(&self, window: Hwnd, primitive: impl FnOnce() -> T) -> Result<T, Refusal> {
        check(window)?;
        self.run(primitive)
    }

    fn run<T>(&self, primitive: impl FnOnce() -> T) -> Result<T, Refusal> {
        self.listener.query(Command::Check)?;
        Ok(primitive())
    }

    /// Send one virtual-key transition with a single outstanding matching echo.
    pub fn key(&self, window: Hwnd, vk: u16, release: bool) -> Result<(), Refusal> {
        let event = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    dwFlags: if release {
                        KEYEVENTF_KEYUP
                    } else {
                        KEYBD_EVENT_FLAGS::default()
                    },
                    dwExtraInfo: TAG as usize,
                    ..Default::default()
                },
            },
        };
        check(window)?;
        self.listener
            .query(Command::Echo(Input::Key(generic_key(vk), release)))?;
        if let Err(reason) = key_target(window, Real.foreground()) {
            self.listener.query(Command::Failed)?;
            return Err(reason);
        }
        // SAFETY: a single initialized keyboard INPUT and the size of one element.
        if unsafe {
            SendInput(
                &[event],
                i32::try_from(size_of::<INPUT>()).map_err(|_| Refusal::Input)?,
            )
        } != 1
        {
            self.listener.query(Command::Failed)?;
            return Err(Refusal::Input);
        }
        Ok(())
    }
}

fn win_size<T>() -> u32 {
    u32::try_from(size_of::<T>()).unwrap_or_default()
}

fn devices(window: HWND) -> [RAWINPUTDEVICE; 2] {
    [2, 6].map(|usage| RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: usage,
        dwFlags: RIDEV_INPUTSINK,
        hwndTarget: window,
    })
}

fn registrations() -> Result<Vec<RAWINPUTDEVICE>, Refusal> {
    let mut list = [RAWINPUTDEVICE::default(); 16];
    let mut count = 16;
    // SAFETY: count matches the capacity of list and the returned number is bounds checked.
    let copied = unsafe {
        GetRegisteredRawInputDevices(
            Some(list.as_mut_ptr()),
            &raw mut count,
            win_size::<RAWINPUTDEVICE>(),
        )
    };
    list.get(..copied as usize)
        .map(<[_]>::to_vec)
        .ok_or(Refusal::Listener)
}

// Windows routes each device class to one window per process. Restore tao's targets on exit.
struct Sink {
    window: HWND,
    previous: Vec<RAWINPUTDEVICE>,
}

impl Sink {
    fn open() -> Result<Self, Refusal> {
        // SAFETY: built-in STATIC class, message-only parent, no application data. Thread exit destroys it.
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                None,
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .map_err(|_| Refusal::Listener)?;
        let previous = registrations()?;
        // SAFETY: both entries point to the current thread's live window.
        unsafe { RegisterRawInputDevices(&devices(window), win_size::<RAWINPUTDEVICE>()) }
            .map_err(|_| Refusal::Listener)?;
        Ok(Self { window, previous })
    }

    fn healthy(&self) -> Result<(), Refusal> {
        let current = registrations()?;
        if devices(self.window).iter().all(|d| current.contains(d)) {
            Ok(())
        } else {
            Err(Refusal::Listener)
        }
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        let Ok(current) = registrations() else {
            return;
        };
        for device in devices(self.window) {
            if current.contains(&device) {
                let restore = self
                    .previous
                    .iter()
                    .find(|old| {
                        old.usUsagePage == device.usUsagePage && old.usUsage == device.usUsage
                    })
                    .copied()
                    .unwrap_or(RAWINPUTDEVICE {
                        dwFlags: RIDEV_REMOVE,
                        hwndTarget: HWND::default(),
                        ..device
                    });
                // SAFETY: restore only registrations still owned here, with null targets for removal.
                let _ =
                    unsafe { RegisterRawInputDevices(&[restore], win_size::<RAWINPUTDEVICE>()) };
            }
        }
    }
}

fn listen(
    toggle: u16,
    modifiers: Vec<u16>,
    on_pause: &impl Fn(Pause),
    ready: &mpsc::SyncSender<u32>,
    incoming: &Receiver<Query>,
) -> Result<(), Refusal> {
    static OWNER: Mutex<()> = Mutex::new(());
    let _owner = OWNER.lock().map_err(|_| Refusal::Listener)?;
    let sink = Sink::open()?;
    let held = modifiers
        .iter()
        .copied()
        .chain([toggle])
        .filter(|vk| {
            // SAFETY: virtual key state is queried without pointers.
            unsafe {
                GetAsyncKeyState(i32::from(*vk)) < 0 || (*vk == 0x5b && GetAsyncKeyState(0x5c) < 0)
            }
        })
        .collect();
    let mut watch = Watch::new(toggle, modifiers, held);
    // SAFETY: the message queue exists after window creation.
    let id = unsafe { GetCurrentThreadId() };
    ready.send(id).map_err(|_| Refusal::Listener)?;
    let mut msg = MSG::default();
    loop {
        // SAFETY: msg is a writable MSG on this thread.
        match unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.0 {
            -1 => return Err(Refusal::Listener),
            0 => return Ok(()),
            _ => {}
        }
        if msg.message == WM_APP {
            // Posted messages have priority over input. Drain pending packets before replying.
            // SAFETY: msg is writable; restrict retrieval to this thread's Raw Input.
            while unsafe {
                PeekMessageW(
                    &raw mut msg,
                    Some(sink.window),
                    WM_INPUT,
                    WM_INPUT,
                    PM_REMOVE,
                )
            }
            .as_bool()
            {
                process(&msg, &mut watch, on_pause)?;
            }
            sink.healthy()?;
            let (command, reply) = incoming.try_recv().map_err(|_| Refusal::Listener)?;
            if matches!(command, Command::Resume) {
                watch.paused = false;
                watch.motion = (0, 0);
                watch.echoes.clear();
            }
            if matches!(command, Command::Failed) {
                watch.echoes.clear();
            }
            let result = if matches!(command, Command::Release) {
                watch.released()
            } else {
                watch.ready()
            };
            if let (Ok(()), Command::Echo(input)) = (result, command) {
                watch.expect_echo(input);
            }
            let _ = reply.send(result);
        } else {
            process(&msg, &mut watch, on_pause)?;
        }
    }
}

fn process(msg: &MSG, watch: &mut Watch, on_pause: &impl Fn(Pause)) -> Result<(), Refusal> {
    if msg.message == WM_INPUT {
        let mut raw = RAWINPUT::default();
        let mut size = win_size::<RAWINPUT>();
        // SAFETY: WM_INPUT supplies the packet handle; raw is aligned and size is its capacity.
        let copied = unsafe {
            GetRawInputData(
                HRAWINPUT(msg.lParam.0 as *mut _),
                RID_INPUT,
                Some((&raw mut raw).cast()),
                &raw mut size,
                win_size::<RAWINPUTHEADER>(),
            )
        };
        if copied == u32::MAX
            || copied != raw.header.dwSize
            || copied < win_size::<RAWINPUTHEADER>()
        {
            return Err(Refusal::Listener);
        }
        let was_paused = watch.paused;
        let source = match raw.header.dwType {
            kind if kind == RIM_TYPEKEYBOARD.0 => {
                // SAFETY: the packet type selects the keyboard union member.
                let key = unsafe { raw.data.keyboard };
                #[cfg(test)]
                if key.VKey == 0x87 {
                    tests::SAW_F24.store(true, std::sync::atomic::Ordering::Release);
                }
                let vk = generic_key(key.VKey);
                watch.receive(key.ExtraInformation, Input::Key(vk, key.Flags & 1 != 0));
                Pause::Keyboard
            }
            kind if kind == RIM_TYPEMOUSE.0 => {
                // SAFETY: the packet type selects the mouse and its packed button fields.
                let (mouse, buttons) =
                    unsafe { (raw.data.mouse, raw.data.mouse.Anonymous.Anonymous) };
                let flags = buttons.usButtonFlags;
                let data = if flags & 0xc00 != 0 {
                    buttons.usButtonData
                } else {
                    0
                };
                if mouse.usFlags.0 & MOUSE_MOVE_ABSOLUTE.0 != 0 {
                    watch.paused = true;
                } else {
                    watch.receive(
                        mouse.ulExtraInformation,
                        Input::Mouse(flags, data, mouse.lLastX, mouse.lLastY),
                    );
                }
                Pause::Pointer
            }
            _ => return Err(Refusal::Listener),
        };
        if watch.paused && !was_paused {
            on_pause(source);
        }
    }
    // SAFETY: forward the retrieved message to the owning window for default cleanup.
    unsafe { DispatchMessageW(msg) };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};
    pub(super) static SAW_F24: AtomicBool = AtomicBool::new(false);
    use std::process::Command as Process;

    #[test]
    fn another_process_interrupts_a_fed_request() -> Result<(), Box<dyn std::error::Error>> {
        const CHILD: &str = "THALVI_TEST_SEND_F24";
        if std::env::var_os(CHILD).is_some() {
            let events = [KEYBD_EVENT_FLAGS::default(), KEYEVENTF_KEYUP].map(|flags| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0x87),
                        dwFlags: flags,
                        ..Default::default()
                    },
                },
            });
            assert_eq!(
                // SAFETY: two initialized F24 transitions, with the size of one INPUT.
                unsafe { SendInput(&events, i32::try_from(size_of::<INPUT>())?) },
                2
            );
            return Ok(());
        }
        let (pause, paused) = mpsc::channel();
        let listener = Listener::start(0x43, vec![0x12], move || {
            let _ = pause.send(());
        })?;
        let request = Request {
            listener: &listener,
        };
        let mut steps = 0;
        request.run(|| steps += 1)?;
        let status = Process::new(std::env::current_exe()?)
            .args(["another_process_interrupts_a_fed_request", "--nocapture"])
            .env(CHILD, "1")
            .status()?;
        assert!(status.success());
        let result = paused.recv_timeout(Duration::from_secs(2));
        let next = request.run(|| steps += 1);
        let report = if result == Err(mpsc::RecvTimeoutError::Timeout)
            && next.is_ok()
            && !SAW_F24.load(Ordering::Acquire)
        {
            "Windows delivered no Raw Input pause for cross-process SendInput. Physical takeover remains unverified."
        } else {
            result?;
            assert_eq!(next, Err(Refusal::Paused));
            assert_eq!(steps, 1);
            "Cross-process SendInput paused the fed Control request before its second step."
        };
        eprintln!("{report}");
        if let Some(path) = std::env::var_os("GITHUB_STEP_SUMMARY") {
            writeln!(
                std::fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(path)?,
                "{report}"
            )?;
        }
        Ok(())
    }
}
