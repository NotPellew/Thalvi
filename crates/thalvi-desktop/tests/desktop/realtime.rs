//! A recognizer reached directly speaks Meta's realtime ASR protocol to a local fake; no Thalvi server runs.

#![cfg(test)]

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use thalvi_desktop::entries::Realtime;
use thalvi_desktop::frame::FRAME_SAMPLES;
use thalvi_desktop::metrics::{RecordKinds, Recorder};
use thalvi_desktop::phrases::{WordList, realtime_boosts};
use thalvi_desktop::realtime::RealtimeRecognizer;
use thalvi_desktop::recognizer::{
    ConnectFailure, FinalTranscript, Recognizer, RecognizerError, RecognizerEvent,
    RecognizerSession, UPSAMPLED_SAMPLES,
};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

const WAIT: Duration = Duration::from_secs(5);
const KEY: &str = "sk-direct-secret";

fn fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../../thalvi-asr/fixtures/wire-format.json"
    ))
    .unwrap()
}

fn shape(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, item)| (key.clone(), shape(item)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(shape).collect()),
        Value::String(_) => json!("string"),
        Value::Number(_) => json!("number"),
        Value::Bool(_) => json!("bool"),
        Value::Null => json!("null"),
    }
}

fn recognizer(address: &str, phrases: &[&str]) -> RealtimeRecognizer {
    let list = WordList::new(phrases.iter().map(ToString::to_string).collect()).expect("list");
    RealtimeRecognizer::new(
        "Cybrex2",
        &Realtime::new(address, "nemotron", KEY.to_owned()).expect("entry"),
        &list,
    )
}

fn text(value: &Value) -> Message {
    Message::Text(value.to_string().into())
}

fn scored_final(fixture: &Value) -> RecognizerEvent {
    let text = fixture["transcript"].as_str().expect("transcript");
    let scores = fixture["words"]
        .as_array()
        .expect("words")
        .iter()
        .map(|word| word["confidence"].as_f64().expect("confidence"));
    RecognizerEvent::Final(FinalTranscript::scored(text, scores).expect("one score per word"))
}

/// Serves one connection with `script` and returns its address.
async fn serve<F, Fut>(script: F) -> String
where
    F: FnOnce(tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = format!("ws://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        script(
            tokio_tungstenite::accept_async(stream)
                .await
                .expect("upgrade"),
        )
        .await;
    });
    address
}

/// Serves one connection that reads the request, sends `frames`, then holds the socket open.
async fn answers(frames: Vec<Message>) -> String {
    serve(move |mut socket| async move {
        socket.next().await.unwrap().unwrap();
        for frame in frames {
            socket.send(frame).await.unwrap();
        }
        while socket.next().await.is_some() {}
    })
    .await
}

/// An address that refuses connections while the socket lives: bound but not listening, so no
/// other listener can take its port.
fn refusing() -> (tokio::net::TcpSocket, String) {
    let socket = tokio::net::TcpSocket::new_v4().expect("socket");
    #[expect(clippy::disallowed_methods, reason = "the test keeps it open")]
    socket
        .bind("127.0.0.1:0".parse().expect("address"))
        .expect("bind");
    let address = format!("ws://{}", socket.local_addr().expect("address"));
    (socket, address)
}

