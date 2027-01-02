//! Linux: ties a helper's life to the app's, so it dies with the app however the app ends, and tells and returns
//! the memory of a process.

#![expect(
    unsafe_code,
    reason = "platform: CommandExt::pre_exec installs the parent-death signal and glibc trims its heap only through a C function"
)]

use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::os::fd::OwnedFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};

/// Starts a helper that receives SIGKILL when the thread that starts it ends. That is the engine
/// thread, which lives as long as the app, so the helper outlives neither the app's exit nor its crash.
pub(crate) fn spawn_helper(command: &mut Command) -> io::Result<Child> {
    // SAFETY: the closure makes one prctl system call, which allocates nothing and is
    // async-signal-safe, as pre_exec requires between fork and exec.
    unsafe {
        command.pre_exec(|| {
            rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::KILL))
                .map_err(io::Error::from)
        });
    }
    command.spawn()
}

/// Opens a free loopback port, which no other program can take or share until every copy of it is closed.
#[expect(clippy::disallowed_methods, reason = "the caller keeps the port")]
pub(crate) fn hold_port() -> io::Result<TcpListener> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
}

/// Starts a helper as [`spawn_helper`] does, with a copy of `listener` as its standard input to serve on.
pub(crate) fn spawn_on(command: &mut Command, listener: &TcpListener) -> io::Result<Child> {
    spawn_helper(command.stdin(OwnedFd::from(listener.try_clone()?)))
}

/// The bytes of memory process `pid` holds, also those swapped out, as an idle model's soon are; `None` when it
/// is gone.
pub(crate) fn memory_held(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let bytes = |name: &str| {
        let size = status.lines().find_map(|line| line.strip_prefix(name))?;
        Some(size.trim().strip_suffix(" kB")?.parse::<u64>().ok()? * 1024)
    };
    Some(bytes("VmRSS:")? + bytes("VmSwap:")?)
}

/// Gives the memory this process has freed back to the system. glibc keeps what several threads allocated, as a
/// model's load does, and the next load would not use it again.
pub(crate) fn return_freed_memory() {
    // SAFETY: malloc_trim takes a plain number, locks each arena itself and leaves memory in use alone.
    unsafe {
        libc::malloc_trim(0);
    }
}
