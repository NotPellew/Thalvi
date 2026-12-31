//! Tests for the Windows desktop host.

use super::keys::{VK_CONTROL, VK_RETURN, VK_TAB, VK_V, tap, virtual_key};
use super::*;
use crate::config::DesktopConfig;
use crate::delivery::Delivery;
use crate::host::{Modifier, References, Shortcut};
use crate::metrics::Recorder;
use std::collections::HashMap;
use std::sync::Mutex;

const MEDIUM: u32 = 0x2000;
const HIGH: u32 = 0x3000;
const NOTEPAD: Hwnd = 10;
const EDITOR: Hwnd = 20;
const OTHER: Hwnd = 30;
const SHELL: Hwnd = 40;

fn identity(pid: u32, executable: &str) -> Identity {
    Identity {
        pid,
        started: 1_000 + u64::from(pid),
        executable: executable.to_owned(),
    }
}

fn process(pid: u32, executable: &str, integrity: Option<u32>) -> Process {
    Process {
        identity: identity(pid, executable),
        integrity,
    }
}

#[derive(Default)]
pub(super) struct State {
    pub(super) foreground: Option<Hwnd>,
    /// When set, `foreground` reports `window` from this many reads on, so a poll can win focus.
    foreground_after: Option<(usize, Hwnd)>,
    foreground_reads: usize,
    processes: HashMap<Hwnd, Process>,
    stack: Vec<Hwnd>,
    minimized: Vec<Hwnd>,
    /// Window that `focus` brings to the front; `None` when Windows refuses.
    focus_grants: Option<Hwnd>,
    /// Durations of the foreground polls; the fake clock never actually waits.
    sleeps: Vec<Duration>,
    accepts: Option<usize>,
    /// How many events of a batch after the first Windows accepts; `accepts` when unset.
    later_accepts: Option<usize>,
    focused: Vec<Hwnd>,
    sent: Vec<Vec<KeyEvent>>,
    /// What the clipboard holds now, and its sequence number.
    clipboard: Vec<Clip>,
    sequence: u32,
    /// Every time Thalvi replaced the clipboard, dictations and restores alike.
    writes: Vec<Vec<Clip>>,
    clipboard_refuses: Option<ClipboardRefusal>,
    snapshot_refuses: Option<Unsnapshottable>,
    opened: Vec<String>,
    browser_open: bool,
    titles: HashMap<Hwnd, String>,
    classes: HashMap<Hwnd, String>,
    /// This window's pull request menu selects this item.
    menu: Option<(Hwnd, &'static str)>,
    /// Whether the hook takes the open list's keys.
    list_keys: bool,
}

pub(super) struct Fake(Mutex<State>);

impl Fake {
    pub(super) fn desktop() -> Self {
        Self(Mutex::new(State {
            foreground: Some(NOTEPAD),
            processes: HashMap::from([
                (NOTEPAD, process(1, "notepad.exe", Some(MEDIUM))),
                (EDITOR, process(2, "T3 Code.exe", Some(MEDIUM))),
                (OTHER, process(3, "T3 Code.exe", Some(MEDIUM))),
            ]),
            stack: vec![NOTEPAD, OTHER, EDITOR],
            browser_open: true,
            ..State::default()
        }))
    }

    pub(super) fn with(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.0.lock().unwrap());
    }

    fn read<T>(&self, read: impl FnOnce(&State) -> T) -> T {
        read(&self.0.lock().unwrap())
    }

    /// Another program puts `clips` on the clipboard.
    fn copied(&self, clips: Vec<Clip>) {
        self.with(|state| {
            state.clipboard = clips;
            state.sequence += 1;
        });
    }

    fn write(state: &mut State, clips: &[Clip]) -> Result<u32, ClipboardRefusal> {
        if let Some(refusal) = state.clipboard_refuses {
            return Err(refusal);
        }
        state.clipboard = clips.to_vec();
        state.writes.push(clips.to_vec());
        state.sequence += 1;
        Ok(state.sequence)
    }
}

/// The text of each clipboard write.
fn texts(state: &State) -> Vec<String> {
    state
        .writes
        .iter()
        .filter_map(|clips| text_of(clips))
        .collect()
}

fn text_of(clips: &[Clip]) -> Option<String> {
    clips
        .iter()
        .find_map(|clip| match (&clip.format, &clip.data) {
            (Format::Id(CF_UNICODETEXT), Data::Bytes(bytes)) => {
                let units: Vec<u16> = bytes
                    .chunks(2)
                    .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                    .collect();
                Some(String::from_utf16(units.strip_suffix(&[0]).unwrap()).unwrap())
            }
            _ => None,
        })
}

