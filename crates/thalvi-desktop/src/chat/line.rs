//! Where one local server listens.

use std::ffi::OsString;
use std::path::PathBuf;

/// The address of one server. Dropping it removes the folder that was made for it.
pub struct Line {
    /// The server's `--host` and `--port` arguments.
    pub(super) listen: Vec<OsString>,
    /// The URL before any path.
    pub(super) origin: String,
    pub(super) folder: Option<PathBuf>,
}

impl Line {
    /// A loopback port.
    #[must_use]
    pub fn at_port(port: u16) -> Self {
        Self {
            listen: ["--host", "127.0.0.1", "--port", &port.to_string()]
                .map(OsString::from)
                .into(),
            origin: format!("http://127.0.0.1:{port}"),
            folder: None,
        }
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        if let Some(folder) = &self.folder {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}
