//! The request/reply socket: the running app answers one line per connection, to its owner alone.

use std::io::{ErrorKind, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use nix::sys::socket::{Shutdown, getsockopt, shutdown, sockopt::PeerCredentials};

use super::line::{LineError, MAX_REPLY, MAX_REQUEST, read_line, refusal};
use crate::host::{HostError, RequestServer};

const SOCKET: &str = "thalvi.sock";

/// How long a request is waited for once a client has connected.
const READ_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a reply may take to be written.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// How much of a request that is too long is read and dropped, so that its sender can read the refusal.
const MAX_DRAIN: u64 = 16 * 1024 * 1024;

/// How many requests are answered at once; a client past it is told to try again.
const MAX_CONNECTIONS: usize = 8;

fn unsupported(text: impl Into<String>) -> HostError {
    HostError::Unsupported(text.into())
}

/// The session's runtime folder, which systemd makes readable by the user alone.
fn runtime_dir() -> Result<PathBuf, HostError> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .ok_or_else(|| {
            unsupported(
                "The desktop session has no private runtime folder, so Thalvi cannot be controlled from outside.",
            )
        })
}

/// The user id of the process at the other end of `stream`, as this process's user namespace names it.
///
/// Not rustix's `socket_peercred`: that fails for a peer in a pid namespace this process cannot see,
/// such as a sandboxed client of the same user, because the kernel then reports pid 0.
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    getsockopt(stream, PeerCredentials)
        .ok()
        .map(|credentials| credentials.uid())
}

/// Refuses a runtime folder that other users can get into.
fn ensure_private(dir: &Path) -> Result<(), HostError> {
    let mode = std::fs::metadata(dir)
        .map_err(|error| unsupported(format!("The runtime folder could not be read: {error}.")))?
        .permissions()
        .mode();
    if mode & 0o077 != 0 {
        return Err(unsupported(
            "The runtime folder is open to other users, so Thalvi cannot be controlled from outside.",
        ));
    }
    Ok(())
}

pub(super) fn serve(
    handler: impl Fn(&str) -> String + Send + Sync + 'static,
) -> Result<RequestServer, HostError> {
    serve_in(
        &runtime_dir()?,
        rustix::process::geteuid().as_raw(),
        READ_TIMEOUT,
        handler,
    )
}

pub(super) fn ask(request: &str, timeout: Duration) -> Result<Option<String>, HostError> {
    ask_in(
        &runtime_dir()?,
        rustix::process::geteuid().as_raw(),
        request,
        timeout,
    )
}

/// Serves in `dir` instead of the session's runtime folder, for tests that keep their own.
pub(super) fn serve_at(
    dir: &Path,
    handler: impl Fn(&str) -> String + Send + Sync + 'static,
) -> Result<RequestServer, HostError> {
    serve_in(
        dir,
        rustix::process::geteuid().as_raw(),
        READ_TIMEOUT,
        handler,
    )
}

/// Asks in `dir` instead of the session's runtime folder.
pub(super) fn ask_at(
    dir: &Path,
    request: &str,
    timeout: Duration,
) -> Result<Option<String>, HostError> {
    ask_in(dir, rustix::process::geteuid().as_raw(), request, timeout)
}