impl Win32 for Fake {
    fn foreground(&self) -> Option<Hwnd> {
        let mut state = self.0.lock().unwrap();
        state.foreground_reads += 1;
        match state.foreground_after {
            Some((count, window)) if state.foreground_reads >= count => Some(window),
            _ => state.foreground,
        }
    }
    fn title(&self, window: Hwnd) -> String {
        self.read(|state| state.titles.get(&window).cloned().unwrap_or_default())
    }
    fn class(&self, window: Hwnd) -> String {
        self.read(|state| state.classes.get(&window).cloned().unwrap_or_default())
    }
    fn process(&self, window: Hwnd) -> Option<Process> {
        self.read(|state| state.processes.get(&window).cloned())
    }
    fn app_windows(&self) -> Vec<Hwnd> {
        self.read(|state| state.stack.clone())
    }
    fn minimized(&self, window: Hwnd) -> bool {
        self.read(|state| state.minimized.contains(&window))
    }
    fn restore(&self, window: Hwnd) {
        self.with(|state| state.minimized.retain(|other| *other != window));
    }
    fn foreground_window(&self, window: Hwnd) {
        self.with(|state| {
            state.focused.push(window);
            if state.focus_grants == Some(window) {
                state.foreground = Some(window);
            }
        });
    }
    fn sleep(&self, duration: Duration) {
        self.with(|state| state.sleeps.push(duration));
    }
    fn own_integrity(&self) -> Option<u32> {
        Some(MEDIUM)
    }
    fn send_input(&self, events: &[KeyEvent]) -> usize {
        let mut state = self.0.lock().unwrap();
        let limit = if state.sent.is_empty() {
            state.accepts
        } else {
            state.later_accepts.or(state.accepts)
        };
        state.sent.push(events.to_vec());
        limit.map_or(events.len(), |n| n.min(events.len()))
    }
    fn clipboard_sequence(&self) -> u32 {
        self.read(|state| state.sequence)
    }
    fn snapshot_clipboard(&self) -> Result<Vec<Clip>, Unsnapshottable> {
        self.read(|state| match state.snapshot_refuses {
            Some(why) => Err(why),
            None => Ok(state.clipboard.clone()),
        })
    }
    fn set_clipboard(&self, clips: &[Clip]) -> Result<u32, ClipboardRefusal> {
        Self::write(&mut self.0.lock().unwrap(), clips)
    }
    fn restore_clipboard(&self, clips: &[Clip], written: u32) -> Result<bool, ClipboardRefusal> {
        let mut state = self.0.lock().unwrap();
        if state.sequence != written {
            return Ok(false);
        }
        Self::write(&mut state, clips).map(|_| true)
    }
    fn list_keys(&self, on: bool) {
        self.0.lock().unwrap().list_keys = on;
    }
    fn selected_in_list(&self, window: Hwnd, list: &str) -> Option<String> {
        let state = self.0.lock().unwrap();
        state
            .menu
            .filter(|&(menu, _)| menu == window && list == "Pull requests")
            .map(|(_, item)| item.to_owned())
    }
    fn open_url(&self, url: &str) -> bool {
        let mut state = self.0.lock().unwrap();
        if state.browser_open {
            state.opened.push(url.to_owned());
        }
        state.browser_open
    }
}

fn windows(fake: Fake) -> Windows<Fake> {
    Windows::new(fake).unwrap()
}

fn text(text: &str) -> PasteText {
    PasteText::new(text).unwrap()
}

fn ctrl_v() -> Vec<KeyEvent> {
    [
        vec![KeyEvent {
            key: VK_CONTROL,
            release: false,
        }],
        virtual_tap(VK_V).to_vec(),
        vec![KeyEvent {
            key: VK_CONTROL,
            release: true,
        }],
    ]
    .concat()
}

fn virtual_tap(code: u16) -> [KeyEvent; 2] {
    tap(code)
}

fn app(executables: &[&str], shortcut: Option<Shortcut>) -> App {
    App {
        classes: Vec::new(),
        executables: executables.iter().map(|name| (*name).to_owned()).collect(),
        shortcut,
        references: None,
    }
}

fn nothing_typed_text(error: HostError) -> String {
    match error {
        HostError::NothingTyped(notice) => notice,
        other => panic!("expected NothingTyped, got {other:?}"),
    }
}

#[test]
fn the_recent_app_skips_this_process_and_windows_with_no_process() {
    let desktop = windows(Fake::desktop());
    desktop.api.with(|state| {
        state.processes.insert(
            NOTEPAD,
            process(std::process::id(), "thalvi.exe", Some(MEDIUM)),
        );
        state.processes.remove(&OTHER);
        state.titles.insert(EDITOR, "main.rs".to_owned());
    });
    assert_eq!(
        desktop.recent_app(),
        Ok(Some(WindowApp::new("T3 Code.exe", "main.rs")))
    );
    desktop.api.with(|state| {
        state.processes.remove(&EDITOR);
    });
    assert_eq!(desktop.recent_app(), Ok(None));
    desktop.api.with(|state| state.stack.clear());
    assert_eq!(desktop.recent_app(), Ok(None));
}

#[test]
fn the_hook_takes_the_list_keys_only_while_the_list_is_open() {
    let desktop = windows(Fake::desktop());
    for on in [true, false] {
        assert_eq!(desktop.list_keys(on), Ok(()));
        assert_eq!(desktop.api.0.lock().unwrap().list_keys, on);
    }
}

#[test]
fn capture_binds_the_foreground_window_or_says_why_not() {
    let desktop = windows(Fake::desktop());
    desktop.api.with(|state| {
        state
            .titles
            .insert(NOTEPAD, "notes.txt - Notepad".to_owned());
    });
    let target = desktop.capture_target().unwrap();
    assert_eq!(target.window(), Some(NOTEPAD));
    assert_eq!(target.identity(), Some(&identity(1, "notepad.exe")));
    assert_eq!(target.to_string(), "notepad.exe");
    assert_eq!(
        desktop.writing_target(&target).unwrap(),
        WindowApp::new("notepad.exe", "notes.txt - Notepad")
    );

    desktop.api.with(|state| {
        state.titles.insert(NOTEPAD, "renamed.txt".to_owned());
    });
    assert_eq!(desktop.capture_target().unwrap(), target);
    assert_eq!(
        desktop.writing_target(&target).unwrap().title(),
        "notes.txt - Notepad"
    );

    desktop.api.with(|state| state.foreground = None);
    assert_eq!(
        nothing_typed_text(desktop.capture_target().unwrap_err()),
        "No window is in front, so Thalvi has nowhere to paste."
    );

    desktop.api.with(|state| state.foreground = Some(999));
    assert_eq!(
        nothing_typed_text(desktop.capture_target().unwrap_err()),
        "Thalvi could not tell which program the window in front belongs to."
    );
}

