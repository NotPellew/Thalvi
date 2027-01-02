//! Linux process setup for the local chat runtime.

use super::Line;
use crate::models::{Asset, ModelKind, hex};
use crate::secondary::client::HelperClient;
use std::fs::DirBuilder;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::process::{Child, Command};

const SOCKET: &str = "llama.sock";

pub(super) fn no_window(_command: &mut Command) {}

/// A socket in a new folder that only this user can enter, so no other user can listen there
/// first or connect. A server leaves its socket file behind, so every start needs a new folder.
pub(super) fn line() -> io::Result<Line> {
    let mut name = [0_u8; 8];
    getrandom::fill(&mut name).map_err(io::Error::other)?;
    let folder = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_dir())
        .unwrap_or_else(std::env::temp_dir)
        .join(format!("thalvi-writing-{}", hex(&name)));
    DirBuilder::new().mode(0o700).create(&folder)?;
    Ok(Line {
        listen: vec!["--host".into(), folder.join(SOCKET).into()],
        origin: "http://localhost".to_owned(),
        folder: Some(folder),
    })
}

/// Reaches the server on `line`; nobody else can listen in its folder.
pub(super) fn client(line: &Line, _server: &Child) -> io::Result<HelperClient> {
    HelperClient::new(line.origin.clone(), |client| match &line.folder {
        Some(folder) => client.unix_socket(folder.join(SOCKET)),
        None => client,
    })
}

pub(super) const CPU_ARCHIVE: Asset<'static> = archive!(
    "llama-b12255-bin-ubuntu-x64.tar.gz",
    23_155_724,
    "e49f3492de6ca193766f84fa954490a9e32e733be8ac3ec53d08749775461aa7"
);
pub(super) const VULKAN_ARCHIVE: Asset<'static> = archive!(
    "llama-b12255-bin-ubuntu-vulkan-x64.tar.gz",
    35_981_697,
    "82443355c8893a15516e760da40c32c99f5fd39825812424dbcadeb6d67baf61"
);
