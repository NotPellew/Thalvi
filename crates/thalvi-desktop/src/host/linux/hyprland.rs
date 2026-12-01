//! Hyprland's monitor query, used to put the kept overlay surface on the focused monitor.

/// The focused monitor's name in a `j/monitors` reply, or `None` if it cannot be read.
pub(super) fn focused_monitor(reply: &[u8]) -> Option<String> {
    let _ = reply;
    None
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
            assert_eq!(
                focused_monitor(reply).as_deref(),
                expected,
                "{label}"
            );
        }
    }
}