#[tokio::test]
async fn a_recognizer_is_used_directly_with_its_key_model_word_list_audio_and_events() {
    let wire = fixture();
    let server = &wire["serverToClient"];
    let client = &wire["clientToServer"];
    let handshake = text(&server["handshake"]);
    let events = [
        "speechStart",
        "transcript",
        "speechComplete",
        "speechCompleteWords",
        "error",
    ]
    .map(|name| text(&server[name]));
    let (seen_tx, mut seen) = tokio::sync::mpsc::unbounded_channel();
    let address = serve(move |mut socket| async move {
        let init: Value =
            serde_json::from_str(socket.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
        seen_tx.send(init).unwrap();
        socket.send(handshake).await.unwrap();
        let phrases = socket.next().await.unwrap().unwrap();
        seen_tx
            .send(serde_json::from_str(phrases.to_text().unwrap()).unwrap())
            .unwrap();
        let audio = socket.next().await.unwrap().unwrap().into_data();
        seen_tx.send(json!({"audio_bytes": audio.len()})).unwrap();
        for event in events {
            socket.send(event).await.unwrap();
        }
        let end = socket.next().await.unwrap().unwrap();
        seen_tx
            .send(serde_json::from_str(end.to_text().unwrap()).unwrap())
            .unwrap();
    })
    .await;

    let recognizer = recognizer(&address, &["Cybrex2", "Thalvi"]);
    let mut session = tokio::time::timeout(WAIT, recognizer.connect())
        .await
        .expect("connects")
        .expect("ready");
    session
        .send_frame(&[100; FRAME_SAMPLES])
        .await
        .expect("send");
    let mut next = async || {
        tokio::time::timeout(WAIT, session.next_event())
            .await
            .expect("event")
    };
    let partial = server["transcript"]["transcript"]
        .as_str()
        .expect("transcript");
    assert_eq!(next().await, Ok(RecognizerEvent::Partial(partial.into())));
    let transcript = server["speechComplete"]["transcript"]
        .as_str()
        .expect("transcript");
    assert_eq!(next().await, Ok(RecognizerEvent::Final(transcript.into())));
    assert_eq!(
        next().await,
        Ok(scored_final(&server["speechCompleteWords"])),
        "the final carries the fixture's word scores"
    );
    let failed = next().await.unwrap_err();
    assert_eq!(
        failed.to_string(),
        format!(
            "The speech server \"Cybrex2\" at {address} reported a problem: {}",
            server["error"]["message"].as_str().expect("message")
        ),
        "the entry is named"
    );
    session.close().await;

    let init = seen.recv().await.unwrap();
    assert_eq!(
        shape(&init),
        shape(&client["sessionRequest"]),
        "the session request has the fixture's shape"
    );
    assert_eq!(
        init["authorization"]["accessToken"],
        format!("Bearer {KEY}")
    );
    assert_eq!(init["model"], "nemotron");
    assert_eq!(init["audioEncoding"], "PCM_24KHZ");
    assert_eq!(init["mode"], "ENDPOINTING");
    let phrases = seen.recv().await.unwrap();
    assert_eq!(
        shape(&phrases),
        shape(&client["phrases"]),
        "the word list message has the fixture's shape"
    );
    assert_eq!(phrases["type"], client["phrases"]["type"]);
    assert_eq!(phrases["phrases"], json!(["Cybrex2", "Thalvi"]));
    assert_eq!(
        seen.recv().await.unwrap(),
        json!({"audio_bytes": UPSAMPLED_SAMPLES * 2})
    );
    assert_eq!(
        seen.recv().await.unwrap(),
        client["endStream"],
        "the end-of-stream message matches the fixture"
    );
}

#[tokio::test]
async fn a_recognizer_that_does_not_announce_boosting_never_sees_the_word_list() {
    let address = serve(|mut socket| async move {
        socket.next().await.unwrap().unwrap();
        socket.send(text(&json!({"sessionId": "s"}))).await.unwrap();
        let next = socket.next().await.unwrap().unwrap();
        assert!(
            next.is_binary(),
            "the first thing after the handshake is audio: {next:?}"
        );
    })
    .await;
    let mut session = recognizer(&address, &["Cybrex2"])
        .connect()
        .await
        .expect("ready");
    session.send_frame(&[1; FRAME_SAMPLES]).await.expect("send");
    session.close().await;
}

#[tokio::test]
async fn a_failed_entry_says_which_one_and_never_shows_its_key() {
    let hangs_up = answers(vec![Message::Close(None)]).await;
    let forbids = answers(vec![Message::Close(Some(CloseFrame {
        code: CloseCode::Policy,
        reason: "Not allowed.".into(),
    }))])
    .await;
    let wire = fixture();
    let handshake_error = &wire["serverToClient"]["handshakeError"];
    let rejects = answers(vec![text(handshake_error)]).await;
    let babbles = answers(vec![text(&json!({"hello": true}))]).await;
    let not_json = answers(vec![Message::text("welcome")]).await;
    let binary = answers(vec![Message::binary(vec![1, 2])]).await;
    let silent = answers(vec![]).await;
    let vanishes = serve(|mut socket| async move {
        socket.next().await.unwrap().unwrap();
    })
    .await;

    let (_unused, closed_port) = refusing();
    let mut errors = Vec::new();
    for address in [
        &closed_port,
        &hangs_up,
        &forbids,
        &rejects,
        &babbles,
        &not_json,
        &binary,
        &vanishes,
        &silent,
    ] {
        let direct = recognizer(address, &[]);
        let connecting = direct.connect();
        let error = if address == &silent {
            // Paused only here: Windows refuses a closed port after about two seconds of real time.
            tokio::time::pause();
            let (error, ()) =
                tokio::join!(connecting, tokio::time::advance(Duration::from_secs(11)));
            error.err().expect("connect fails")
        } else {
            tokio::time::timeout(WAIT, connecting)
                .await
                .expect("finishes")
                .err()
                .expect("connect fails")
        };
        errors.push((address.clone(), error));
    }
    assert!(matches!(
        &errors[0].1,
        RecognizerError::Unreachable {
            reason: ConnectFailure::Refused,
            ..
        }
    ));
    assert!(
        matches!(&errors[1].1, RecognizerError::Dropped { .. }),
        "{:?}",
        errors[1].1
    );
    assert!(
        matches!(&errors[2].1, RecognizerError::Reported { message, .. } if message.contains("Not allowed.")),
        "{:?}",
        errors[2].1
    );
    assert!(
        matches!(&errors[3].1, RecognizerError::Reported { message, .. } if message == handshake_error["message"].as_str().expect("message")),
        "the refusal is the recognizer's own words: {:?}",
        errors[3].1
    );
    for (_, error) in &errors[4..7] {
        assert!(
            matches!(error, RecognizerError::NotUnderstood { .. }),
            "{error:?}"
        );
    }
    assert!(
        matches!(&errors[7].1, RecognizerError::Dropped { .. }),
        "a connection cut without a close frame is a drop: {:?}",
        errors[7].1
    );
    let silent_words = errors[8].1.to_string();
    assert!(
        silent_words.contains("did not answer in time"),
        "a server that stays silent is a timeout: {silent_words}"
    );
    for (address, error) in &errors {
        let words = error.to_string();
        assert!(words.contains("\"Cybrex2\""), "{words}");
        assert!(words.contains(address), "{words}");
        assert!(!words.contains(KEY) && !format!("{error:?}").contains(KEY));
    }
}

#[tokio::test]
async fn a_session_that_breaks_mid_stream_says_why_and_never_hangs() {
    // What the fake sends after the handshake, and whether it then drops the connection.
    let rows = [
        (
            "a binary frame is skipped",
            vec![
                Message::binary(vec![1]),
                text(&json!({"type": "transcript", "transcript": "ok"})),
            ],
            false,
        ),
        (
            "a policy close is the entry's own refusal",
            vec![Message::Close(Some(CloseFrame {
                code: CloseCode::Policy,
                reason: "Key revoked.".into(),
            }))],
            false,
        ),
        (
            "another close is a drop",
            vec![Message::Close(Some(CloseFrame {
                code: CloseCode::Away,
                reason: "".into(),
            }))],
            false,
        ),
        ("a connection cut without a close frame", vec![], true),
        (
            "an event that is not JSON",
            vec![Message::text("{oops")],
            false,
        ),
        (
            "an event of more than 1 MiB",
            vec![text(
                &json!({"type": "transcript", "transcript": "x".repeat(1024 * 1024)}),
            )],
            false,
        ),
    ];
    for (how, frames, hangs_up) in rows {
        let address = serve(move |mut socket| async move {
            socket.next().await.unwrap().unwrap();
            socket.send(text(&json!({"sessionId": "s"}))).await.unwrap();
            for frame in frames {
                // The reader may hang up before it has taken a frame it refuses.
                let _ = socket.send(frame).await;
            }
            if !hangs_up {
                while socket.next().await.is_some() {}
            }
        })
        .await;
        let mut session = tokio::time::timeout(WAIT, recognizer(&address, &[]).connect())
            .await
            .expect("connects")
            .expect("ready");
        let heard = tokio::time::timeout(WAIT, session.next_event())
            .await
            .unwrap_or_else(|_| panic!("{how}: hangs"));
        match how {
            "a binary frame is skipped" => {
                assert_eq!(heard, Ok(RecognizerEvent::Partial("ok".into())), "{how}");
            }
            "a policy close is the entry's own refusal" => assert!(
                matches!(&heard, Err(RecognizerError::Reported { message, .. }) if message.contains("Key revoked.")),
                "{how}: {heard:?}"
            ),
            "an event that is not JSON" | "an event of more than 1 MiB" => assert!(
                matches!(heard, Err(RecognizerError::NotUnderstood { .. })),
                "{how}: {heard:?}"
            ),
            _ => assert!(
                matches!(heard, Err(RecognizerError::Dropped { .. })),
                "{how}: {heard:?}"
            ),
        }
        session.close().await;
    }
}

#[tokio::test]
async fn asking_a_recognizer_about_its_word_list_says_what_it_found_and_records_the_check() {
    let announces = answers(vec![text(
        &json!({"sessionId": "s", "phraseBoosting": true}),
    )])
    .await;
    let plain = answers(vec![text(&json!({"sessionId": "s"}))]).await;
    let refuses = answers(vec![text(&json!({"type": "error", "message": "Bad key."}))]).await;
    let babbles = answers(vec![text(&json!({"hello": true}))]).await;
    let silent = answers(vec![]).await;
    let never_upgrades = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let unanswered = format!("ws://{}", never_upgrades.local_addr().expect("address"));
    let (_unused, closed_port) = refusing();

    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("realtime-word-list");
    let _ = std::fs::remove_dir_all(&dir);
    let recorder = Recorder::in_dir(
        RecordKinds {
            metrics: true,
            text: false,
            audio: false,
        },
        &dir,
    )
    .expect("recorder");
    let rows = [
        (&announces, Ok(true)),
        (&plain, Ok(false)),
        (
            &refuses,
            Err(format!(
                "The recognizer at {refuses} refused the session when Thalvi asked about a word list: Bad key."
            )),
        ),
        (
            &babbles,
            Err(format!(
                "The recognizer at {babbles} answered something Thalvi did not understand when asked about a word list."
            )),
        ),
        (
            &closed_port,
            Err(format!(
                "Thalvi could not reach the recognizer at {closed_port} to ask about a word list."
            )),
        ),
        (
            &silent,
            Err(format!(
                "The recognizer at {silent} did not answer in time when Thalvi asked about a word list."
            )),
        ),
        (
            &unanswered,
            Err(format!(
                "The recognizer at {unanswered} did not answer in time when Thalvi asked about a word list."
            )),
        ),
    ];
    for (address, expected) in rows {
        let realtime = Realtime::new(address, "nemotron", KEY.to_owned()).expect("entry");
        let metrics = recorder.metrics();
        if address == &silent {
            // Paused only from here: Windows refuses a closed port after about two seconds of real time.
            tokio::time::pause();
        }
        let got = tokio::time::timeout(
            Duration::from_secs(11),
            realtime_boosts(&realtime, &metrics),
        )
        .await
        .unwrap_or_else(|_| panic!("{address}: no result within 11 s"));
        assert_eq!(got, expected, "{address}");
    }
    recorder.finish().await;
    let written = std::fs::read_to_string(dir.join("metrics.jsonl")).expect("metrics");
    let checks: Vec<Value> = written
        .lines()
        .map(|line| serde_json::from_str(line).expect("a metric line"))
        .collect();
    assert_eq!(
        checks
            .iter()
            .map(|line| (
                line["event"].as_str().unwrap(),
                line["outcome"].as_str().unwrap(),
                line["call"].as_str().unwrap()
            ))
            .collect::<Vec<_>>(),
        [
            ("desktop_word_list", "ok", "check"),
            ("desktop_word_list", "ok", "check"),
            ("desktop_word_list", "error", "check"),
            ("desktop_word_list", "error", "check"),
            ("desktop_word_list", "error", "check"),
            ("desktop_word_list", "timeout", "check"),
            ("desktop_word_list", "timeout", "check"),
        ]
    );
    assert!(checks.iter().all(|line| line["duration_ms"].is_number()));
    assert!(!written.contains(KEY));
}
