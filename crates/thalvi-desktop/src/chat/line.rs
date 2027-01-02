//! Where one local server listens, and the client that reaches it there.

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;

use crate::secondary::client::HelperClient;

/// The address of one server. Dropping it removes the folder that was made for it.
pub struct Line {
    /// The server's `--host` and `--port` arguments.
    pub(super) listen: Vec<OsString>,
    pub(super) client: HelperClient,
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
            client: HelperClient::at_port(port)?,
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
