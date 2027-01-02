//! Starts the local chat runtime without a console window on Windows.

use super::Line;
use crate::models::{Asset, ModelKind};
use std::io;
use std::os::windows::process::CommandExt;
use std::process::Command;

pub(super) fn no_window(command: &mut Command) {
    command.creation_flags(0x0800_0000);
}

/// A port that was free a moment ago.
#[expect(
    clippy::disallowed_methods,
    reason = "platform: llama-server takes a port number and no open socket"
)]
pub(super) fn line() -> io::Result<Line> {
    Line::at_port(
        std::net::TcpListener::bind(("127.0.0.1", 0))?
            .local_addr()?
            .port(),
    )
}

pub(super) const CPU_ARCHIVE: Asset<'static> = archive!(
    "llama-b12255-bin-win-cpu-x64.zip",
    24_931_718,
    "ec06d7b2f3fc4f7cff3e395e3e85c0de5f928b6a62a8647bbf85776351385597"
);
pub(super) const VULKAN_ARCHIVE: Asset<'static> = archive!(
    "llama-b12255-bin-win-vulkan-x64.zip",
    37_897_090,
    "12460d097486a06eb1c3b745194eb1436d315bcc23003a74a40a11e2721167c8"
);