#[test]
fn tab_picks_a_pull_request_only_once_its_window_selects_it_in_front() {
    let tab = || vec![tap(VK_TAB).to_vec()];
    for (menu, front, locked, linked, sent) in [
        (NOTEPAD, NOTEPAD, false, Ok(Linking::Linked), tab()),
        (EDITOR, NOTEPAD, false, Ok(Linking::NotOffered), Vec::new()),
        (NOTEPAD, NOTEPAD, true, Ok(Linking::NotOffered), Vec::new()),
        (
            NOTEPAD,
            OTHER,
            false,
            Err(HostError::NothingTyped(
                "The window changed before Thalvi could link the pull request.".to_owned(),
            )),
            Vec::new(),
        ),
    ] {
        let desktop = windows(Fake::desktop());
        let target = desktop.capture_target().unwrap();
        desktop.api.with(|state| {
            state.menu = Some((menu, "Open #1114 title"));
            state.foreground = Some(front);
            state.focus_grants = Some(NOTEPAD);
        });
        let reference = Reference {
            kind: References::T3PullRequest,
            number: 1114,
        };
        assert_eq!(
            desktop.link_reference(&target, reference, &|| locked),
            linked
        );
        desktop.api.read(|state| assert_eq!(state.sent, sent));
    }
}

#[test]
fn the_console_and_windows_terminal_are_terminals() {
    for (class, terminal) in [
        ("ConsoleWindowClass", true),
        ("CASCADIA_HOSTING_WINDOW_CLASS", true),
        ("Notepad", false),
        ("", false),
    ] {
        let desktop = windows(Fake::desktop());
        desktop.api.with(|state| {
            state.classes.insert(NOTEPAD, class.to_owned());
        });
        let target = desktop.capture_target().unwrap();
        assert_eq!(desktop.is_terminal(&target), terminal, "{class:?}");
    }
}

#[test]
fn unreadable_own_permissions_make_the_desktop_unsupported() {
    struct Blind(Fake);
    impl Win32 for Blind {
        fn foreground(&self) -> Option<Hwnd> {
            self.0.foreground()
        }
        fn title(&self, window: Hwnd) -> String {
            self.0.title(window)
        }
        fn class(&self, window: Hwnd) -> String {
            self.0.class(window)
        }
        fn process(&self, window: Hwnd) -> Option<Process> {
            self.0.process(window)
        }
        fn app_windows(&self) -> Vec<Hwnd> {
            self.0.app_windows()
        }
        fn minimized(&self, window: Hwnd) -> bool {
            self.0.minimized(window)
        }
        fn restore(&self, window: Hwnd) {
            self.0.restore(window);
        }
        fn foreground_window(&self, window: Hwnd) {
            self.0.foreground_window(window);
        }
        fn sleep(&self, duration: Duration) {
            self.0.sleep(duration);
        }
        fn own_integrity(&self) -> Option<u32> {
            None
        }
        fn send_input(&self, events: &[KeyEvent]) -> usize {
            self.0.send_input(events)
        }
        fn clipboard_sequence(&self) -> u32 {
            self.0.clipboard_sequence()
        }
        fn snapshot_clipboard(&self) -> Result<Vec<Clip>, Unsnapshottable> {
            self.0.snapshot_clipboard()
        }
        fn set_clipboard(&self, clips: &[Clip]) -> Result<u32, ClipboardRefusal> {
            self.0.set_clipboard(clips)
        }
        fn restore_clipboard(
            &self,
            clips: &[Clip],
            written: u32,
        ) -> Result<bool, ClipboardRefusal> {
            self.0.restore_clipboard(clips, written)
        }
        fn open_url(&self, url: &str) -> bool {
            self.0.open_url(url)
        }
        fn list_keys(&self, on: bool) {
            self.0.list_keys(on);
        }
        fn selected_in_list(&self, window: Hwnd, list: &str) -> Option<String> {
            self.0.selected_in_list(window, list)
        }
    }
    assert!(matches!(
        Windows::new(Blind(Fake::desktop())),
        Err(HostError::Unsupported(_))
    ));
}

#[test]
fn audio_paste_never_refocuses_or_submits_the_draft() {
    for (window, reused, expected) in [
        (Some(EDITOR), false, AudioDelivery::PasteRequested),
        (Some(EDITOR), true, AudioDelivery::Copied),
        (Some(OTHER), false, AudioDelivery::Copied),
        (Some(NOTEPAD), false, AudioDelivery::Copied),
        (None, false, AudioDelivery::Copied),
    ] {
        let desktop = windows(Fake::desktop());
        let notepad = desktop.audio_target().unwrap();
        assert_eq!(notepad.and_then(|target| target.window()), Some(NOTEPAD));
        desktop.api.with(|state| state.foreground = Some(EDITOR));
        let bound = desktop.audio_target().unwrap().unwrap();
        desktop.api.with(|state| {
            state.foreground = window;
            if reused {
                state.processes.get_mut(&EDITOR).unwrap().identity.started += 1;
            }
        });
        assert_eq!(
            desktop.copy_audio(Path::new(r"C:\clip.wav"), Some(&bound)),
            Ok(expected)
        );
        desktop.api.read(|state| {
            assert_eq!(state.focused, Vec::<Hwnd>::new());
            if expected == AudioDelivery::PasteRequested {
                assert_eq!(state.sent, [ctrl_v()]);
            } else {
                assert_eq!(state.sent, Vec::<Vec<KeyEvent>>::new());
            }
        });
    }
}

