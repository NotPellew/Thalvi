//! Where one local server listens, and the client that reaches it there.

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;

/// The address of one server. Dropping it removes the folder that was made for it.
pub struct Line {
    /// The server's `--host` and `--port` arguments.
    pub(super) listen: Vec<OsString>,
    /// The URL before any path.
    pub(super) origin: String,
    /// Ignores any proxy a user set.
    pub(super) client: reqwest::Client,
    pub(super) folder: Option<PathBuf>,
}

impl Line {
    /// A loopback port.
    ///
    /// # Errors
    /// Why no client could be made.
    pub fn at_port(port: u16) -> io::Result<Self> {
        Ok(Self {
            listen: ["--host", "127.0.0.1", "--port", &port.to_string()]
                .map(OsString::from)
                .into(),
            origin: format!("http://127.0.0.1:{port}"),
            client: reqwest::Client::builder()
                .no_proxy()
                .build()
                .map_err(io::Error::other)?,
            folder: None,
        })
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        if let Some(folder) = &self.folder {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}
