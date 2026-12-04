//! The text-field draft on Hyprland: one capture's `zwp_input_method_v2` on a Wayland connection
//! of its own, so the live words show in the focused field as preedit and commit into it.

use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use rustix::pipe::{PipeFlags, pipe_with};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_manager_v2 as mgr, zwp_input_method_v2 as im,
};

use super::Window;
use crate::host::{DraftState, FieldDraft, HostError, InputCall};

/// How long a preedit, clear or commit waits to be flushed to the field.
const FLUSH_TIME: Duration = Duration::from_millis(250);

/// How long the draft waits for the input method to activate before giving up on the field.
const ACTIVATE_TIME: Duration = Duration::from_secs(2);

/// The problem Settings shows while another input method holds the seat.
const BUSY: &str = "Another input method is running, so words show in the overlay.";
/// The problem Settings shows when the compositor offers no input-method protocol.
const NO_PROTOCOL: &str =
    "This compositor offers no input-method protocol, so words show in the overlay.";
/// The problem Settings shows when the desktop's connection could not be made.
const FAILED: &str =
    "Thalvi could not reach the desktop's input method, so words show in the overlay.";

/// One request to the connection thread.
enum Command {
    /// Shows `text` as the field's preedit; only the latest of several queued shows is sent.
    Show(String),
    /// Clears the preedit and answers when it has been flushed.
    Clear(Sender<Result<(), HostError>>),
    /// Commits `text` into the field and answers with its outcome and result.
    Commit {
        text: String,
        reply: Sender<(&'static str, Result<(), HostError>)>,
    },
    /// Clears the preedit, destroys the input method and ends the thread.
    Stop,
}

/// The draft's published state, shared between the handle and the connection thread.
#[derive(Default)]
struct Flags {
    /// The last preedit was sent while the input method was active.
    showing: AtomicBool,
    /// The field has turned out not to take this capture's words.
    unavailable: AtomicBool,
    /// The field showed this capture's words as preedit and then lost focus, so it may already
    /// hold them as plain text.
    maybe_in_field: AtomicBool,
}

/// The draft handle: the thread's command channel, the pipe that wakes it, and its flags.
struct Draft {
    commands: Mutex<Sender<Command>>,
    wake: OwnedFd,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
    flags: Arc<Flags>,
    calls: Arc<Mutex<Vec<InputCall>>>,
}

/// Opens one capture's draft in `target`'s text field: a thread with its own Wayland connection
/// takes the input-method seat, shows preedits and commits. `problem` and `calls` are the host's.
pub fn draft(
    target: &Window,
    problem: &Arc<Mutex<Option<String>>>,
    calls: Arc<Mutex<Vec<InputCall>>>,
    focused: impl Fn(&Window) -> bool + Send + 'static,
) -> Arc<dyn FieldDraft> {
    let (commands, asked) = mpsc::channel();
    let Ok((woken, wake)) = pipe_with(PipeFlags::NONBLOCK | PipeFlags::CLOEXEC) else {
        record(&calls, "field_draft", "failed", Duration::ZERO);
        *problem.lock().unwrap_or_else(PoisonError::into_inner) = Some(FAILED.to_owned());
        return Arc::new(Unreachable { calls });
    };
    let flags = Arc::new(Flags::default());
    let worker = std::thread::Builder::new()
        .name("thalvi-input-method".to_owned())
        .spawn({
            let flags = Arc::clone(&flags);
            let target = target.clone();
            let problem = Arc::clone(problem);
            let calls = Arc::clone(&calls);
            move || {
                work(&target, &problem, &calls, &focused, &asked, &woken, &flags);
            }
        });
    if let Ok(worker) = worker {
        Arc::new(Draft {
            commands: Mutex::new(commands),
            wake,
            worker: Mutex::new(Some(worker)),
            flags,
            calls,
        })
    } else {
        record(&calls, "field_draft", "failed", Duration::ZERO);
        *problem.lock().unwrap_or_else(PoisonError::into_inner) = Some(FAILED.to_owned());
        Arc::new(Unreachable { calls })
    }
}

impl Draft {
    fn send(&self, command: Command) {
        if let Ok(commands) = self.commands.lock() {
            let _ = commands.send(command);
        }
        let _ = rustix::io::write(&self.wake, &[0]);
    }
}

impl FieldDraft for Draft {
    fn show(&self, text: &str) {
        self.send(Command::Show(text.to_owned()));
    }

    fn state(&self) -> DraftState {
        if self.flags.maybe_in_field.load(Ordering::SeqCst) {
            DraftState::MaybeInField
        } else if self.flags.unavailable.load(Ordering::SeqCst) {
            DraftState::Unavailable
        } else if self.flags.showing.load(Ordering::SeqCst) {
            DraftState::Showing
        } else {
            DraftState::Opening
        }
    }

