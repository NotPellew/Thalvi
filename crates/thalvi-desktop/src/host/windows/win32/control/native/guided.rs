//! Interactive, local-only Control check against a counter in Thalvi's own window.

use std::error::Error;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_NOREPEAT, RegisterHotKey, VK_C, VK_ESCAPE, VK_MENU,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, IsWindow,
    MB_ICONINFORMATION, MB_OK, MSG, MessageBoxW, SetTimer, SetWindowTextW, WINDOW_EX_STYLE,
    WM_CLOSE, WM_HOTKEY, WM_KEYDOWN, WM_TIMER, WS_CAPTION, WS_CHILD, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{HSTRING, w};

use super::{Command, Listener, Pause, Refusal, Request, check};
use crate::host::{Desktop, HostError};
use crate::private;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

struct Report {
    path: PathBuf,
    text: String,
}

impl Report {
    fn record(&mut self, line: &str) -> Result<()> {
        self.text.push_str(line);
        self.text.push('\n');
        private::write_atomically(&self.path, self.text.as_bytes())?;
        Ok(())
    }
}

impl Desktop {
    /// Run the interactive console and takeover check without starting dictation.
    pub fn control_check() -> std::result::Result<(), HostError> {
        run_check().map_err(HostError::Unsupported)
    }
}

fn run_check() -> std::result::Result<(), String> {
    let dir = dirs::data_local_dir()
        .ok_or("Windows could not find the local data folder.")?
        .join("thalvi");
    private::create_dir(&dir).map_err(|e| format!("Cannot create the report folder: {e}"))?;
    let mut report = Report {
        path: dir.join("control-check.txt"),
        text: format!(
            "Thalvi {} | Control check | {}\n",
            env!("CARGO_PKG_VERSION"),
            jiff::Timestamp::now()
        ),
    };
    let path = report.path.display().to_string();
    let result = run(&mut report);
    let status = match &result {
        Ok(()) => "PASS  All four checks completed.".to_owned(),
        Err(reason) => format!("STOPPED  {reason}"),
    };
    report
        .record(&status)
        .map_err(|e| format!("{status}\nCould not save {path}: {e}"))?;
    if result.is_err() {
        return Err(format!("{status}\nResults: {path}"));
    }
    let summary = HSTRING::from(format!("All four checks passed.\n\nResults: {path}"));
    // SAFETY: both strings live through the modal call. The test window has closed.
    unsafe {
        MessageBoxW(
            None,
            &summary,
            w!("Thalvi Control check"),
            MB_OK | MB_ICONINFORMATION,
        );
    }
    Ok(())
}

struct Panel {
    window: HWND,
    label: HWND,
}

