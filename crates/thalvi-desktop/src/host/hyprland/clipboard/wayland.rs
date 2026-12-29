//! The selection through ext-data-control-v1, or wlr-data-control-unstable-v1 where a desktop
//! lacks it, on one connection of its own.

use std::os::fd::{AsFd, OwnedFd};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use rustix::pipe::{PipeFlags, pipe, pipe_with};
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, event_created_child};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_device_v1::{
    self, ExtDataControlDeviceV1,
};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_manager_v1::ExtDataControlManagerV1;
use wayland_protocols::ext::data_control::v1::client::ext_data_control_offer_v1::{
    self, ExtDataControlOfferV1,
};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_source_v1::{
    self, ExtDataControlSourceV1,
};
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_device_v1::{
    self, ZwlrDataControlDeviceV1,
};
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1;
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_offer_v1::{
    self, ZwlrDataControlOfferV1,
};
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_source_v1::{
    self, ZwlrDataControlSourceV1,
};

use super::{Format, Offer, Raw, Set, Why};

/// How long a command may wait for the connection thread before it is given up.
const ASK_TIME: Duration = Duration::from_secs(2);

/// How long a program that pastes may take no bytes before it is given up on. What it got by then
/// looks complete to it, so a slow or late one is waited for.
const STALL_TIME: Duration = Duration::from_secs(10);

/// How much is read from a transfer at once.
const CHUNK: usize = 8192;

/// The selection of the Wayland session Thalvi runs in: the connection is made on first use, and
/// kept for the life of the program so a dictation stays pastable.
pub struct Wayland {
    desk: OnceLock<Result<Desk, Why>>,
}

impl Wayland {
    #[must_use]
    pub fn new() -> Self {
        Self {
            desk: OnceLock::new(),
        }
    }

    fn desk(&self) -> Result<&Desk, Why> {
        self.desk
            .get_or_init(Desk::start)
            .as_ref()
            .map_err(|why| *why)
    }
}

impl Raw for Wayland {
    fn look(&self) -> Result<(), Why> {
        self.desk()?.ask(Command::Look, ASK_TIME)?
    }

    fn offered(&self) -> Result<Vec<String>, Why> {
        match self.desk()?.ask(Command::Offered, ASK_TIME)? {
            Ok(mimes) => Ok(mimes),
            Err(why) => Err(why),
        }
    }

    fn read(&self, mime: &str, limit: usize, deadline: Instant) -> Result<Vec<u8>, Why> {
        let wait = deadline.saturating_duration_since(Instant::now()) + ASK_TIME;
        let command = |reply| Command::Read {
            mime: mime.to_owned(),
            limit,
            deadline,
            reply,
        };
        match self.desk()?.ask(command, wait)? {
            Ok(bytes) => Ok(bytes),
            Err(why) => Err(why),
        }
    }

    fn set(&self, gate: Option<&Offer>, formats: Vec<Format>) -> Result<Set, Why> {
        let command = |reply| Command::Set {
            gate: gate.cloned(),
            formats,
            reply,
        };
        self.desk()?.ask(command, ASK_TIME).and_then(|set| set)
    }

    fn current(&self, offer: &Offer) -> bool {
        let Ok(desk) = self.desk() else {
            return false;
        };
        desk.ask(
            |reply| Command::Current {
                offer: offer.clone(),
                reply,
            },
            ASK_TIME,
        )
        .is_ok_and(|current| current)
    }
}

/// One request to the connection thread.
enum Command {
    /// Learns the selection through a device made for the purpose.
    Look(Sender<Result<(), Why>>),
    /// The MIME types the selection offered when it was last looked at.
    Offered(Sender<Result<Vec<String>, Why>>),
    /// One format's bytes.
    Read {
        mime: String,
        limit: usize,
        deadline: Instant,
        reply: Sender<Result<Vec<u8>, Why>>,
    },
    /// A new selection, unless `gate` is no longer the selection.
    Set {
        gate: Option<Offer>,
        formats: Vec<Format>,
        reply: Sender<Result<Set, Why>>,
    },
    /// Whether `offer` is the selection still.
    Current {
        offer: Offer,
        reply: Sender<bool>,
    },
    Stop,
}

