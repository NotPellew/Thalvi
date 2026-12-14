//! Linux ends the process without running exit handlers.

/// Ends the process at once. glibc's `exit` would run the libraries' destructors while other threads still run,
/// and one still inside Dawn's adapter check or a model load then crashes in the GPU driver.
#[expect(
    unsafe_code,
    reason = "platform: `_exit` is the only way to end a Linux process without its exit handlers"
)]
pub fn end(code: i32) -> ! {
    // SAFETY: `_exit` takes any status and touches no memory of this process.
    unsafe { libc::_exit(code) }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::process::Command;

    const TEST: &str = "exit::linux::tests::ending_keeps_the_output_and_runs_no_exit_handlers";

    struct Handler(PathBuf);

    impl Drop for Handler {
        fn drop(&mut self) {
            std::fs::write(&self.0, b"ran").unwrap();
        }
    }

    thread_local! {
        static HANDLER: std::cell::OnceCell<Handler> = const { std::cell::OnceCell::new() };
    }

    /// glibc runs a thread's thread-local destructors among its exit handlers, so one marks whether they ran.
    #[test]
    fn ending_keeps_the_output_and_runs_no_exit_handlers() {
        if let Some(marker) = std::env::var_os("THALVI_EXIT_TEST_MARKER") {
            HANDLER.with(|handler| {
                let _ = handler.set(Handler(PathBuf::from(marker)));
            });
            print!("printed without a newline");
            crate::exit::now(7);
        }

        let marker = std::env::temp_dir().join(format!("thalvi-exit-{}", std::process::id()));
        let ended = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--nocapture"])
            .env("THALVI_EXIT_TEST_MARKER", &marker)
            .output()
            .unwrap();
        let handlers_ran = marker.exists();
        let _ = std::fs::remove_file(&marker);
        let stdout = String::from_utf8_lossy(&ended.stdout);
        assert_eq!(ended.status.code(), Some(7), "{stdout}");
        assert!(stdout.ends_with("printed without a newline"), "{stdout}");
        assert!(!handlers_ran, "exit handlers ran");
    }
}