impl Panel {
    fn open() -> Result<Self> {
        // SAFETY: built-in window classes, no caller data. The parent owns the label and timer.
        unsafe {
            let window = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!("Thalvi Control check"),
                WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                620,
                220,
                None,
                None,
                None,
                None,
            )?;
            let label = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                None,
                WS_CHILD | WS_VISIBLE,
                20,
                20,
                565,
                145,
                Some(window),
                None,
                None,
                None,
            )?;
            let panel = Self { window, label };
            RegisterHotKey(Some(window), 1, MOD_ALT | MOD_NOREPEAT, u32::from(VK_C.0))
                .map_err(|_| "Alt+C is in use. Close the other shortcut owner and try again.")?;
            if SetTimer(Some(window), 1, 150, None) == 0 {
                return Err("Windows could not start the check timer.".into());
            }
            Ok(panel)
        }
    }

    fn show(&self, message: &str) -> Result<()> {
        let text = HSTRING::from(format!(
            "{message}\r\n\r\nEsc stops the check. Progress is saved after every step."
        ));
        // SAFETY: the label belongs to this window and the text lives through the call.
        unsafe { SetWindowTextW(self.label, &text) }?;
        Ok(())
    }

    fn wait(&self, deadline: Instant, want_toggle: bool) -> Result<()> {
        let mut msg = MSG::default();
        while Instant::now() < deadline {
            // SAFETY: this thread owns the window and retrieves into an initialized MSG.
            if unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.0 <= 0 {
                return Err("The Windows message loop ended.".into());
            }
            match msg.message {
                WM_HOTKEY if want_toggle => return Ok(()),
                WM_HOTKEY | WM_CLOSE => return Err("Cancelled.".into()),
                WM_KEYDOWN if msg.wParam.0 == usize::from(VK_ESCAPE.0) => {
                    return Err("Cancelled.".into());
                }
                WM_TIMER if !want_toggle => return Ok(()),
                _ => {
                    // SAFETY: dispatch the retrieved message. A system close can destroy the panel.
                    unsafe {
                        DispatchMessageW(&raw const msg);
                        if !IsWindow(Some(self.window)).as_bool() {
                            return Err("Cancelled.".into());
                        }
                    }
                }
            }
        }
        Err("Time ran out. Start the check again.".into())
    }

    fn observe(&self) -> std::result::Result<(), Refusal> {
        // SAFETY: the foreground handle is borrowed only for this comparison.
        if unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() } == self.window
        {
            Ok(())
        } else {
            Err(Refusal::Focus)
        }
    }

    fn toggle(&self, message: &str) -> Result<()> {
        self.show(message)?;
        self.wait(Instant::now() + Duration::from_secs(90), true)
    }

    fn release(&self, listener: &Listener) -> Result<()> {
        self.show("Release Alt+C and keep the mouse still.")?;
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            self.wait(deadline, false)?;
            match listener.query(Command::Release) {
                Err(Refusal::Shortcut) => {}
                Ok(()) => return Ok(()),
                Err(reason) => return Err(reason.into()),
            }
        }
    }

    fn takeover(
        &self,
        request: &Request<'_>,
        events: &Receiver<Pause>,
        expected: Pause,
        prompt: &str,
    ) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut count = 0;
        loop {
            match request.dispatch(self.window.0 as isize, || count += 1) {
                Ok(()) => self.show(&format!("{prompt}\r\n\r\nCounter: {count}"))?,
                Err(Refusal::Paused) if count > 0 && events.try_recv()? == expected => {
                    return Ok(());
                }
                Err(Refusal::Paused) => {
                    return Err("Unexpected input. Follow the prompts and try again.".into());
                }
                Err(reason) => return Err(reason.into()),
            }
            self.wait(deadline, false)?;
        }
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        // SAFETY: the window was created by this thread. DestroyWindow accepts a closed handle.
        let _ = unsafe { DestroyWindow(self.window) };
    }
}

fn run(report: &mut Report) -> Result<()> {
    report.record("START  Waiting for Alt+C. An unfinished run is not a pass.")?;
    let panel = Panel::open()?;
    let window = panel.window.0 as isize;
    panel.toggle(
        "1 of 4   Tap Alt+C to start a simulated capture.\r\nNo microphone, typing or app actions.",
    )?;
    panel.toggle("Hold Alt+C until asked to release it. Keep the mouse still.")?;
    let (send, events) = mpsc::channel();
    let mut listener = Listener::start_notifying(VK_C.0, vec![VK_MENU.0], move |source| {
        let _ = send.send(source);
    })?;
    match listener.query(Command::Check) {
        Err(Refusal::Shortcut) => {}
        Ok(()) => {
            return Err("Alt+C was released too soon. Hold it until the release prompt.".into());
        }
        Err(reason) => return Err(reason.into()),
    }
    panel.release(&listener)?;
    let (request, ()) = listener.observe(window, || panel.observe())?;
    report.record("PASS  Toggle released without takeover.")?;
    panel.takeover(
        &request,
        &events,
        Pause::Pointer,
        "2 of 4   Move the mouse to pause the counter.",
    )?;
    report.record("PASS  Mouse paused the counter.")?;
    panel.toggle("3 of 4   Stop moving the mouse. Hold Alt+C to resume.")?;
    panel.release(&listener)?;
    let (request, ()) = listener.resume(window, || panel.observe())?;
    panel.takeover(
        &request,
        &events,
        Pause::Keyboard,
        "3 of 4   Tap Space to pause the counter.",
    )?;
    report.record("PASS  Keyboard paused the counter after resume.")?;
    drop(listener);
    panel.show("4 of 4   Press Win+L. Leave Windows locked for three seconds, then unlock.")?;
    let deadline = Instant::now() + Duration::from_secs(180);
    let mut locked = false;
    loop {
        panel.wait(deadline, false)?;
        match check(window) {
            Err(Refusal::Locked) if !locked => {
                report.record("LOCKED  Control refused dispatch. Waiting for unlock.")?;
                locked = true;
            }
            Ok(()) if locked => {
                return report
                    .record("PASS  Windows unlocked after refusing Control while locked.");
            }
            Ok(()) | Err(Refusal::Locked | Refusal::Desktop | Refusal::Session) => {}
            Err(reason) => return Err(reason.into()),
        }
    }
}
