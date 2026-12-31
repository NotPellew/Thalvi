//! Windows: hides a helper's console window, ties its life to the app's through a job object, and reads a process's memory.

#![expect(
    unsafe_code,
    reason = "platform: managing the Windows helper processes requires Win32 job object FFI; each block states its safety conditions"
)]

use std::ffi::c_void;
use std::io;
use std::mem::size_of;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command};
use std::sync::OnceLock;

use ::windows::Win32::Foundation::HANDLE;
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