fn serve_in(
    dir: &Path,
    owner: u32,
    read_timeout: Duration,
    handler: impl Fn(&str) -> String + Send + Sync + 'static,
) -> Result<RequestServer, HostError> {
    ensure_private(dir)?;
    let path = dir.join(SOCKET);
    if UnixStream::connect(&path).is_ok() {
        return Err(unsupported("Another Thalvi is already running."));
    }
    // Nothing answers, so a file left here is from a Thalvi that did not clean up.
    if let Err(error) = std::fs::remove_file(&path)
        && error.kind() != ErrorKind::NotFound
    {
        return Err(unsupported(format!(
            "The old socket could not be removed: {error}."
        )));
    }
    let listener = UnixListener::bind(&path)
        .map_err(|error| unsupported(format!("The socket could not be made: {error}.")))?;
    let listener = Arc::new(listener);
    let private = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    let served = private.map_err(|error| error.to_string()).and_then(|()| {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let accepting = Arc::clone(&listener);
        let handler: Arc<dyn Fn(&str) -> String + Send + Sync> = Arc::new(handler);
        let busy = Arc::new(AtomicUsize::new(0));
        std::thread::Builder::new()
            .name("thalvi-requests".to_owned())
            .spawn(move || accept(&accepting, &stopped, owner, read_timeout, &handler, &busy))
            .map(|thread| (stop, thread))
            .map_err(|error| error.to_string())
    });
    match served {
        Ok((stop, thread)) => Ok(RequestServer::new(Serving {
            path,
            listener,
            stop,
            thread: Some(thread),
        })),
        Err(error) => {
            let _ = std::fs::remove_file(&path);
            Err(unsupported(format!(
                "The socket could not be served: {error}."
            )))
        }
    }
}

fn accept(
    listener: &UnixListener,
    stopped: &AtomicBool,
    owner: u32,
    read_timeout: Duration,
    handler: &Arc<dyn Fn(&str) -> String + Send + Sync>,
    busy: &Arc<AtomicUsize>,
) {
    for connection in listener.incoming() {
        if stopped.load(Ordering::SeqCst) {
            break;
        }
        let connection = match connection {
            Ok(connection) => connection,
            Err(error) => {
                tracing::warn!("The socket stopped answering: {error}");
                break;
            }
        };
        // Only the owner may ask: the folder already keeps other users out, so this is a second lock.
        if peer_uid(&connection) != Some(owner) {
            continue;
        }
        let slot = Slot::take(busy);
        let refused = slot.is_none();
        let handler = Arc::clone(handler);
        let spawned = std::thread::Builder::new()
            .name("thalvi-request".to_owned())
            .spawn(move || {
                let _slot = slot;
                if refused {
                    let _ = reply(
                        &connection,
                        &refusal("Thalvi is busy. Try again in a moment."),
                    );
                    drain_busy(&connection);
                    return;
                }
                let _ = connection.set_read_timeout(Some(read_timeout));
                let read = read_line(&connection, MAX_REQUEST);
                let answer = match &read {
                    Ok(Some(request)) => handler(request),
                    // A connection that ended before any byte, or failed to read, sent nothing.
                    Ok(None) | Err(LineError::Io(_)) => return,
                    Err(LineError::TooLong) => refusal("That request is too long."),
                    Err(LineError::NotText) => refusal("That request is not text."),
                };
                let _ = reply(&connection, &answer);
                if read == Err(LineError::TooLong) {
                    // A client still sending would otherwise be reset and never see the reply.
                    drain(&connection);
                }
            });
        if spawned.is_err() {
            tracing::warn!("A request could not be answered: no thread to run it");
        }
    }
}

/// Consumes a refused client's pending request before closing, so the refusal is not reset.
fn drain_busy(connection: &UnixStream) {
    let _ = connection.set_read_timeout(Some(READ_TIMEOUT));
    if read_line(connection, MAX_REQUEST) == Err(LineError::TooLong) {
        drain(connection);
    }
}

/// Drops the rest of a request that is too long.
fn drain(connection: &UnixStream) {
    let _ = std::io::copy(&mut connection.take(MAX_DRAIN), &mut std::io::sink());
}

/// One of the requests answered at once, given back when dropped.
struct Slot(Arc<AtomicUsize>);

