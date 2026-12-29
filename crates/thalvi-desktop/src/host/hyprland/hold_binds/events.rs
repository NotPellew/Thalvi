//! Ordered picker input and config reloads on Hyprland's event socket.

use std::io::{self, BufRead, BufReader};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use super::bind::ENTER;
use super::{CommandRunner, Shared, latest};
use crate::hold::{HoldChange, ListKey};

/// Hyprland's event stream, one line per event.
pub(in crate::host::hyprland) struct Events {
    pub(super) reader: Box<dyn BufRead + Send>,
    pub(super) picker: Option<Picker>,
    /// Ends a read that is waiting for the next event.
    pub(super) close: Box<dyn FnOnce() + Send>,
}

impl Events {
    pub(super) fn connect(socket: &Path) -> io::Result<Self> {
        Self::on(UnixStream::connect(socket)?)
    }

    pub(super) fn on(stream: UnixStream) -> io::Result<Self> {
        let closer = stream.try_clone()?;
        Ok(Self {
            picker: None,
            reader: Box::new(BufReader::new(stream)),
            close: Box::new(move || {
                let _ = closer.shutdown(Shutdown::Both);
            }),
        })
    }

    /// The event socket of the running Hyprland.
    pub(in crate::host::hyprland) fn system() -> io::Result<Self> {
        let var = |name: &str| {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, format!("{name} is not set"))
                })
        };
        Self::connect(
            &PathBuf::from(var("XDG_RUNTIME_DIR")?)
                .join("hypr")
                .join(var("HYPRLAND_INSTANCE_SIGNATURE")?)
                .join(".socket2.sock"),
        )
    }
}

pub(super) struct Picker {
    change: Box<dyn Fn(usize, HoldChange) + Send>,
    key: Box<dyn Fn(ListKey) + Send>,
    enter: Box<dyn Fn() + Send>,
}

impl Events {
    pub(in crate::host::hyprland) fn with_picker(
        mut self,
        change: impl Fn(usize, HoldChange) + Send + 'static,
        key: impl Fn(ListKey) + Send + 'static,
        enter: impl Fn() + Send + 'static,
    ) -> Self {
        self.picker = Some(Picker {
            change: Box::new(change),
            key: Box::new(key),
            enter: Box::new(enter),
        });
        self
    }
}

impl Picker {
    fn dispatch(&self, event: &str) {
        if let Some(row) = event
            .strip_prefix("thalvi-release-")
            .and_then(|row| row.parse().ok())
        {
            (self.change)(row, HoldChange::Up);
        } else if let Some(name) = event.strip_prefix("thalvi-list-")
            && let Some(key) = ListKey::ALL.into_iter().find(|key| key.name() == name)
        {
            (self.key)(key);
        } else if event == ENTER {
            (self.enter)();
        }
    }
}

/// Read navigation and release on one stream. Separate exec processes can reach the app in reverse.
pub(super) fn follow(
    mut events: impl BufRead,
    mut on_reload: impl FnMut(),
    mut on_picker: impl FnMut(&str),
) {
    // Event lines carry window titles, which need not be UTF-8.
    let mut line = Vec::new();
    loop {
        line.clear();
        match events.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {
                if line.starts_with(b"configreloaded>>") {
                    on_reload();
                } else if let Some(event) = line
                    .strip_prefix(b"custom>>")
                    .and_then(|s| s.strip_suffix(b"\n"))
                    && let Ok(event) = std::str::from_utf8(event)
                {
                    on_picker(event);
                }
            }
        }
    }
}

impl<R: CommandRunner> Shared<R> {
    pub(super) fn picker_event(&self, picker: &Picker, event: &str) {
        let watches = self.installed.watches();
        // A settings change can have two watches on the same socket events until the save ends.
        if let Some(bind) = self
            .binds
            .iter()
            .find(|bind| bind.dispatcher == "event" && bind.arg == event)
            && latest(&watches, &bind.key).any(|current| std::ptr::eq(current, bind))
        {
            picker.dispatch(event);
        }
    }
}