/// The connection thread and the pipe that wakes it.
struct Desk {
    commands: Mutex<Sender<Command>>,
    wake: OwnedFd,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Desk {
    fn start() -> Result<Self, Why> {
        let conn = Connection::connect_to_env().map_err(|_| Why::Unreadable)?;
        let (globals, mut queue) =
            registry_queue_init::<State>(&conn).map_err(|_| Why::Unreadable)?;
        let handle = queue.handle();
        let mut state = State::new(&globals, &handle)?;
        queue.roundtrip(&mut state).map_err(|_| Why::Unreadable)?;
        if let Some(why) = state.lost {
            return Err(why);
        }
        let (commands, asked) = mpsc::channel();
        let (woken, wake) =
            pipe_with(PipeFlags::NONBLOCK | PipeFlags::CLOEXEC).map_err(|_| Why::Busy)?;
        let worker = std::thread::Builder::new()
            .name("thalvi-clipboard".to_owned())
            .spawn(move || work(&conn, queue, state, &asked, &woken))
            .map_err(|_| Why::Busy)?;
        Ok(Self {
            commands: Mutex::new(commands),
            wake,
            worker: Mutex::new(Some(worker)),
        })
    }

    /// Sends one command and waits for its answer; the pipe wakes the thread from its poll.
    fn ask<T>(&self, command: impl FnOnce(Sender<T>) -> Command, wait: Duration) -> Result<T, Why> {
        let (reply, answer) = mpsc::channel();
        self.commands
            .lock()
            .map_err(|_| Why::Unreadable)?
            .send(command(reply))
            .map_err(|_| Why::Unreadable)?;
        let _ = rustix::io::write(&self.wake, &[0]);
        answer.recv_timeout(wait).map_err(|_| Why::TimedOut)
    }
}

impl Drop for Desk {
    fn drop(&mut self) {
        if let Ok(commands) = self.commands.lock() {
            let _ = commands.send(Command::Stop);
        }
        let _ = rustix::io::write(&self.wake, &[0]);
        let worker = self.worker.lock().ok().and_then(|mut worker| worker.take());
        if let Some(worker) = worker {
            let _ = worker.join();
        }
    }
}

/// Serves commands and the desktop's events until stopped or disconnected.
fn work(
    conn: &Connection,
    mut queue: EventQueue<State>,
    mut state: State,
    commands: &Receiver<Command>,
    woken: &OwnedFd,
) {
    while let Some(command) = next(conn, &mut queue, &mut state, commands, woken) {
        if matches!(command, Command::Stop) {
            break;
        }
        handle(conn, &mut queue, &mut state, command);
    }
}

/// Waits for either a command or the desktop, and returns the next command without handling it.
fn next(
    conn: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    commands: &Receiver<Command>,
    woken: &OwnedFd,
) -> Option<Command> {
    loop {
        // A wake byte only says that commands may be queued; more than one can be waiting, so the
        // channel is checked every turn rather than drained once.
        match commands.try_recv() {
            Ok(command) => return Some(command),
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => return None,
        }
        if conn.flush().is_err() {
            state.lost = Some(Why::Unreadable);
            return commands.try_recv().ok();
        }
        let Some(guard) = conn.prepare_read() else {
            if queue.dispatch_pending(state).is_err() {
                state.lost = Some(Why::Unreadable);
                return commands.try_recv().ok();
            }
            continue;
        };
        let ready = {
            let connection = guard.connection_fd();
            let mut fds = [
                PollFd::new(woken, PollFlags::IN),
                PollFd::new(&connection, PollFlags::IN),
            ];
            match poll(&mut fds, None) {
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
                    state.lost = Some(Why::Unreadable);
                    return commands.try_recv().ok();
                }
            }
            Some((false, false)) | None => drop(guard),
        }
    }
}

fn drain(woken: &OwnedFd) {
    let mut bytes = [0u8; 64];
    while matches!(rustix::io::read(woken, &mut bytes), Ok(read) if read > 0) {}
}

/// Runs one command, with a barrier first wherever the selection's owner decides the answer.
fn handle(conn: &Connection, queue: &mut EventQueue<State>, state: &mut State, command: Command) {
    match command {
        Command::Stop => {}
        Command::Look(reply) => {
            let _ = reply.send(look(queue, state));
        }
        Command::Offered(reply) => {
            let _ = reply.send(state.offered());
        }
        Command::Read {
            mime,
            limit,
            deadline,
            reply,
        } => {
            let _ = reply.send(read_format(conn, queue, state, &mime, limit, deadline));
        }
        Command::Set {
            gate,
            formats,
            reply,
        } => {
            barrier(queue, state);
            let handle = queue.handle();
            let mut outcome = state.set(&handle, gate.as_ref(), formats);
            if matches!(outcome, Ok(Set::Offered(_))) {
                barrier(queue, state);
                if let Some(why) = state.lost {
                    outcome = Err(why);
                }
            }
            let _ = reply.send(outcome);
        }
        Command::Current { offer, reply } => {
            barrier(queue, state);
            let _ = reply.send(state.lost.is_none() && offer.is_current());
        }
    }
}

