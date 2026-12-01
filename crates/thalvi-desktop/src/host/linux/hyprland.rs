//! Hyprland's monitor query, used to put the kept overlay surface on the focused monitor.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

/// How long a monitor query waits for the compositor to answer.
const REPLY_WITHIN: Duration = Duration::from_millis(200);

#[derive(Deserialize)]
struct Monitor {
    name: String,
    focused: bool,
}

/// The focused monitor's name in a `j/monitors` reply, or `None` if it cannot be read.
fn focused_monitor(reply: &[u8]) -> Option<String> {
    let monitors: Vec<Monitor> = serde_json::from_slice(reply).ok()?;
    monitors
        .into_iter()
        .find(|monitor| monitor.focused)
        .map(|monitor| monitor.name)
}

/// Asks Hyprland which monitor has focus. A failure is reported as no answer: the caller then
/// uses the surface with no output, which Hyprland places on its focused monitor itself.
pub(super) fn focused() -> Option<String> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
    let signature = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    let path = Path::new(&runtime)
        .join("hypr")
        .join(signature)
        .join(".socket.sock");
    let mut stream = UnixStream::connect(path).ok()?;
    stream.set_read_timeout(Some(REPLY_WITHIN)).ok()?;
    stream.set_write_timeout(Some(REPLY_WITHIN)).ok()?;
    stream.write_all(b"j/monitors").ok()?;
    let mut reply = Vec::new();
    // Hyprland closes the connection after replying, so one bounded read gets the whole answer.
    stream.take(64 * 1024).read_to_end(&mut reply).ok()?;
    focused_monitor(&reply)
}

#[cfg(test)]
mod tests {
    use super::focused_monitor;

    #[test]
    fn focused_monitor_from_j_monitors_reply() {
        let cases = [
            (
                "the focused monitor's name among several outputs",
                br#"[{"id":1,"name":"DP-1","focused":false},{"id":2,"name":"headless-1","focused":true}]"#.as_slice(),
                Some("headless-1"),
            ),
            (
                "no output reports itself focused",
                br#"[{"id":1,"name":"DP-1","focused":false}]"#.as_slice(),
                None,
            ),
            (
                "a truncated reply is not a monitor list",
                br#"[{"id":1,"name":"DP-1","focused":"#.as_slice(),
                None,
            ),
        ];
        for (label, reply, expected) in cases {
            assert_eq!(focused_monitor(reply).as_deref(), expected, "{label}");
        }
    }
}