#[test]
fn pasting_into_the_bound_foreground_sets_the_clipboard_with_crlf_and_sends_one_batch() {
    let return_key = virtual_tap(VK_RETURN).to_vec();
    for (words, enter, copied, events) in [
        (
            "aé👋\nline",
            true,
            Some("aé👋\r\nline"),
            [ctrl_v(), return_key.clone()].concat(),
        ),
        ("hi", false, Some("hi"), ctrl_v()),
        ("", true, None, return_key),
        ("", false, None, Vec::new()),
    ] {
        let desktop = windows(Fake::desktop());
        let target = desktop.capture_target().unwrap();

        desktop.deliver(&target, &text(words), enter).unwrap();

        let sent = desktop.api.read(|state| state.sent.clone());
        let expected = if events.is_empty() {
            vec![]
        } else {
            vec![events]
        };
        assert_eq!(sent, expected, "{words:?} enter={enter}");
        assert_eq!(
            desktop.api.read(texts),
            copied.map(str::to_owned).into_iter().collect::<Vec<_>>(),
            "{words:?}"
        );
        assert!(desktop.api.read(|state| state.focused.is_empty()));
    }
}

#[test]
fn a_changed_foreground_gets_one_focus_attempt_and_pastes_only_if_it_works() {
    for (grants, pasted) in [(Some(NOTEPAD), true), (None, false)] {
        let desktop = windows(Fake::desktop());
        let target = desktop.capture_target().unwrap();
        desktop.api.with(|state| {
            state.foreground = Some(EDITOR);
            state.focus_grants = grants;
        });

        let result = desktop.deliver(&target, &text("hi"), false);

        assert_eq!(desktop.api.read(|state| state.focused.clone()), [NOTEPAD]);
        assert_eq!(
            desktop.api.read(|state| state.sent.len()),
            usize::from(pasted)
        );
        assert_eq!(desktop.api.read(texts), ["hi"]);
        if pasted {
            result.unwrap();
        } else {
            assert_eq!(
                nothing_typed_text(result.unwrap_err()),
                "The window changed. Nothing was pasted."
            );
        }
    }
}

fn shell_in_front(state: &mut State, class: &str) {
    state.foreground = Some(SHELL);
    state
        .processes
        .insert(SHELL, process(4, "explorer.exe", Some(MEDIUM)));
    state.classes.insert(SHELL, class.to_owned());
}

#[test]
fn only_explorer_owned_shell_classes_are_skipped_at_wake() {
    for (class, owner, expected) in [
        ("Progman", "explorer.exe", "notepad.exe"),
        ("WorkerW", "explorer.exe", "notepad.exe"),
        ("Shell_TrayWnd", "explorer.exe", "notepad.exe"),
        ("Shell_SecondaryTrayWnd", "explorer.exe", "notepad.exe"),
        (
            "TopLevelWindowForOverflowXamlIsland",
            "explorer.exe",
            "notepad.exe",
        ),
        ("Shell_TrayWnd", "calc.exe", "calc.exe"),
        ("CabinetWClass", "explorer.exe", "explorer.exe"),
    ] {
        let desktop = windows(Fake::desktop());
        desktop.api.with(|state| {
            state.foreground = Some(OTHER);
            state
                .processes
                .insert(OTHER, process(5, owner, Some(MEDIUM)));
            state.classes.insert(OTHER, class.to_owned());
        });

        let bound = desktop.capture_target().unwrap();
        assert_eq!(
            desktop.writing_target(&bound).unwrap().app(),
            expected,
            "{class} owned by {owner}"
        );
    }
}

#[test]
fn a_shell_in_front_with_no_other_window_leaves_nothing_to_write_to() {
    let desktop = windows(Fake::desktop());
    desktop.api.with(|state| {
        shell_in_front(state, "Shell_TrayWnd");
        state.stack = vec![SHELL];
    });

    let bound = desktop.capture_target().unwrap();

    assert!(
        desktop.writing_target(&bound).is_err(),
        "no real window should be bound when only the shell is there"
    );
}

#[test]
fn a_shell_in_front_at_delivery_pastes_only_when_the_bound_window_comes_back() {
    for (grants_after, pasted) in [(Some(4), true), (None, false)] {
        let desktop = windows(Fake::desktop());
        let target = desktop.capture_target().unwrap();
        desktop.api.with(|state| {
            shell_in_front(state, "Shell_TrayWnd");
            state.foreground_after = grants_after.map(|count| (count, NOTEPAD));
        });

        let result = desktop.deliver(&target, &text("hi"), false);

        assert!(result.is_ok(), "{result:?}");
        let sent = desktop.api.read(|state| state.sent.clone());
        assert_eq!(!sent.is_empty(), pasted, "{grants_after:?}");
        assert_eq!(desktop.api.read(texts), ["hi"]);
        let sleeps = desktop.api.read(|state| state.sleeps.clone());
        let expected = if pasted { 2 } else { SHELL_POLLS };
        assert_eq!(sleeps, vec![SHELL_POLL; expected], "{grants_after:?}");
        let restored = desktop.restore_clipboard().unwrap();
        assert_eq!(
            matches!(restored, Restored::Back { .. }),
            pasted,
            "only a paste gives the clipboard back: {restored:?}"
        );
    }
}