/// Waits until the desktop has processed everything sent so far, so a `cancelled` already on its
/// way is seen before ownership is judged.
fn barrier(queue: &mut EventQueue<State>, state: &mut State) {
    if queue.roundtrip(state).is_err() {
        state.lost = Some(Why::Unreadable);
    }
}

/// Replaces the selection kept from earlier with the one a device made now is told, which
/// Hyprland does not tell the long-lived device when the owner exits. The offer outlives the
/// device that announced it.
fn look(queue: &mut EventQueue<State>, state: &mut State) -> Result<(), Why> {
    if let Some(why) = state.lost {
        return Err(why);
    }
    let viewer = state.watch(&queue.handle());
    barrier(queue, state);
    viewer.destroy();
    state.lost.map_or(Ok(()), Err)
}

/// Asks one offered format for its bytes and reads them within `limit` and `deadline`.
fn read_format(
    conn: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    mime: &str,
    limit: usize,
    deadline: Instant,
) -> Result<Vec<u8>, Why> {
    if let Some(why) = state.lost {
        return Err(why);
    }
    let Some(announced) = &state.selection else {
        return Err(Why::Unreadable);
    };
    let (read_end, write_end) = pipe().map_err(|_| Why::Busy)?;
    announced.offer.receive(mime.to_owned(), write_end.as_fd());
    drop(write_end);
    if conn.flush().is_err() {
        return Err(Why::Unreadable);
    }
    read_pipe(conn, queue, state, &read_end, limit, deadline)
}

/// Reads the transfer while still dispatching the desktop's events, so a program pasting Thalvi's
/// own selection is served instead of waiting on this read.
fn read_pipe(
    conn: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    fd: &OwnedFd,
    limit: usize,
    deadline: Instant,
) -> Result<Vec<u8>, Why> {
    let mut bytes = Vec::new();
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(Why::TimedOut);
        }
        if state.lost.is_some() {
            return Err(Why::Unreadable);
        }
        let Some(guard) = conn.prepare_read() else {
            if queue.dispatch_pending(state).is_err() {
                state.lost = Some(Why::Unreadable);
                return Err(Why::Unreadable);
            }
            continue;
        };
        let connection = guard.connection_fd();
        let mut fds = [
            PollFd::new(fd, PollFlags::IN),
            PollFd::new(&connection, PollFlags::IN),
        ];
        match poll(&mut fds, Some(&timeout(left))) {
            Ok(0) => {
                drop(guard);
                return Err(Why::TimedOut);
            }
            Ok(_) => {}
            Err(Errno::INTR) => {
                drop(guard);
                continue;
            }
            Err(_) => {
                drop(guard);
                return Err(Why::Unreadable);
            }
        }
        let pipe = fds[0].revents().intersects(PollFlags::IN | PollFlags::HUP);
        let desktop = fds[1].revents().intersects(PollFlags::IN | PollFlags::HUP);
        if desktop {
            let _ = guard.read();
            if queue.dispatch_pending(state).is_err() {
                state.lost = Some(Why::Unreadable);
                return Err(Why::Unreadable);
            }
        } else {
            drop(guard);
        }
        if !pipe {
            continue;
        }
        // One byte past what still fits tells a format too large for the budget from one that fits.
        let room = CHUNK.min(limit - bytes.len() + 1);
        let mut chunk = [0u8; CHUNK];
        match rustix::io::read(fd, &mut chunk[..room]) {
            Ok(0) => return Ok(bytes),
            Ok(read) => {
                bytes.extend_from_slice(&chunk[..read]);
                if bytes.len() > limit {
                    return Err(Why::TooLarge);
                }
            }
            Err(Errno::AGAIN) => {}
            Err(_) => return Err(Why::Unreadable),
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

/// Which data-control protocol the session has, and the objects of that protocol.
enum Api {
    Ext {
        manager: ExtDataControlManagerV1,
        device: ExtDataControlDeviceV1,
    },
    Wlr {
        manager: ZwlrDataControlManagerV1,
        device: ZwlrDataControlDeviceV1,
    },
}

/// Which device a data-control event came to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    /// The one kept for the life of the connection, which owns Thalvi's selection.
    Owner,
    /// One made to be told the selection as it is now.
    Viewer,
}

