//! Ends the app's process once Tauri has shut the app down.

use std::io::Write;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "linux")]
use linux as os;
#[cfg(target_os = "windows")]
use windows as os;

/// Ends the process with `code`, keeping everything the app printed.
pub fn now(code: i32) -> ! {
    // An OS end can skip the flush that `std::process::exit` does.
    let _ = std::io::stdout().flush();
    os::end(code)
}