impl Slot {
    fn take(busy: &Arc<AtomicUsize>) -> Option<Self> {
        if busy.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            busy.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(Self(Arc::clone(busy)))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn reply(mut connection: &UnixStream, answer: &str) -> std::io::Result<()> {
    connection.set_write_timeout(Some(WRITE_TIMEOUT))?;
    writeln!(connection, "{answer}")
}

/// Stops the thread and removes the socket when dropped.
struct Serving {
    path: PathBuf,
    listener: Arc<UnixListener>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Serving {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Linux wakes a blocked `accept` on shutdown even if the socket path was unlinked.
        let _ = shutdown(self.listener.as_raw_fd(), Shutdown::Both);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Sends `request` only to a socket in a private `dir` whose server runs as `owner`, since it may carry a key.
fn ask_in(
    dir: &Path,
    owner: u32,
    request: &str,
    timeout: Duration,
) -> Result<Option<String>, HostError> {
    // No folder means no Thalvi has run here.
    if matches!(dir.try_exists(), Ok(false)) {
        return Ok(None);
    }
    ensure_private(dir)?;
    let stream = match UnixStream::connect(dir.join(SOCKET)) {
        Ok(stream) => stream,
        // No socket, or a stale one that nothing listens on.
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(None);
        }
        Err(error) => {
            return Err(unsupported(format!("Thalvi could not be asked: {error}.")));
        }
    };
    let failed = |error: std::io::Error| unsupported(format!("Thalvi did not answer: {error}."));
    if peer_uid(&stream) != Some(owner) {
        return Err(unsupported(
            "The socket is not served by this user, so the request was not sent.",
        ));
    }
    stream.set_read_timeout(Some(timeout)).map_err(failed)?;
    stream.set_write_timeout(Some(timeout)).map_err(failed)?;
    writeln!(&stream, "{request}").map_err(failed)?;
    let reply = match read_line(&stream, MAX_REPLY) {
        Ok(Some(reply)) => reply,
        // A connection that ended without an answer at all.
        Ok(None) => String::new(),
        Err(LineError::Io(kind)) => return Err(failed(kind.into())),
        Err(_) => {
            return Err(unsupported(
                "Thalvi answered with something that is not a reply.",
            ));
        }
    };
    if reply.is_empty() {
        return Err(unsupported(
            "Thalvi closed the connection without answering.",
        ));
    }
    Ok(Some(reply))
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;

    use super::*;

    const SHORT: Duration = Duration::from_millis(500);

    fn me() -> u32 {
        rustix::process::geteuid().as_raw()
    }

    /// A runtime folder like the session's: the user's alone.
    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str, mode: u32) -> Self {
            let dir =
                std::env::temp_dir().join(format!("thalvi-sock-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::set_permissions(&dir, Permissions::from_mode(mode)).unwrap();
            Self(dir)
        }

        fn socket(&self) -> PathBuf {
            self.0.join(SOCKET)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn ask(dir: &Dir, request: &str) -> Result<Option<String>, HostError> {
        ask_in(&dir.0, me(), request, SHORT)
    }

    fn echo(request: &str) -> String {
        format!("heard {request}")
    }

    #[test]
    fn one_app_answers_until_it_stops_serving_after_replacing_a_stale_socket_and_refusing_a_second()
    {
        for socket_exists in [true, false] {
            let dir = Dir::new("serve", 0o700);
            assert_eq!(ask(&dir, "state"), Ok(None), "no socket");
            let stale = UnixListener::bind(dir.socket()).unwrap();
            // A child another test forks meanwhile holds a copy of the listener until it execs.
            shutdown(stale.as_raw_fd(), Shutdown::Both).unwrap();
            drop(stale);
            assert!(dir.socket().exists());
            assert_eq!(ask(&dir, "state"), Ok(None), "a socket nothing listens on");
            let server = serve_in(&dir.0, me(), SHORT, echo).unwrap();
            assert_eq!(
                ask(&dir, "state").unwrap(),
                Some("heard state".to_owned()),
                "a new app replaces the stale file"
            );
            assert_eq!(ask(&dir, "pause").unwrap(), Some("heard pause".to_owned()));
            let second = serve_in(&dir.0, me(), SHORT, |_| "second".to_owned());
            assert_eq!(
                second.err(),
                Some(unsupported("Another Thalvi is already running."))
            );
            assert_eq!(
                ask(&dir, "state").unwrap(),
                Some("heard state".to_owned()),
                "a second app leaves the live socket alone"
            );
            if !socket_exists {
                std::fs::remove_file(dir.socket()).unwrap();
            }
            let (stopped, server_stopped) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                drop(server);
                let _ = stopped.send(());
            });
            server_stopped
                .recv_timeout(Duration::from_secs(5))
                .expect("the server stops even if its socket file is gone");
            assert_eq!(ask(&dir, "state"), Ok(None));
            assert!(!dir.socket().exists(), "the socket is removed");
        }
    }

    #[test]
    fn only_the_owner_gets_in_by_folder_socket_and_peer() {
        let open = Dir::new("open", 0o755);
        let refused = serve_in(&open.0, me(), SHORT, echo);
        assert_eq!(
            refused.err(),
            Some(unsupported(
                "The runtime folder is open to other users, so Thalvi cannot be controlled from outside."
            ))
        );
        assert!(!open.socket().exists());

        let dir = Dir::new("modes", 0o700);
        let called = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&called);
        let server = serve_in(&dir.0, me() + 1, SHORT, move |_| {
            seen.store(true, Ordering::SeqCst);
            "answered".to_owned()
        })
        .unwrap();
        let mode = std::fs::metadata(dir.socket())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "the socket is the user's alone");
        // A connection from another user is closed without being read or answered.
        assert!(
            matches!(ask(&dir, "state"), Err(HostError::Unsupported(_))),
            "no answer"
        );
        assert!(!called.load(Ordering::SeqCst), "the handler never ran");
        drop(server);
    }

    const SANDBOX_ROLE: &str = "THALVI_TEST_SANDBOX_ROLE";

    /// Runs this test binary's `sandboxed_peer` in its own user and pid namespace, as a bwrap sandbox of the same user would.
    fn in_new_namespaces(role: &str, dir: &Path) -> std::io::Result<std::process::Child> {
        std::process::Command::new("unshare")
            .args([
                "--user",
                "--map-current-user",
                "--pid",
                "--fork",
                "--kill-child",
                "--",
            ])
            .arg(std::env::current_exe()?)
            .args([
                "--exact",
                "host::channel::tests::sandboxed_peer",
                "--ignored",
                "--nocapture",
            ])
            .env(SANDBOX_ROLE, role)
            .env("THALVI_TEST_SANDBOX_DIR", dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
    }

    /// The body of the two processes `a_server_and_client_of_one_user_in_separate_sandboxes_reach_each_other` starts.
    #[test]
    #[ignore = "a_server_and_client_of_one_user_in_separate_sandboxes_reach_each_other runs it"]
    fn sandboxed_peer() {
        let role = std::env::var(SANDBOX_ROLE).unwrap();
        let dir = PathBuf::from(std::env::var("THALVI_TEST_SANDBOX_DIR").unwrap());
        match role.as_str() {
            "serve" => {
                let _server = serve_in(&dir, me(), SHORT, echo).unwrap();
                // Serves until the test closes the pipe.
                let _ = std::io::stdin().read(&mut [0; 1]);
            }
            "ask" => {
                let answer = ask_in(&dir, me(), "state", Duration::from_secs(5)).unwrap();
                assert_eq!(answer, Some("heard state".to_owned()));
            }
            "probe" => {}
            other => panic!("unknown sandbox role {other}"),
        }
    }

    #[test]
    fn a_server_and_client_of_one_user_in_separate_sandboxes_reach_each_other() {
        let dir = Dir::new("sandboxes", 0o700);
        let probe = in_new_namespaces("probe", &dir.0)
            .expect("this test needs `unshare` from util-linux")
            .wait();
        assert!(
            probe.is_ok_and(|status| status.success()),
            "this test needs unprivileged user namespaces; on Ubuntu, \
             sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0"
        );
        let mut server = in_new_namespaces("serve", &dir.0).unwrap();
        let socket = dir.socket();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !socket.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "the sandboxed server never started"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let client = in_new_namespaces("ask", &dir.0).unwrap().wait_with_output();
        drop(server.stdin.take());
        let _ = server.wait();
        assert!(
            client.unwrap().status.success(),
            "the sandboxed client was not answered"
        );
    }

    #[test]
    fn a_request_is_sent_only_to_a_private_folder_and_to_a_server_of_the_same_user() {
        let dir = Dir::new("client", 0o700);
        let (requests, received) = std::sync::mpsc::channel();
        let server = serve_in(&dir.0, me(), SHORT, move |request| {
            let _ = requests.send(request.to_owned());
            "answered".to_owned()
        })
        .unwrap();

        let other_server = ask_in(&dir.0, me() + 1, "state", SHORT);
        assert_eq!(
            other_server,
            Err(unsupported(
                "The socket is not served by this user, so the request was not sent."
            ))
        );
        assert!(received.try_recv().is_err(), "nothing was sent to it");

        std::fs::set_permissions(&dir.0, Permissions::from_mode(0o777)).unwrap();
        assert_eq!(
            ask(&dir, "state"),
            Err(unsupported(
                "The runtime folder is open to other users, so Thalvi cannot be controlled from outside."
            ))
        );
        assert!(received.try_recv().is_err(), "nothing was sent through it");

        std::fs::set_permissions(&dir.0, Permissions::from_mode(0o700)).unwrap();
        assert_eq!(ask(&dir, "state").unwrap(), Some("answered".to_owned()));
        assert_eq!(
            received.try_iter().collect::<Vec<_>>(),
            vec!["state".to_owned()],
            "only the authorized request arrived"
        );
        drop(server);
    }

    #[test]
    fn a_closed_connection_runs_no_handler_but_an_empty_line_does() {
        let dir = Dir::new("empty", 0o700);
        let (requests, received) = std::sync::mpsc::channel();
        let server = serve_in(&dir.0, me(), SHORT, move |request| {
            let _ = requests.send(request.to_owned());
            "answered".to_owned()
        })
        .unwrap();

        // A client that connects and stops writing sent no request: it gets no reply and runs no handler.
        let mut empty = UnixStream::connect(dir.socket()).unwrap();
        empty.shutdown(std::net::Shutdown::Write).unwrap();
        let mut reply = Vec::new();
        std::io::Read::read_to_end(&mut empty, &mut reply).unwrap();
        assert_eq!(reply, b"", "the closed connection got no reply");
        assert_eq!(ask(&dir, "state").unwrap(), Some("answered".to_owned()));
        assert_eq!(
            received.try_iter().collect::<Vec<_>>(),
            vec!["state".to_owned()],
            "the closed connection ran no handler"
        );

        // A request that is empty but ended its line is still a request.
        assert_eq!(ask(&dir, "").unwrap(), Some("answered".to_owned()));
        assert_eq!(
            received.try_iter().collect::<Vec<_>>(),
            vec![String::new()],
            "the empty line reached the handler"
        );
        drop(server);
    }

    #[test]
    fn a_request_is_read_within_its_bound_and_a_silent_client_is_given_up_on() {
        let dir = Dir::new("bound", 0o700);
        let server = serve_in(&dir.0, me(), SHORT, |request| request.len().to_string()).unwrap();
        let exactly = "a".repeat(MAX_REQUEST);
        assert_eq!(
            ask_in(&dir.0, me(), &exactly, Duration::from_secs(5)).unwrap(),
            Some(MAX_REQUEST.to_string()),
            "at the limit"
        );
        let past = "a".repeat(MAX_REQUEST + 1);
        let refused = ask_in(&dir.0, me(), &past, Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(
            refused,
            refusal("That request is too long."),
            "just past it"
        );
        let far = "a".repeat(MAX_REQUEST * 4);
        let refused_far = ask_in(&dir.0, me(), &far, Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(
            refused_far,
            refusal("That request is too long."),
            "a sender far past it still reads the refusal"
        );
        let mut binary = UnixStream::connect(dir.socket()).unwrap();
        binary
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        binary.write_all(b"\xff\xfe\n").unwrap();
        let mut answer = String::new();
        binary.read_to_string(&mut answer).unwrap();
        assert_eq!(
            answer.trim_end(),
            refusal("That request is not text."),
            "bytes that are not UTF-8"
        );
        // Connected but silent: the app stops waiting and the next client is still answered.
        let mut silent = UnixStream::connect(dir.socket()).unwrap();
        let mut closed = Vec::new();
        silent
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        silent.read_to_end(&mut closed).unwrap();
        assert!(closed.is_empty(), "no answer for no request");
        assert_eq!(ask(&dir, "ok").unwrap(), Some("2".to_owned()));
        drop(server);
    }

    #[test]
    fn a_client_past_the_connection_limit_is_told_the_app_is_busy_until_one_finishes() {
        let (requests, received) = std::sync::mpsc::channel();
        let busy = refusal("Thalvi is busy. Try again in a moment.");
        for writes_request in [false, true] {
            // Each row gets its own app: a place the last row closed is freed only once the app notices.
            let dir = Dir::new(&format!("busy-{writes_request}"), 0o700);
            let requests = requests.clone();
            let server = serve_in(&dir.0, me(), Duration::from_secs(60), move |request| {
                let _ = requests.send(request.to_owned());
                echo(request)
            })
            .unwrap();
            let mut silent: Vec<UnixStream> = (0..MAX_CONNECTIONS)
                .map(|_| UnixStream::connect(dir.socket()).unwrap())
                .collect();
            let mut refused = UnixStream::connect(dir.socket()).unwrap();
            refused
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            if writes_request {
                refused.write_all(b"must-not-run\n").unwrap();
            }
            let mut answer = String::new();
            refused.read_to_string(&mut answer).unwrap();
            assert_eq!(answer.trim_end(), busy, "writes_request={writes_request}");
            // A closed connection frees its place once the app notices.
            drop(silent.pop());
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            let answer = loop {
                // Busy replies are expected until a place is freed; only an answer ends this.
                if let Ok(Some(answer)) = ask_in(&dir.0, me(), "state", Duration::from_secs(5))
                    && answer != busy
                {
                    break answer;
                }
                assert!(std::time::Instant::now() < deadline, "no place was freed");
            };
            assert_eq!(answer, "heard state");
            drop(silent);
            drop(server);
        }
        assert!(
            !received.try_iter().any(|request| request == "must-not-run"),
            "a refused request never runs"
        );
    }

    #[test]
    fn a_reply_past_its_bound_is_not_taken_for_an_answer() {
        let dir = Dir::new("reply", 0o700);
        let listener = UnixListener::bind(dir.socket()).unwrap();
        let replies = std::thread::spawn(move || {
            for reply in [vec![b'a'; MAX_REPLY], vec![b'a'; MAX_REPLY + 1], Vec::new()] {
                let (mut connection, _) = listener.accept().unwrap();
                let _ = read_line(&connection, MAX_REQUEST);
                let _ = connection.write_all(&reply);
            }
        });
        let long = |dir: &Dir| ask_in(&dir.0, me(), "state", Duration::from_secs(5));
        assert_eq!(
            long(&dir).unwrap().map(|reply| reply.len()),
            Some(MAX_REPLY)
        );
        assert_eq!(
            long(&dir),
            Err(unsupported(
                "Thalvi answered with something that is not a reply."
            )),
            "just past it"
        );
        assert_eq!(
            long(&dir),
            Err(unsupported(
                "Thalvi closed the connection without answering."
            )),
        );
        replies.join().unwrap();
    }
}