enum Viewer {
    Ext(ExtDataControlDeviceV1),
    Wlr(ZwlrDataControlDeviceV1),
}

impl Viewer {
    fn destroy(self) {
        match self {
            Self::Ext(device) => device.destroy(),
            Self::Wlr(device) => device.destroy(),
        }
    }
}

enum Source {
    Ext(ExtDataControlSourceV1),
    Wlr(ZwlrDataControlSourceV1),
}

impl Source {
    fn destroy(self) {
        match self {
            Self::Ext(source) => source.destroy(),
            Self::Wlr(source) => source.destroy(),
        }
    }
}

/// A selection offered by another program, and the MIME types it announced.
struct Announced {
    offer: OfferRef,
    mimes: Vec<String>,
}

/// One offer of a selection, from either protocol.
enum OfferRef {
    Ext(ExtDataControlOfferV1),
    Wlr(ZwlrDataControlOfferV1),
}

impl OfferRef {
    fn id(&self) -> wayland_client::backend::ObjectId {
        match self {
            Self::Ext(offer) => offer.id(),
            Self::Wlr(offer) => offer.id(),
        }
    }

    fn receive(&self, mime: String, fd: std::os::fd::BorrowedFd<'_>) {
        match self {
            Self::Ext(offer) => offer.receive(mime, fd),
            Self::Wlr(offer) => offer.receive(mime, fd),
        }
    }

    fn destroy(&self) {
        match self {
            Self::Ext(offer) => offer.destroy(),
            Self::Wlr(offer) => offer.destroy(),
        }
    }
}

/// What Thalvi serves to whoever pastes its selection, and whether it still owns it.
struct Served {
    formats: Vec<Format>,
    offer: Offer,
}

/// The connection's state: the device that owns the selection, and the selection last looked at.
struct State {
    api: Api,
    seat: WlSeat,
    /// The selection the last viewer was told, with every MIME type it offers.
    selection: Option<Announced>,
    /// The offer whose MIME types are being announced right now.
    announcing: Option<OfferRef>,
    mimes: Vec<String>,
    /// Thalvi's own offer, so a later one knows what it replaces.
    current: Option<(Offer, Source)>,
    lost: Option<Why>,
}

impl State {
    fn new(globals: &GlobalList, handle: &QueueHandle<Self>) -> Result<Self, Why> {
        let seat = globals
            .bind::<WlSeat, Self, ()>(handle, 1..=4, ())
            .map_err(|_| Why::Unreadable)?;
        let api = if let Ok(manager) =
            globals.bind::<ExtDataControlManagerV1, Self, ()>(handle, 1..=1, ())
        {
            Api::Ext {
                device: manager.get_data_device(&seat, handle, Role::Owner),
                manager,
            }
        } else if let Ok(manager) =
            globals.bind::<ZwlrDataControlManagerV1, Self, ()>(handle, 1..=1, ())
        {
            Api::Wlr {
                device: manager.get_data_device(&seat, handle, Role::Owner),
                manager,
            }
        } else {
            return Err(Why::NoProtocol);
        };
        Ok(Self {
            api,
            seat,
            selection: None,
            announcing: None,
            mimes: Vec::new(),
            current: None,
            lost: None,
        })
    }

    /// Every MIME type the selection offered when it was last looked at.
    fn offered(&self) -> Result<Vec<String>, Why> {
        if let Some(why) = self.lost {
            return Err(why);
        }
        Ok(self
            .selection
            .as_ref()
            .map_or_else(Vec::new, |announced| announced.mimes.clone()))
    }

    /// Offers `formats` as the selection, unless `gate`'s cancellation has reached Thalvi.
    fn set(
        &mut self,
        handle: &QueueHandle<Self>,
        gate: Option<&Offer>,
        formats: Vec<Format>,
    ) -> Result<Set, Why> {
        if let Some(why) = self.lost {
            return Err(why);
        }
        if gate.is_some_and(|gate| !gate.is_current()) {
            return Ok(Set::Newer);
        }
        let previous = self.current.take();
        if let Some((offer, _)) = &previous {
            offer.take();
        }
        if formats.is_empty() {
            // Destroying our source leaves a selection installed by another client intact.
            if let Some((_, source)) = previous {
                source.destroy();
            }
            return Ok(Set::Offered(None));
        }
        let offer = Offer::new();
        let mimes: Vec<String> = formats
            .iter()
            .map(|format| format.mime().to_owned())
            .collect();
        let served = Served {
            formats,
            offer: offer.clone(),
        };
        let source = match &self.api {
            Api::Ext { manager, device } => {
                let source = manager.create_data_source(handle, served);
                for mime in mimes {
                    source.offer(mime);
                }
                device.set_selection(Some(&source));
                Source::Ext(source)
            }
            Api::Wlr { manager, device } => {
                let source = manager.create_data_source(handle, served);
                for mime in mimes {
                    source.offer(mime);
                }
                device.set_selection(Some(&source));
                Source::Wlr(source)
            }
        };
        self.current = Some((offer.clone(), source));
        Ok(Set::Offered(Some(offer)))
    }

