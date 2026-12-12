//! Copying files and text without sending keystrokes.

use super::*;

#[test]
fn nothing_is_pressed_when_the_text_cannot_be_put_on_the_clipboard() {
    let host = host(|argv, _| match argv[0].as_str() {
        "wl-copy" => Err(CommandError::NotInstalled("wl-copy".to_owned())),
        _ => Ok(String::new()),
    });
    assert_eq!(
        host.deliver(&window("0x1", 1, "a"), &paste("hi"), true),
        Err(HostError::Unsupported(
            "Desktop tool wl-copy is not installed. Nothing was pasted.".to_owned()
        ))
    );
    assert_eq!(
        commands(&host),
        ["wl-copy --type text/plain;charset=utf-8 <hi>"]
    );
}

#[test]
fn the_clipboard_gets_the_text_on_stdin_and_empty_text_leaves_it_alone() {
    let host = host(|_, _| Ok(String::new()));
    assert_eq!(host.copy("keep café"), Ok(()));
    assert_eq!(host.copy(""), Ok(()));
    assert_eq!(
        commands(&host),
        ["wl-copy --type text/plain;charset=utf-8 <keep café>"]
    );

    let clipboard = FakeClipboard::holding(Vec::new());
    let desktop = on(clipboard.clone(), |_, _| {
        panic!("a copy must never press keys")
    });
    desktop
        .copy_audio(Path::new("/run/user/café #1.wav"))
        .unwrap();
    assert_eq!(
        clipboard.formats(),
        [Format::new(
            "text/uri-list",
            b"file:///run/user/caf%C3%A9%20%231.wav\r\n".to_vec()
        )]
    );
}
