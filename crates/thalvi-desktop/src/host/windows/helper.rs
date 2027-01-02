//! Windows: hides a helper's console window, ties its life to the app's through a job object, tells which process answers a
//! connection, and reads a process's memory.

#![expect(
    unsafe_code,
    reason = "platform: managing the Windows helper processes requires Win32 job object, socket and TCP table FFI; each block states its safety conditions"
)]

use std::ffi::c_void;
use std::io::{self, Write};
use std::mem::size_of;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener};
use std::os::windows::io::{AsRawHandle, AsRawSocket, RawSocket};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;

use ::windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, HANDLE, NO_ERROR};
use ::windows::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, TCP_TABLE_OWNER_PID_CONNECTIONS,
};
use ::windows::Win32::Networking::WinSock::{
    AF_INET, SO_EXCLUSIVEADDRUSE, SOCKET, SOL_SOCKET, WSADuplicateSocketW, WSAPROTOCOL_INFOW,
    setsockopt,
};
use ::windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use ::windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use ::windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use ::windows::core::Owned;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Starts a helper that Windows ends with the app, however the app ends.
pub(crate) fn spawn_helper(command: &mut Command) -> io::Result<Child> {
    let mut child = command.creation_flags(CREATE_NO_WINDOW).spawn()?;
    if let Err(error) = bind(&child) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    Ok(child)
}

/// Opens a free loopback port, which no other program can take or share until every copy of it is closed.
/// Needs a Tokio runtime.
#[expect(clippy::disallowed_methods, reason = "the caller keeps the port")]
pub(crate) fn hold_port() -> io::Result<TcpListener> {
    let socket = tokio::net::TcpSocket::new_v4()?;
    // SAFETY: `socket` is open through the call, which reads the four bytes of a Win32 BOOL.
    let set = unsafe {
        setsockopt(
            winsock(socket.as_raw_socket())?,
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            Some(&1_i32.to_ne_bytes()),
        )
    };
    if set != 0 {
        return Err(io::Error::last_os_error());
    }
    socket.bind((Ipv4Addr::LOCALHOST, 0).into())?;
    let listener = socket.listen(128)?.into_std()?;
    listener.set_nonblocking(false)?;
    Ok(listener)
}

/// Starts a helper as [`spawn_helper`] does and writes what it opens its copy of `listener` with to its
/// standard input. A helper that does not get all of it says so and ends, as one that fails to start does.
pub(crate) fn spawn_on(command: &mut Command, listener: &TcpListener) -> io::Result<Child> {
    let mut child = spawn_helper(command.stdin(Stdio::piped()))?;
    if let Some(mut stdin) = child.stdin.take()
        && let Ok(copy) = copy_for(child.id(), listener)
    {
        let _ = stdin.write_all(&copy);
    }
    Ok(child)
}