    /// Forgets the selection and makes a device that will be told the current one.
    fn watch(&mut self, handle: &QueueHandle<Self>) -> Viewer {
        self.select(Role::Viewer, None);
        match &self.api {
            Api::Ext { manager, .. } => {
                Viewer::Ext(manager.get_data_device(&self.seat, handle, Role::Viewer))
            }
            Api::Wlr { manager, .. } => {
                Viewer::Wlr(manager.get_data_device(&self.seat, handle, Role::Viewer))
            }
        }
    }

    /// A new offer is being introduced, with every MIME type the following events announce.
    fn introduce(&mut self, role: Role, offer: OfferRef) {
        if role == Role::Owner {
            return;
        }
        if let Some(old) = self.announcing.take() {
            old.destroy();
        }
        self.mimes.clear();
        self.announcing = Some(offer);
    }

    /// The selection is now `offer`, or none. The owner's device is told of selections only to
    /// have their offers destroyed.
    fn select(&mut self, role: Role, offer: Option<OfferRef>) {
        if role == Role::Owner {
            if let Some(offer) = offer {
                offer.destroy();
            }
            return;
        }
        if let Some(old) = self.selection.take() {
            old.offer.destroy();
        }
        let Some(offer) = offer else {
            if let Some(old) = self.announcing.take() {
                old.destroy();
            }
            self.mimes.clear();
            return;
        };
        let known = self
            .announcing
            .as_ref()
            .is_some_and(|announcing| announcing.id() == offer.id());
        if let Some(announcing) = self.announcing.take()
            && !known
        {
            announcing.destroy();
        }
        let mimes = if known {
            std::mem::take(&mut self.mimes)
        } else {
            Vec::new()
        };
        self.selection = Some(Announced { offer, mimes });
    }

    /// The primary selection, which Thalvi never pastes from: its offer is only destroyed.
    fn primary(&mut self, offer: Option<OfferRef>) {
        let Some(offer) = offer else { return };
        if self
            .announcing
            .as_ref()
            .is_some_and(|announcing| announcing.id() == offer.id())
        {
            self.announcing = None;
            self.mimes.clear();
        }
        offer.destroy();
    }

