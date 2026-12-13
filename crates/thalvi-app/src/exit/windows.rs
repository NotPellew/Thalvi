//! Windows ends the process as Rust does: `ExitProcess` stops the other threads before any library unloads.

pub fn end(code: i32) -> ! {
    std::process::exit(code)
}