#[tokio::test]
async fn a_shell_in_front_says_the_text_was_copied_instead_of_delivered() {
    let desktop = windows(Fake::desktop());
    desktop
        .api
        .with(|state| shell_in_front(state, "Shell_TrayWnd"));
    let delivery = Delivery::new(desktop);
    let recorder = Recorder::disabled();
    let config = DesktopConfig::from_json_str("{}").unwrap();

    let bound = delivery.bind(&recorder).await;
    let finished = delivery
        .finish(
            &crate::engine::CaptureOutcome::Accepted(crate::capture::CaptureRequest {
                route: crate::capture::CaptureRoute::Paste,
                text: "hi".to_owned(),
            }),
            &bound,
            &config,
            &recorder,
        )
        .await
        .unwrap();

    assert_eq!(
        finished.notice,
        "Copied — the desktop was in front. Press Ctrl+V to paste."
    );
    assert!(finished.delivered, "the copy is still a delivery");
}

#[tokio::test]
async fn shell_metrics_name_the_class_and_never_a_window_title() {
    let root = std::env::temp_dir().join(format!("thalvi-shell-metrics-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let recorder = Recorder::in_dir(
        crate::metrics::RecordKinds {
            metrics: true,
            text: false,
            audio: false,
        },
        &root,
    )
    .unwrap();
    let desktop = windows(Fake::desktop());
    desktop.api.with(|state| {
        state.titles.insert(NOTEPAD, "private title".to_owned());
        shell_in_front(state, "Shell_TrayWnd");
    });
    let delivery = Delivery::new(desktop);
    let config = DesktopConfig::from_json_str("{}").unwrap();

    let bound = delivery.bind(&recorder).await;
    delivery
        .finish(
            &crate::engine::CaptureOutcome::Accepted(crate::capture::CaptureRequest {
                route: crate::capture::CaptureRoute::Paste,
                text: "hi".to_owned(),
            }),
            &bound,
            &config,
            &recorder,
        )
        .await;
    recorder.finish().await;

    let written = std::fs::read_to_string(root.join("metrics.jsonl")).unwrap();
    let _ = std::fs::remove_dir_all(&root);
    assert!(written.contains("Shell_TrayWnd"), "{written}");
    assert!(!written.contains("private title"), "{written}");
}

#[test]
fn a_closed_window_or_reused_handle_or_reused_pid_never_matches() {
    let reused = [
        ("closed", None),
        (
            "handle reused by another program",
            Some(process(7, "calc.exe", Some(MEDIUM))),
        ),
        (
            "same pid started later",
            Some(Process {
                identity: Identity {
                    started: 5_000,
                    ..identity(1, "notepad.exe")
                },
                integrity: Some(MEDIUM),
            }),
        ),
    ];
    for (case, now) in reused {
        let desktop = windows(Fake::desktop());
        let target = desktop.capture_target().unwrap();
        desktop.api.with(|state| {
            match now {
                Some(process) => state.processes.insert(NOTEPAD, process),
                None => state.processes.remove(&NOTEPAD),
            };
        });

        let notice = nothing_typed_text(desktop.deliver(&target, &text("hi"), true).unwrap_err());

        assert_eq!(notice, "The window closed. Nothing was pasted.", "{case}");
        assert_eq!(desktop.api.read(texts), ["hi"]);
        assert!(
            desktop
                .api
                .read(|state| state.sent.is_empty() && state.focused.is_empty()),
            "{case}"
        );
    }
}

#[test]
fn a_target_with_more_permissions_than_thalvi_is_refused_before_any_input() {
    for (integrity, allowed) in [
        (Some(MEDIUM), true),
        (Some(0x1000), true),
        (Some(HIGH), false),
        (None, false),
    ] {
        let desktop = windows(Fake::desktop());
        desktop.api.with(|state| {
            state.processes.get_mut(&NOTEPAD).unwrap().integrity = integrity;
            state.foreground = Some(EDITOR);
            state.focus_grants = Some(NOTEPAD);
        });
        let target = Target::Window {
            window: NOTEPAD,
            identity: identity(1, "notepad.exe"),
            title: String::new(),
            terminal: false,
        };

        let result = desktop.deliver(&target, &text("hi"), false);

        assert_eq!(result.is_ok(), allowed, "{integrity:?}");
        if !allowed {
            assert!(
                nothing_typed_text(result.unwrap_err()).contains("administrator"),
                "{integrity:?}"
            );
            assert!(
                desktop
                    .api
                    .read(|state| state.sent.is_empty() && state.focused.is_empty())
            );
        }
    }
}

#[test]
fn a_paste_that_windows_cut_short_is_reported_once_and_releases_the_keys_it_pressed() {
    let key_up = |key| KeyEvent { key, release: true };
    // The batch is Ctrl down, V down, V up, Ctrl up, Return down, Return up.
    for (accepted, released) in [
        (1, vec![key_up(VK_CONTROL)]),
        (2, vec![key_up(VK_V), key_up(VK_CONTROL)]),
        (3, vec![key_up(VK_CONTROL)]),
        (4, vec![]),
        (5, vec![key_up(VK_RETURN)]),
    ] {
        let desktop = windows(Fake::desktop());
        let target = desktop.capture_target().unwrap();
        desktop.api.with(|state| state.accepts = Some(accepted));

        let error = desktop.deliver(&target, &text("hello"), true).unwrap_err();

        assert!(
            matches!(&error, HostError::MaybePartial(notice) if notice == MAYBE_PASTED),
            "{accepted}: {error:?}"
        );
        let sent = desktop.api.read(|state| state.sent.clone());
        assert_eq!(
            sent.len(),
            1 + usize::from(!released.is_empty()),
            "{accepted}"
        );
        assert_eq!(
            sent.get(1).cloned().unwrap_or_default(),
            released,
            "{accepted}"
        );
    }

    // Windows refusing the key-ups too is told, since Ctrl would stay down.
    let desktop = windows(Fake::desktop());
    let target = desktop.capture_target().unwrap();
    desktop.api.with(|state| {
        state.accepts = Some(2);
        state.later_accepts = Some(1);
    });
    let error = desktop.deliver(&target, &text("hello"), true).unwrap_err();
    assert!(
        matches!(&error, HostError::MaybePartial(notice) if notice.starts_with(MAYBE_PASTED) && notice.contains("still be held down")),
        "{error:?}"
    );
    assert_eq!(desktop.api.read(|state| state.sent.len()), 2);

    let desktop = windows(Fake::desktop());
    let target = desktop.capture_target().unwrap();
    desktop.api.with(|state| state.accepts = Some(0));
    let error = desktop.deliver(&target, &text("hello"), true).unwrap_err();
    assert!(matches!(error, HostError::NothingTyped(_)), "{error:?}");
    assert_eq!(desktop.api.read(|state| state.sent.len()), 1);
}

#[test]
fn switching_to_an_app_takes_its_most_recent_window_and_presses_the_shortcut() {
    for (case, minimized, chosen) in [
        ("none minimized", vec![], OTHER),
        ("only window minimized", vec![OTHER], OTHER),
        ("open before minimized", vec![OTHER], EDITOR),
    ] {
        let desktop = windows(Fake::desktop());
        desktop.api.with(|state| {
            state.focus_grants = Some(chosen);
            state.minimized = minimized;
            if case == "only window minimized" {
                state.stack.retain(|window| *window != EDITOR);
            }
        });
        let shortcut = Shortcut {
            modifiers: vec![Modifier::Ctrl, Modifier::Shift],
            key: "k".to_owned(),
        };

        let target = desktop
            .focus_app(&app(&["t3 code.EXE"], Some(shortcut)))
            .unwrap();

        desktop.api.read(|state| {
            assert_eq!(state.focused, [chosen], "{case}");
            assert!(!state.minimized.contains(&chosen), "{case}");
        });
        assert_eq!(target.window(), Some(chosen), "{case}");
        let pid = if chosen == OTHER { 3 } else { 2 };
        assert_eq!(
            target.identity(),
            Some(&identity(pid, "T3 Code.exe")),
            "{case}"
        );
        let expected: Vec<KeyEvent> = [
            tap(0x11)[0],
            tap(0x10)[0],
            virtual_tap(0x4B)[0],
            virtual_tap(0x4B)[1],
            tap(0x10)[1],
            tap(0x11)[1],
        ]
        .to_vec();
        assert_eq!(
            desktop.api.read(|state| state.sent.clone()),
            [expected],
            "{case}"
        );
    }
}

#[test]
fn switching_to_an_app_that_is_already_in_front_presses_only_the_shortcut() {
    let desktop = windows(Fake::desktop());
    let shortcut = Shortcut {
        modifiers: Vec::new(),
        key: "Return".to_owned(),
    };

    desktop
        .focus_app(&app(&["notepad.exe"], Some(shortcut)))
        .unwrap();

    assert!(desktop.api.read(|state| state.focused.is_empty()));
    assert_eq!(
        desktop.api.read(|state| state.sent.clone()),
        [virtual_tap(VK_RETURN).to_vec()]
    );
}

#[test]
fn switching_fails_in_plain_words_presses_nothing_or_reports_a_cut_short_shortcut() {
    enum Failure {
        Said(&'static str),
        MaybePartial,
    }
    let shortcut = || {
        Some(Shortcut {
            modifiers: Vec::new(),
            key: "k".to_owned(),
        })
    };
    let cases = [
        (
            "no executables",
            app(&[], None),
            None,
            Failure::Said("no Windows program name"),
        ),
        (
            "not running",
            app(&["slack.exe"], shortcut()),
            None,
            Failure::Said("not open"),
        ),
        (
            "unknown key",
            app(
                &["T3 Code.exe"],
                Some(Shortcut {
                    modifiers: Vec::new(),
                    key: "Hyper_L".to_owned(),
                }),
            ),
            None,
            Failure::Said("no key called Hyper_L"),
        ),
        (
            "focus refused",
            app(&["T3 Code.exe"], shortcut()),
            None,
            Failure::Said("did not let Thalvi switch"),
        ),
        (
            "elevated app",
            app(&["T3 Code.exe"], shortcut()),
            Some(HIGH),
            Failure::Said("administrator"),
        ),
        (
            "shortcut cut short",
            app(
                &["notepad.exe"],
                Some(Shortcut {
                    modifiers: vec![Modifier::Alt],
                    key: "F4".to_owned(),
                }),
            ),
            None,
            Failure::MaybePartial,
        ),
    ];
    for (case, app, integrity, expected) in cases {
        let desktop = windows(Fake::desktop());
        if let Some(level) = integrity {
            desktop.api.with(|state| {
                for window in [EDITOR, OTHER] {
                    state.processes.get_mut(&window).unwrap().integrity = Some(level);
                }
            });
        }
        if matches!(expected, Failure::MaybePartial) {
            desktop.api.with(|state| state.accepts = Some(1));
        }

        let error = desktop.focus_app(&app).unwrap_err();

        match (error, expected) {
            (
                HostError::Unsupported(notice) | HostError::NothingTyped(notice),
                Failure::Said(expected),
            ) => {
                assert!(notice.contains(expected), "{case}: {notice}");
                assert!(desktop.api.read(|state| state.sent.is_empty()), "{case}");
                if case != "focus refused" {
                    assert!(desktop.api.read(|state| state.focused.is_empty()), "{case}");
                }
            }
            (HostError::MaybePartial(_), Failure::MaybePartial) => {}
            (error, _) => panic!("{case}: {error:?}"),
        }
    }
}

#[test]
fn key_names_map_to_virtual_keys() {
    for (name, code) in [
        ("k", Some(0x4B)),
        ("K", Some(0x4B)),
        ("7", Some(0x37)),
        ("F1", Some(0x70)),
        ("f24", Some(0x87)),
        ("F25", None),
        ("F0", None),
        ("Return", Some(0x0D)),
        ("tab", Some(0x09)),
        ("Escape", Some(0x1B)),
        ("space", Some(0x20)),
        ("BackSpace", Some(0x08)),
        ("Hyper_L", None),
    ] {
        assert_eq!(virtual_key(name), code, "{name}");
    }
}

#[test]
fn the_clipboard_and_the_browser_report_what_windows_refused() {
    let desktop = windows(Fake::desktop());
    let url = WebUrl::parse("https://github.com/NotPellew/Thalvi").unwrap();

    desktop.copy("kept", CopyKind::Requested).unwrap();
    desktop.open_url(&url).unwrap();
    desktop
        .open_folder(Path::new(r"C:\Users\me\thalvi"))
        .unwrap();
    assert_eq!(desktop.api.read(texts), ["kept"]);
    assert_eq!(
        desktop.api.read(|state| state.opened.clone()),
        ["https://github.com/NotPellew/Thalvi", r"C:\Users\me\thalvi"]
    );

    let recording = Path::new(r"C:\Temp\clip.wav");
    desktop.copy_audio(recording, None).unwrap();
    desktop.api.read(|state| {
        assert_eq!(state.sent, Vec::<Vec<KeyEvent>>::new());
        assert_eq!(state.focused, Vec::<Hwnd>::new());
        assert_eq!(text_of(&state.clipboard), None);
    });

    for (refusal, reason) in [
        (ClipboardRefusal::Busy, "another program is holding it"),
        (ClipboardRefusal::NotEmptied, "it could not be emptied"),
        (
            ClipboardRefusal::Unmarked,
            "it would not keep the copy out of clipboard history and cloud sync",
        ),
        (ClipboardRefusal::Refused, "it would not take the copy"),
    ] {
        desktop
            .api
            .with(|state| state.clipboard_refuses = Some(refusal));
        let notice = format!("Windows would not let Thalvi use the clipboard: {reason}.");
        assert_eq!(
            nothing_typed_text(desktop.copy("lost", CopyKind::Requested).unwrap_err()),
            notice
        );
        assert_eq!(
            nothing_typed_text(desktop.copy_audio(recording, None).unwrap_err()),
            notice
        );
        let target = desktop.capture_target().unwrap();
        assert_eq!(
            nothing_typed_text(desktop.deliver(&target, &text("lost"), true).unwrap_err()),
            notice
        );
        assert!(desktop.api.read(|state| state.sent.is_empty()));
    }
    desktop.api.with(|state| state.browser_open = false);
    assert_eq!(
        nothing_typed_text(desktop.open_url(&url).unwrap_err()),
        "Windows could not open the web address."
    );
    assert_eq!(
        nothing_typed_text(desktop.open_folder(Path::new("x")).unwrap_err()),
        "Windows could not open the folder."
    );
}

fn html() -> Clip {
    Clip {
        format: Format::Id(0xC0F0),
        data: Data::Bytes(b"<b>mine</b>".to_vec()),
    }
}

fn plain(text: &str) -> Clip {
    dictation(text).pop().unwrap()
}

fn marked(clips: &[Clip]) -> Vec<&'static str> {
    clips
        .iter()
        .filter_map(|clip| match clip.format {
            Format::Mark(name) => Some(name),
            Format::Id(_) => None,
        })
        .collect()
}

#[test]
fn formats_windows_makes_from_another_are_skipped_and_handles_refuse_the_snapshot() {
    const HTML: u32 = 0xC0F0;
    for (format, listed, copied) in [
        (
            CF_UNICODETEXT,
            &[CF_UNICODETEXT, CF_TEXT][..],
            CopiedAs::Bytes,
        ),
        (CF_TEXT, &[CF_UNICODETEXT, CF_TEXT], CopiedAs::Synthesized),
        (
            CF_OEMTEXT,
            &[CF_UNICODETEXT, CF_OEMTEXT],
            CopiedAs::Synthesized,
        ),
        (CF_TEXT, &[CF_TEXT], CopiedAs::Bytes),
        (HTML, &[HTML], CopiedAs::Bytes),
        (15, &[15], CopiedAs::Bytes),
        (CF_DIB, &[CF_DIB, CF_BITMAP], CopiedAs::Bytes),
        (CF_DIBV5, &[CF_DIBV5, CF_BITMAP], CopiedAs::Bytes),
        (CF_BITMAP, &[CF_DIB, CF_BITMAP], CopiedAs::Synthesized),
        (CF_BITMAP, &[CF_DIBV5, CF_BITMAP], CopiedAs::Synthesized),
        (CF_PALETTE, &[CF_DIB, CF_PALETTE], CopiedAs::Synthesized),
        (CF_BITMAP, &[CF_BITMAP], CopiedAs::Handle),
        (
            CF_ENHMETAFILE,
            &[CF_ENHMETAFILE],
            CopiedAs::EnhancedMetafile,
        ),
        (
            CF_METAFILEPICT,
            &[CF_ENHMETAFILE, CF_METAFILEPICT],
            CopiedAs::Synthesized,
        ),
        (CF_METAFILEPICT, &[CF_METAFILEPICT], CopiedAs::Handle),
        (0x80, &[0x80], CopiedAs::Handle),
        (0x8E, &[0x8E], CopiedAs::Handle),
        (0x200, &[0x200], CopiedAs::Handle),
        (0x3FF, &[0x3FF], CopiedAs::Handle),
    ] {
        assert_eq!(
            copied_as(format, listed),
            copied,
            "{format:#x} in {listed:?}"
        );
    }
}

#[test]
fn a_paste_gives_the_clipboard_back_unmarked_unless_something_newer_was_copied() {
    #[derive(Debug)]
    enum Case {
        Mine,
        Empty,
        CantCopy,
        CopiedOver,
        PastedAgain,
        FailedPaste,
    }
    let mine = vec![html(), plain("mine")];
    let back = |clips: &[Clip]| Restored::Back {
        formats: clips.len(),
        bytes: clips.iter().map(|clip| clip.data.len()).sum(),
        skipped_formats: 0,
        snapshot: Duration::ZERO,
    };
    let kept = Restored::Kept {
        why: "handle",
        snapshot: Duration::ZERO,
    };
    for (case, expected, after) in [
        (Case::Mine, back(&mine), mine.clone()),
        (Case::Empty, back(&[]), Vec::new()),
        (Case::CantCopy, kept, dictation("hi")),
        (Case::CopiedOver, Restored::Newer, vec![plain("newer")]),
        (Case::PastedAgain, back(&mine), mine.clone()),
        (Case::FailedPaste, Restored::Nothing, dictation("again")),
    ] {
        let desktop = windows(Fake::desktop());
        desktop.api.with(|state| {
            state.clipboard = mine.clone();
            match case {
                Case::Empty => state.clipboard.clear(),
                Case::CantCopy => {
                    state.snapshot_refuses = Some(Unsnapshottable::Handle(CF_BITMAP));
                }
                _ => {}
            }
        });
        let target = desktop.capture_target().unwrap();
        assert_eq!(
            desktop.deliver(&target, &text("hi"), false),
            Ok(Delivered::InWindow)
        );
        match case {
            Case::CopiedOver => desktop.api.copied(vec![plain("newer")]),
            Case::PastedAgain => {
                desktop.deliver(&target, &text("again"), true).unwrap();
            }
            Case::FailedPaste => {
                desktop.api.with(|state| state.foreground = Some(EDITOR));
                desktop.deliver(&target, &text("again"), false).unwrap_err();
            }
            Case::Mine | Case::Empty | Case::CantCopy => {}
        }

        let untimed = match desktop.restore_clipboard().unwrap() {
            Restored::Back {
                formats,
                bytes,
                skipped_formats,
                ..
            } => Restored::Back {
                formats,
                bytes,
                skipped_formats,
                snapshot: Duration::ZERO,
            },
            Restored::Kept { why, .. } => Restored::Kept {
                why,
                snapshot: Duration::ZERO,
            },
            other => other,
        };

        assert_eq!(untimed, expected, "{case:?}");
        assert_eq!(
            desktop.api.read(|state| state.clipboard.clone()),
            after,
            "{case:?}"
        );
        let writes = desktop.api.read(|state| state.writes.clone());
        assert_eq!(
            marked(&writes[0]),
            clipboard::MARKS,
            "{case:?}: the dictation is marked"
        );
        if matches!(expected, Restored::Back { .. }) {
            assert!(
                marked(writes.last().unwrap()).is_empty(),
                "{case:?}: the restore is not"
            );
        }
        assert_eq!(
            desktop.restore_clipboard(),
            Ok(Restored::Nothing),
            "{case:?}: a paste is put back once"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_paste_restores_the_clipboard_after_500_ms_but_never_over_a_newer_copy() {
    use crate::capture::{CaptureRequest, CaptureRoute};
    use crate::config::DesktopConfig;
    use crate::delivery::Delivery;
    use crate::engine::CaptureOutcome;
    use crate::metrics::Recorder;

    let mine = vec![html(), plain("mine")];
    for (copied_meanwhile, after) in [(false, mine.clone()), (true, vec![plain("newer")])] {
        let delivery = Delivery::new(windows(Fake::desktop()));
        let fake = &delivery.host().api;
        fake.with(|state| state.clipboard = mine.clone());
        let recorder = Recorder::disabled();
        let config = DesktopConfig::from_json_str("{}").unwrap();
        let bound = delivery.bind(&recorder).await;
        let paste = CaptureOutcome::Accepted(CaptureRequest {
            route: CaptureRoute::Paste,
            text: "hi".to_owned(),
        });
        assert!(
            delivery
                .finish(&paste, &bound, &config, &recorder)
                .await
                .unwrap()
                .delivered
        );

        tokio::time::advance(Duration::from_millis(200)).await;
        if copied_meanwhile {
            fake.copied(vec![plain("newer")]);
        }
        tokio::time::advance(Duration::from_millis(299)).await;
        assert_eq!(
            fake.read(|state| state.writes.len()),
            1,
            "not before 500 ms"
        );
        assert!(delivery.restored().await);

        assert_eq!(fake.read(|state| state.clipboard.clone()), after);
        assert_eq!(
            fake.read(|state| state.writes.len()),
            1 + usize::from(!copied_meanwhile)
        );
    }
}

#[test]
fn the_real_process_lookup_reads_this_test_process() {
    let me = win32::process_by_pid(std::process::id()).unwrap();
    let exe = std::env::current_exe().unwrap();
    assert_eq!(
        me.identity.executable,
        exe.file_name().unwrap().to_string_lossy()
    );
    assert!(me.identity.started > 0);
    assert_eq!(me.integrity, Real.own_integrity());
    assert!(me.integrity.is_some());
}