    fn clear(&self) -> Result<(), HostError> {
        let (reply, answer) = mpsc::channel();
        self.send(Command::Clear(reply));
        answer
            .recv_timeout(FLUSH_TIME)
            .unwrap_or(Err(HostError::MaybePartial(
                "The field draft did not answer. Check the window before trying again.".to_owned(),
            )))
    }

    fn commit(&self, text: &str) -> Result<(), HostError> {
        let started = Instant::now();
        let (reply, answer) = mpsc::channel();
        self.send(Command::Commit {
            text: text.to_owned(),
            reply,
        });
        let (outcome, result) = answer.recv_timeout(FLUSH_TIME).unwrap_or((
            "failed",
            Err(HostError::MaybePartial(
                "The field draft did not answer. Check the window before trying again.".to_owned(),
            )),
        ));
        record(&self.calls, "field_commit", outcome, started.elapsed());
        result
    }
}

impl Drop for Draft {
    fn drop(&mut self) {
        if let Ok(commands) = self.commands.lock() {
            let _ = commands.send(Command::Stop);
        }
        let _ = rustix::io::write(&self.wake, &[0]);
        // The thread clears the preedit, destroys the input method and ends on its own; joining
        // here would block the caller.
        let _ = self.worker.lock().ok().and_then(|mut worker| worker.take());
    }
}

/// A draft whose thread could not start: the field cannot take the words, and nothing commits.
struct Unreachable {
    calls: Arc<Mutex<Vec<InputCall>>>,
}

impl FieldDraft for Unreachable {
    fn show(&self, _text: &str) {}

    fn state(&self) -> DraftState {
        DraftState::Unavailable
    }

    fn clear(&self) -> Result<(), HostError> {
        Ok(())
    }

    fn commit(&self, _text: &str) -> Result<(), HostError> {
        record(&self.calls, "field_commit", "not_active", Duration::ZERO);
        Err(HostError::NothingTyped(
            "The input method is not active. Nothing was typed.".to_owned(),
        ))
    }
}

/// Records one host call's outcome and latency, never text.
fn record(
    calls: &Arc<Mutex<Vec<InputCall>>>,
    name: &'static str,
    outcome: &'static str,
    latency: Duration,
) {
    calls
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(InputCall {
            name,
            outcome,
            latency,
        });
}

/// The connection thread's state.
struct State {
    seat: Option<WlSeat>,
    manager: Option<mgr::ZwpInputMethodManagerV2>,
    input: Option<im::ZwpInputMethodV2>,
    /// The activation the events so far describe.
    activation: Activation,
    /// The serial of the last `done`, which `commit` carries.
    serial: u32,
    /// The last `wl_display.sync` sent, and the last one the compositor answered.
    sync_sent: u32,
    synced: u32,
    /// The latest words asked for while the input method was not active, shown once it is.
    pending: Option<String>,
    /// A preedit was sent to the field while the input method was active.
    sent_preedit: bool,
    /// The connection and the input-method seat.
    link: Link,
    flags: Arc<Flags>,
}

/// The input method's activation: off, armed by an `activate` awaiting its `done`, or on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Activation {
    Off,
    Pending,
    On,
}

/// The Wayland connection and the input-method seat: open, held by another input method, or gone.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Link {
    Open,
    Busy,
    Lost,
}

impl State {
    fn new(globals: &wayland_client::globals::GlobalList, handle: &QueueHandle<Self>) -> Self {
        Self {
            seat: globals.bind::<WlSeat, Self, ()>(handle, 1..=7, ()).ok(),
            manager: globals
                .bind::<mgr::ZwpInputMethodManagerV2, Self, ()>(handle, 1..=1, ())
                .ok(),
            input: None,
            activation: Activation::Off,
            serial: 0,
            sync_sent: 0,
            synced: 0,
            pending: None,
            sent_preedit: false,
            link: Link::Open,
            flags: Arc::new(Flags::default()),
        }
    }

    /// The field has turned out not to take this capture's words: the overlay shows them for
    /// the rest of the capture.
    fn refuse(&mut self) {
        self.pending = None;
        // Deactivation and connection loss do not say whether the client kept its preedit.
        if self.sent_preedit {
            self.flags.maybe_in_field.store(true, Ordering::SeqCst);
        }
        self.flags.unavailable.store(true, Ordering::SeqCst);
    }