    fn announce_mime(&mut self, id: &wayland_client::backend::ObjectId, mime: String) {
        if self
            .announcing
            .as_ref()
            .is_some_and(|announcing| announcing.id() == *id)
        {
            self.mimes.push(mime);
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _state: &mut Self,
        _registry: &WlRegistry,
        _event: wl_registry::Event,
        _data: &GlobalListContents,
        _conn: &Connection,
        _handle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(
        _state: &mut Self,
        _seat: &WlSeat,
        _event: wl_seat::Event,
        (): &(),
        _conn: &Connection,
        _handle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtDataControlManagerV1, ()> for State {
    fn event(
        _state: &mut Self,
        _manager: &ExtDataControlManagerV1,
        _event: <ExtDataControlManagerV1 as Proxy>::Event,
        (): &(),
        _conn: &Connection,
        _handle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtDataControlDeviceV1, Role> for State {
    fn event(
        state: &mut Self,
        _device: &ExtDataControlDeviceV1,
        event: ext_data_control_device_v1::Event,
        role: &Role,
        _conn: &Connection,
        _handle: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_device_v1::Event::DataOffer { id } => {
                state.introduce(*role, OfferRef::Ext(id));
            }
            ext_data_control_device_v1::Event::Selection { id } => {
                state.select(*role, id.map(OfferRef::Ext));
            }
            ext_data_control_device_v1::Event::PrimarySelection { id } => {
                state.primary(id.map(OfferRef::Ext));
            }
            ext_data_control_device_v1::Event::Finished => state.lost = Some(Why::Unreadable),
            _ => {}
        }
    }

    event_created_child!(State, ExtDataControlDeviceV1, [
        ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ExtDataControlOfferV1, ()> for State {
    fn event(
        state: &mut Self,
        offer: &ExtDataControlOfferV1,
        event: ext_data_control_offer_v1::Event,
        (): &(),
        _conn: &Connection,
        _handle: &QueueHandle<Self>,
    ) {
        if let ext_data_control_offer_v1::Event::Offer { mime_type } = event {
            state.announce_mime(&offer.id(), mime_type);
        }
    }
}

impl Dispatch<ExtDataControlSourceV1, Served> for State {
    fn event(
        _state: &mut Self,
        source: &ExtDataControlSourceV1,
        event: ext_data_control_source_v1::Event,
        served: &Served,
        _conn: &Connection,
        _handle: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_source_v1::Event::Send { mime_type, fd } => {
                serve(served, &mime_type, fd);
            }
            ext_data_control_source_v1::Event::Cancelled => {
                served.offer.take();
                source.destroy();
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrDataControlManagerV1, ()> for State {
    fn event(
        _state: &mut Self,
        _manager: &ZwlrDataControlManagerV1,
        _event: <ZwlrDataControlManagerV1 as Proxy>::Event,
        (): &(),
        _conn: &Connection,
        _handle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrDataControlDeviceV1, Role> for State {
    fn event(
        state: &mut Self,
        _device: &ZwlrDataControlDeviceV1,
        event: zwlr_data_control_device_v1::Event,
        role: &Role,
        _conn: &Connection,
        _handle: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_device_v1::Event::DataOffer { id } => {
                state.introduce(*role, OfferRef::Wlr(id));
            }
            zwlr_data_control_device_v1::Event::Selection { id } => {
                state.select(*role, id.map(OfferRef::Wlr));
            }
            zwlr_data_control_device_v1::Event::PrimarySelection { id } => {
                state.primary(id.map(OfferRef::Wlr));
            }
            zwlr_data_control_device_v1::Event::Finished => state.lost = Some(Why::Unreadable),
            _ => {}
        }
    }

    event_created_child!(State, ZwlrDataControlDeviceV1, [
        zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, ()),
    ]);
}

impl Dispatch<ZwlrDataControlOfferV1, ()> for State {
    fn event(
        state: &mut Self,
        offer: &ZwlrDataControlOfferV1,
        event: zwlr_data_control_offer_v1::Event,
        (): &(),
        _conn: &Connection,
        _handle: &QueueHandle<Self>,
    ) {
        if let zwlr_data_control_offer_v1::Event::Offer { mime_type } = event {
            state.announce_mime(&offer.id(), mime_type);
        }
    }
}

impl Dispatch<ZwlrDataControlSourceV1, Served> for State {
    fn event(
        _state: &mut Self,
        source: &ZwlrDataControlSourceV1,
        event: zwlr_data_control_source_v1::Event,
        served: &Served,
        _conn: &Connection,
        _handle: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_source_v1::Event::Send { mime_type, fd } => {
                serve(served, &mime_type, fd);
            }
            zwlr_data_control_source_v1::Event::Cancelled => {
                served.offer.take();
                source.destroy();
            }
            _ => {}
        }
    }
}

/// Writes one format's bytes to `fd`, off the connection thread, and gives up on a reader that
/// stops reading so nothing waits on it.
fn serve(served: &Served, mime: &str, fd: OwnedFd) {
    let bytes = served
        .formats
        .iter()
        .find(|format| format.mime() == mime)
        .map(|format| format.bytes().to_vec());
    let _ = std::thread::Builder::new()
        .name("thalvi-clipboard-send".to_owned())
        .spawn(move || {
            let Some(bytes) = bytes else { return };
            let mut deadline = Instant::now() + STALL_TIME;
            let mut written = 0;
            while written < bytes.len() {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return;
                }
                let ready = {
                    let mut fds = [PollFd::new(&fd, PollFlags::OUT)];
                    poll(&mut fds, Some(&timeout(left))).unwrap_or(0)
                };
                if ready == 0 {
                    return;
                }
                // At most a pipe buffer, which `POLLOUT` guarantees can be written without blocking.
                let end = bytes.len().min(written + rustix::pipe::PIPE_BUF);
                match rustix::io::write(&fd, &bytes[written..end]) {
                    Ok(0) => return,
                    Ok(count) => {
                        written += count;
                        deadline = Instant::now() + STALL_TIME;
                    }
                    Err(Errno::AGAIN) => {}
                    Err(_) => return,
                }
            }
        });
}

#[cfg(test)]
mod tests;
