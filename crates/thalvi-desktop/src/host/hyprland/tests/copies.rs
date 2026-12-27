//! Manual copies and opt-in file paste.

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
    assert_eq!(host.copy("keep café", CopyKind::Requested), Ok(()));
    assert_eq!(host.copy("", CopyKind::Requested), Ok(()));
    assert_eq!(
        commands(&host),
        ["wl-copy --type text/plain;charset=utf-8 <keep café>"]
    );

    let clipboard = FakeClipboard::holding(Vec::new());
    let desktop = on(clipboard.clone(), |_, _| {
        panic!("a copy must never press keys")
    });
    desktop
        .copy_audio(Path::new("/run/user/café #1.wav"), None)
        .unwrap();
    assert_eq!(
        clipboard.formats(),
        [Format::new(
            "text/uri-list",
            b"file:///run/user/caf%C3%A9%20%231.wav\r\n".to_vec()
        )]
    );
}

#[tokio::test]
async fn a_held_back_dictation_is_marked_sensitive_and_a_requested_copy_is_not() {
    use crate::capture::{CaptureRequest, CaptureRoute};
    use crate::config::DesktopConfig;
    use crate::delivery::Delivery;
    use crate::engine::CaptureOutcome;
    use crate::metrics::Recorder;

    let clipboard = FakeClipboard::holding(vec![Format::text("mine")]);
    let delivery = Delivery::new(holding(
        clipboard.clone(),
        vec![row("0x1", 1, "kitty", 0)],
        "0x1",
    ));
    let recorder = Recorder::disabled();
    let config = DesktopConfig::from_json_str("{}").unwrap();
    let bound = delivery.bind(&recorder).await;
    // Unconfirmed lines are held back from a terminal, so they are only copied.
    let outcome = CaptureOutcome::Accepted(CaptureRequest {
        route: CaptureRoute::Paste,
        text: "one\ntwo".to_owned(),
    });
    delivery
        .finish(&outcome, &bound, &config, &recorder)
        .await
        .unwrap();
    assert_eq!(clipboard.formats(), dictated("one\ntwo"));
    assert!(
        !commands(delivery.host())
            .iter()
            .any(|command| command.contains("sendshortcut"))
    );

    delivery.copy_text(&recorder, "one\ntwo").await.unwrap();
    assert_eq!(clipboard.formats(), [Format::text("one\ntwo")]);
}

#[test]
fn audio_paste_requires_the_original_window_and_clipboard_offer() {
    let board = FakeClipboard::holding(Vec::new());
    let app = "firefox";
    let host = holding(board.clone(), vec![row("0x1", 1, app, 0)], "0x1");
    let bound = host.audio_target().unwrap().unwrap();
    let clip = Path::new("/clip.wav");
    for (address, pid, class, expected) in [
        ("0x1", 1, app, AudioDelivery::PasteRequested),
        ("0x2", 1, app, AudioDelivery::Copied),
        ("0x1", 2, app, AudioDelivery::Copied),
        ("0x1", 1, "kitty", AudioDelivery::Copied),
    ] {
        let desktop = holding(board.clone(), vec![row(address, pid, class, 0)], address);
        assert_eq!(
            desktop.audio_target().unwrap().as_ref() == Some(&bound),
            expected == AudioDelivery::PasteRequested
        );
        assert_eq!(desktop.copy_audio(clip, Some(&bound)), Ok(expected));
        let input: Vec<_> = commands(&desktop)
            .into_iter()
            .filter(|cmd| cmd.contains("dispatch") || cmd.starts_with("wtype"))
            .collect();
        if expected == AudioDelivery::PasteRequested {
            assert_eq!(
                input,
                ["hyprctl dispatch sendshortcut CTRL,code:55,address:0x1"]
            );
        } else {
            assert_eq!(input, Vec::<String>::new());
        }
        assert_eq!(
            board.formats(),
            [Format::new(
                "text/uri-list",
                b"file:///clip.wav\r\n".to_vec()
            )]
        );
    }
    for (reply, expected) in [
        (Ok("window missing".to_owned()), AudioDelivery::Copied),
        (
            Err(CommandError::TimedOut("hyprctl".to_owned())),
            AudioDelivery::CheckDraft,
        ),
    ] {
        let desktop = on(board.clone(), move |argv, _| {
            if argv.last().is_some_and(|s| s == "activewindow") {
                return Ok(row("0x1", 1, app, 0));
            }
            if argv.iter().any(|arg| arg == "sendshortcut") {
                return reply.clone();
            }
            Ok(String::new())
        });
        assert_eq!(desktop.copy_audio(clip, Some(&bound)), Ok(expected));
        assert_eq!(
            commands(&desktop)
                .iter()
                .filter(|cmd| cmd.contains("dispatch"))
                .count(),
            1
        );
    }
    let desktop = on(board.clone(), move |argv, _| {
        assert!(!argv.iter().any(|arg| arg == "dispatch"));
        if argv.last().is_some_and(|s| s == "activewindow") {
            board.copied(vec![Format::text("newer")]);
            return Ok(row("0x1", 1, app, 0));
        }
        Ok(String::new())
    });
    assert_eq!(
        desktop.copy_audio(clip, Some(&bound)),
        Err(HostError::NothingTyped(
            "The clipboard changed. Record again.".to_owned()
        ))
    );
}
