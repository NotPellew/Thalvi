//! Copying files and text without sending keystrokes.

use super::*;

#[test]
fn dictation_waits_on_the_clipboard_without_any_key_or_focus_command() {
    let host = host(|_, _| Ok(String::new()));
    assert_eq!(host.capture_target(), Ok(Target::Clipboard));
    assert_eq!(Target::Clipboard.to_string(), "the clipboard");
    for enter in [false, true] {
        assert_eq!(
            host.deliver(&Target::Clipboard, &typed("café 👋 --help"), enter),
            Ok(Delivered::OnClipboard)
        );
    }
    assert_eq!(clipboard(&host), ["café 👋 --help", "café 👋 --help"]);
    assert_eq!(
        host.run.commands(),
        Vec::<String>::new(),
        "no tool runs: no wl-copy, no key, no focus"
    );
}

#[test]
fn copying_sets_text_or_a_recording_on_the_clipboard_and_empty_text_leaves_it_alone() {
    let host = host(|_, _| Ok(String::new()));
    host.copy("kept", CopyKind::Requested).unwrap();
    host.copy("", CopyKind::Requested).unwrap();
    assert_eq!(
        host.copy_audio(Path::new("/a clip.wav"), None),
        Ok(AudioDelivery::Copied)
    );
    assert_eq!(clipboard(&host), ["kept", "file:///a%20clip.wav"]);
}

#[test]
fn a_clipboard_that_cannot_be_set_or_text_that_is_empty_is_a_typed_reason() {
    let refused = HostError::NothingTyped("The clipboard did not answer.".to_owned());
    let refusing = host_with(
        FakeToolkit {
            refuse: Some(refused.clone()),
            ..FakeToolkit::default()
        },
        |_, _| Ok(String::new()),
    );
    assert_eq!(
        refusing.deliver(&Target::Clipboard, &typed("hi"), false),
        Err(refused)
    );
    let nothing = host(|_, _| Ok(String::new()));
    assert_eq!(
        nothing.deliver(&Target::Clipboard, &typed(""), true),
        Err(HostError::Unsupported(
            "There is no text to copy, and Thalvi cannot press Enter on GNOME Wayland.".to_owned()
        ))
    );
    assert_eq!(clipboard(&nothing), Vec::<String>::new());
}