/// The bytes of the `WSAPROTOCOL_INFOW` with which process `pid`, and no other, can open `listener`.
fn copy_for(pid: u32, listener: &TcpListener) -> io::Result<Vec<u8>> {
    let mut info = WSAPROTOCOL_INFOW::default();
    // SAFETY: `listener` is open through the call, which fills the one struct it is given.
    if unsafe { WSADuplicateSocketW(winsock(listener.as_raw_socket())?, pid, &raw mut info) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the struct is plain integers without padding and lives until its bytes are copied.
    let bytes = unsafe {
        std::slice::from_raw_parts(
            (&raw const info).cast::<u8>(),
            size_of::<WSAPROTOCOL_INFOW>(),
        )
    };
    Ok(bytes.to_vec())
}

fn winsock(raw: RawSocket) -> io::Result<SOCKET> {
    usize::try_from(raw).map(SOCKET).map_err(io::Error::other)
}

/// The process that holds the `server` end of the IPv4 connection from `client`, also before it accepted it.
pub(crate) fn loopback_server(server: SocketAddr, client: SocketAddr) -> io::Result<Option<u32>> {
    let (SocketAddr::V4(server), SocketAddr::V4(client)) = (server, client) else {
        return Ok(None);
    };
    let address = |end: SocketAddrV4| {
        [
            u32::from_ne_bytes(end.ip().octets()),
            u32::from(end.port().to_be()),
        ]
    };
    let ([server, server_port], [client, client_port]) = (address(server), address(client));
    // A `MIB_TCPTABLE_OWNER_PID`: the number of rows, then each row's state, local address and port,
    // remote address and port, and process.
    Ok(connections()?
        .get(1..)
        .unwrap_or_default()
        .as_chunks::<6>()
        .0
        .iter()
        .find_map(|&[_, local, local_port, remote, remote_port, pid]| {
            ([local, local_port & 0xffff, remote, remote_port & 0xffff]
                == [server, server_port, client, client_port])
            .then_some(pid)
        }))
}

/// The IPv4 connections of this computer as Windows writes them.
fn connections() -> io::Result<Vec<u32>> {
    let mut table = vec![0_u32; 1024];
    loop {
        let mut size = u32::try_from(size_of_val(table.as_slice())).map_err(io::Error::other)?;
        // SAFETY: `table` is writable for the `size` bytes it is said to hold and aligned for the table's u32 fields.
        let result = unsafe {
            GetExtendedTcpTable(
                Some(table.as_mut_ptr().cast()),
                &raw mut size,
                false,
                u32::from(AF_INET.0),
                TCP_TABLE_OWNER_PID_CONNECTIONS,
                0,
            )
        };
        if result == NO_ERROR.0 {
            let rows = table.first().map_or(0, |&rows| rows as usize);
            table.truncate(1 + rows * 6);
            return Ok(table);
        }
        if result != ERROR_INSUFFICIENT_BUFFER.0 {
            return Err(io::Error::from_raw_os_error(result.cast_signed()));
        }
        // Connections may open before the next call.
        table.resize(size as usize / 4 + 256, 0);
    }
}

/// The job that every helper joins. It is never closed, so Windows closes it when the app ends
/// however it ends, and a job closed ends the processes in it.
fn job() -> io::Result<HANDLE> {
    static JOB: OnceLock<Option<usize>> = OnceLock::new();
    let raw = JOB.get_or_init(|| create().ok());
    raw.map(|raw| HANDLE(raw as *mut c_void))
        .ok_or_else(|| io::Error::other("the job that ends a helper with Thalvi could not be made"))
}

fn create() -> ::windows::core::Result<usize> {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: CreateJobObjectW takes no pointers here, and SetInformationJobObject reads exactly
    // the size of the `limits` struct that lives through the call.
    unsafe {
        let job = CreateJobObjectW(None, None)?;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast::<c_void>(),
            u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()).unwrap_or(u32::MAX),
        )?;
        Ok(job.0 as usize)
    }
}

fn bind(child: &Child) -> io::Result<()> {
    let job = job()?;
    // SAFETY: both handles are open: the job lives for the whole process, and `child` owns its
    // process handle through the call.
    unsafe { AssignProcessToJobObject(job, HANDLE(child.as_raw_handle())) }.map_err(io::Error::from)
}

/// The bytes of memory process `pid` holds, its working set; `None` when it is gone.
pub(crate) fn memory_held(pid: u32) -> Option<u64> {
    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    let size = u32::try_from(size_of::<PROCESS_MEMORY_COUNTERS>()).ok()?;
    // SAFETY: OpenProcess takes plain values and `process` closes the handle it returns; the call writes at most
    // `size` bytes, the size of `counters`.
    unsafe {
        let process = Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        K32GetProcessMemoryInfo(*process, &raw mut counters, size)
            .ok()
            .ok()?;
    }
    u64::try_from(counters.WorkingSetSize).ok()
}

/// Nothing is left to give back: the Windows heap returns large blocks as they are freed.
pub(crate) fn return_freed_memory() {}