    /// The desktop's connection is gone, so the field cannot take the words.
    fn lose(&mut self) {
        self.link = Link::Lost;
        self.refuse();
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlCallback, u32> for State {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        sent: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.synced = state.synced.max(*sent);
        }
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: wl_seat::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<mgr::ZwpInputMethodManagerV2, ()> for State {
    fn event(
        _: &mut Self,
        _: &mgr::ZwpInputMethodManagerV2,
        _: mgr::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<im::ZwpInputMethodV2, ()> for State {
    fn event(
        state: &mut Self,
        _: &im::ZwpInputMethodV2,
        event: im::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            im::Event::Activate => {
                if state.activation == Activation::On && state.sent_preedit {
                    state.refuse();
                }
                state.activation = Activation::Pending;
            }
            im::Event::Deactivate => {
                if state.activation == Activation::On {
                    // Focus left the field: this capture falls back to the overlay for good.
                    state.refuse();
                }
                state.activation = Activation::Off;
                state.flags.showing.store(false, Ordering::SeqCst);
            }
            im::Event::Done => {
                state.serial += 1;
                if state.activation == Activation::Pending {
                    state.activation = Activation::On;
                }
                if state.activation != Activation::On {
                    state.flags.showing.store(false, Ordering::SeqCst);
                }
            }
            im::Event::Unavailable => {
                state.link = Link::Busy;
                state.activation = Activation::Off;
                state.flags.showing.store(false, Ordering::SeqCst);
                state.refuse();
            }
            _ => {}
        }
    }
}

/// Serves one capture's draft until stopped or disconnected.
fn work(
    target: &Window,
    problem: &Arc<Mutex<Option<String>>>,
    calls: &Arc<Mutex<Vec<InputCall>>>,
    focused: &dyn Fn(&Window) -> bool,
    commands: &Receiver<Command>,
    woken: &OwnedFd,
    flags: &Arc<Flags>,
) {
    let started = Instant::now();
    let Ok(conn) = Connection::connect_to_env() else {
        record(calls, "field_draft", "failed", started.elapsed());
        *problem.lock().unwrap_or_else(PoisonError::into_inner) = Some(FAILED.to_owned());
        flags.unavailable.store(true, Ordering::SeqCst);
        return;
    };
    let Ok((globals, mut queue)) = registry_queue_init::<State>(&conn) else {
        record(calls, "field_draft", "failed", started.elapsed());
        *problem.lock().unwrap_or_else(PoisonError::into_inner) = Some(FAILED.to_owned());
        flags.unavailable.store(true, Ordering::SeqCst);
        return;
    };
    let mut state = State::new(&globals, &queue.handle());
    state.flags = Arc::clone(flags);
    if queue.roundtrip(&mut state).is_err() {
        state.lose();
    }
    let (Some(seat), Some(manager)) = (state.seat.clone(), state.manager.clone()) else {
        record(calls, "field_draft", "no_protocol", started.elapsed());
        *problem.lock().unwrap_or_else(PoisonError::into_inner) = Some(NO_PROTOCOL.to_owned());
        state.refuse();
        return;
    };
    let input = manager.get_input_method(&seat, &queue.handle(), ());
    state.input = Some(input.clone());

    // Until the input method activates, no field has focus or the seat is taken; after that the
    // draft serves commands as they come.
    let deadline = Instant::now() + ACTIVATE_TIME;
    let mut opened: Option<(&'static str, Option<&'static str>)> = None;
    let mut backlog: std::collections::VecDeque<Command> = std::collections::VecDeque::new();
    loop {
        let wait = opened
            .is_none()
            .then(|| deadline.saturating_duration_since(Instant::now()));
        match next(
            &conn,
            &mut queue,
            &mut state,
            commands,
            woken,
            wait,
            &mut backlog,
        ) {
            Next::Closed => break,
            Next::Events => {}
            Next::Command(Command::Stop) => {
                stop(&conn, &mut queue, &mut state, &input);
                return;
            }
            Next::Command(command) => {
                handle(&conn, &mut queue, &mut state, target, focused, command);
            }
        }
        if state.link == Link::Lost {
            break;
        }
        if opened.is_none() {
            if state.link == Link::Busy {
                opened = Some(("busy", Some(BUSY)));
            } else if state.activation == Activation::On {
                opened = Some(("active", None));
                *problem.lock().unwrap_or_else(PoisonError::into_inner) = None;
                if let Some(text) = state.pending.take() {
                    handle(
                        &conn,
                        &mut queue,
                        &mut state,
                        target,
                        focused,
                        Command::Show(text),
                    );
                }
            } else if Instant::now() >= deadline {
                opened = Some(("no_field", None));
                state.refuse();
            }
            if let Some((outcome, problem_text)) = opened {
                record(calls, "field_draft", outcome, started.elapsed());
                if let Some(text) = problem_text {
                    *problem.lock().unwrap_or_else(PoisonError::into_inner) = Some(text.to_owned());
                }
            }
        }
    }
    if state.link == Link::Lost && opened.is_none() {
        record(calls, "field_draft", "failed", started.elapsed());
        *problem.lock().unwrap_or_else(PoisonError::into_inner) = Some(FAILED.to_owned());
    }
}

/// What woke the connection thread.
enum Next {
    /// A command to run.
    Command(Command),
    /// While the draft opens (`wait` given): the desktop's events were read, or `wait` passed.
    Events,
    /// The handle is gone.
    Closed,
}

/// Waits for either a command or the desktop, and returns the next command without handling it.
/// Shows queued together are coalesced into the latest one; anything queued behind them waits in
/// `backlog`. With `wait`, it also returns after reading events or once `wait` has passed, so the
/// caller sees the input method activate or the field never come.
fn next(
    conn: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    commands: &Receiver<Command>,
    woken: &OwnedFd,
    wait: Option<Duration>,
    backlog: &mut std::collections::VecDeque<Command>,
) -> Next {
    loop {
        if let Some(command) = backlog.pop_front() {
            return Next::Command(command);
        }
        // A wake byte only says that commands may be queued; more than one can be waiting, so the
        // channel is checked every turn rather than drained once.
        match commands.try_recv() {
            Ok(Command::Show(first)) => {
                let mut text = first;
                loop {
                    match commands.try_recv() {
                        Ok(Command::Show(next)) => text = next,
                        Ok(other) => {
                            backlog.push_back(other);
                            break;
                        }
                        Err(_) => break,
                    }
                }
                return Next::Command(Command::Show(text));
            }
            Ok(command) => return Next::Command(command),
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => return Next::Closed,
        }
        if conn.flush().is_err() {
            state.lose();
            return Next::Events;
        }
        let Some(guard) = conn.prepare_read() else {
            if queue.dispatch_pending(state).is_err() {
                state.lose();
                return Next::Events;
            }
            if wait.is_some() {
                return Next::Events;
            }
            continue;
        };
        let ready = {
            let connection = guard.connection_fd();
            let mut fds = [
                PollFd::new(woken, PollFlags::IN),
                PollFd::new(&connection, PollFlags::IN),
            ];
            match poll(&mut fds, wait.map(timeout).as_ref()) {
                Ok(0) | Err(_) => None,
                Ok(_) => Some((
                    fds[0].revents().contains(PollFlags::IN),
                    fds[1]
                        .revents()
                        .intersects(PollFlags::IN | PollFlags::HUP | PollFlags::ERR),
                )),
            }
        };
        match ready {
            Some((true, _)) => {
                drop(guard);
                drain(woken);
            }
            Some((false, true)) => {
                if guard.read().is_err() || queue.dispatch_pending(state).is_err() {
                    state.lose();
                    return Next::Events;
                }
                if wait.is_some() {
                    return Next::Events;
                }
            }
            Some((false, false)) => drop(guard),
            None => {
                drop(guard);
                if wait.is_some() {
                    return Next::Events;
                }
            }
        }
    }
}

fn drain(woken: &OwnedFd) {
    let mut bytes = [0u8; 64];
    while matches!(rustix::io::read(woken, &mut bytes), Ok(read) if read > 0) {}
}

/// Runs one command.
fn handle(
    conn: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    target: &Window,
    focused: &dyn Fn(&Window) -> bool,
    command: Command,
) {
    match command {
        Command::Show(text) if !state.flags.unavailable.load(Ordering::SeqCst) => {
            // `next` already coalesced the shows queued together, so only this text is sent.
            if state.activation == Activation::On
                && state.link != Link::Lost
                && let Some(input) = state.input.clone()
            {
                let end = i32::try_from(text.len()).unwrap_or(i32::MAX);
                if !text.is_empty() {
                    state.sent_preedit = true;
                }
                input.set_preedit_string(text, end, end);
                input.commit(state.serial);
                flush_through(conn, queue, state, FLUSH_TIME);
                state.flags.showing.store(
                    state.link == Link::Open && state.activation == Activation::On,
                    Ordering::SeqCst,
                );
            } else {
                state.pending = Some(text);
            }
        }
        Command::Clear(reply) => {
            if state.sent_preedit
                && !state.flags.unavailable.load(Ordering::SeqCst)
                && !focused(target)
            {
                state.refuse();
            }
            let result = if state.link == Link::Lost {
                Err(HostError::MaybePartial(
                    "The desktop's connection was lost. Check the window before trying again."
                        .to_owned(),
                ))
            } else {
                clear_if_active(conn, queue, state);
                Ok(())
            };
            let _ = reply.send(result);
        }
        Command::Commit { text, reply } => {
            let (outcome, result) = if state.link == Link::Lost {
                (
                    "failed",
                    Err(HostError::MaybePartial(
                        "The desktop's connection was lost. Check the window before trying again."
                            .to_owned(),
                    )),
                )
            } else if state.activation != Activation::On
                || state.flags.unavailable.load(Ordering::SeqCst)
            {
                (
                    "not_active",
                    Err(HostError::NothingTyped(
                        "The input method is not active. Nothing was typed.".to_owned(),
                    )),
                )
            } else if !focused(target) {
                state.refuse();
                (
                    "refused",
                    Err(HostError::NothingTyped(
                        "The window changed. Nothing was typed.".to_owned(),
                    )),
                )
            } else {
                let input = state.input.clone();
                match input {
                    Some(input) => {
                        input.commit_string(text);
                        input.commit(state.serial);
                        flush_through(conn, queue, state, FLUSH_TIME);
                        state.flags.showing.store(false, Ordering::SeqCst);
                        if state.link == Link::Lost {
                            (
                                "failed",
                                Err(HostError::MaybePartial(
                                    "The desktop's connection was lost. Check the window before trying again."
                                        .to_owned(),
                                )),
                            )
                        } else {
                            ("ok", Ok(()))
                        }
                    }
                    None => (
                        "not_active",
                        Err(HostError::NothingTyped(
                            "The input method is not active. Nothing was typed.".to_owned(),
                        )),
                    ),
                }
            };
            let _ = reply.send((outcome, result));
        }
        Command::Stop | Command::Show(_) => {}
    }
}

/// Sends an empty preedit and waits for it to be flushed, which clears the field.
fn clear_preedit(conn: &Connection, queue: &mut EventQueue<State>, state: &mut State) {
    if let Some(input) = state.input.clone() {
        input.set_preedit_string(String::new(), 0, 0);
        input.commit(state.serial);
        flush_through(conn, queue, state, FLUSH_TIME);
    }
    state.flags.showing.store(false, Ordering::SeqCst);
}

/// Clears only while the original activation can still take requests.
fn clear_if_active(conn: &Connection, queue: &mut EventQueue<State>, state: &mut State) {
    if state.activation == Activation::On
        && state.link == Link::Open
        && !state.flags.unavailable.load(Ordering::SeqCst)
    {
        clear_preedit(conn, queue, state);
    }
}

/// Clears the preedit, destroys the input method and ends.
fn stop(
    conn: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    input: &im::ZwpInputMethodV2,
) {
    clear_if_active(conn, queue, state);
    input.destroy();
    let _ = conn.flush();
}

/// Waits, bounded by `wait`, until the compositor has handled every request sent so far. The
/// field's own `done` is no answer: Chrome and kitty send none after a commit.
fn flush_through(
    conn: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    wait: Duration,
) {
    state.sync_sent = state.sync_sent.wrapping_add(1);
    let sent = state.sync_sent;
    conn.display().sync(&queue.handle(), sent);
    let deadline = Instant::now() + wait;
    while state.synced < sent && state.link != Link::Lost {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        if conn.flush().is_err() {
            state.lose();
            return;
        }
        let Some(guard) = conn.prepare_read() else {
            if queue.dispatch_pending(state).is_err() {
                state.lose();
            }
            continue;
        };
        let connection = guard.connection_fd();
        let mut fds = [PollFd::new(&connection, PollFlags::IN)];
        match poll(
            &mut fds,
            Some(&timeout(left.min(Duration::from_millis(50)))),
        ) {
            Ok(0) | Err(Errno::INTR) => {
                drop(guard);
            }
            Ok(_) => {
                if fds[0]
                    .revents()
                    .intersects(PollFlags::IN | PollFlags::HUP | PollFlags::ERR)
                {
                    if guard.read().is_err() || queue.dispatch_pending(state).is_err() {
                        state.lose();
                    }
                } else {
                    drop(guard);
                }
            }
            Err(_) => {
                drop(guard);
                state.lose();
            }
        }
    }
}

/// The poll timeout for `left`, at least a millisecond.
fn timeout(left: Duration) -> Timespec {
    let millis = left.as_millis().clamp(1, 2_147_483_647);
    let nanos = i64::try_from(millis)
        .unwrap_or(i64::MAX)
        .saturating_mul(1_000_000);
    Timespec {
        tv_sec: nanos / 1_000_000_000,
        tv_nsec: nanos % 1_000_000_000,
    }
}
