//! An OpenAI-compatible entry sends the capture in its request kind, reads each kind of reply, tells the user what failed and records its latency.

#![cfg(test)]

use std::path::Path;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::response::Response;
use base64::Engine;
use serde_json::{Value, json};
use thalvi_desktop::frame::FRAME_SAMPLES;
use thalvi_desktop::metrics::{RecordKinds, Recorder};
use thalvi_desktop::openai_live::OpenAiRecognizer;
use thalvi_desktop::phrases::WordList;
use thalvi_desktop::recognizer::{
    Recognizer, RecognizerError, RecognizerEvent, RecognizerSession, TranscriptionFailure,
};
use thalvi_desktop::secondary::{Language, LiveRequest, OpenAiLive, SecondaryStt};
use tokio::net::TcpListener;

/// What the fake server answers.
#[derive(Clone)]
enum Reply {
    Answer(u16, &'static str, String),
    /// Takes the request and never answers.
    Silence,
}

/// What the fake server was asked.
struct Asked {
    path: String,
    authorization: Option<String>,
    accept: Option<String>,
    body: Vec<u8>,
}

impl Asked {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("a JSON body")
    }

    /// The multipart text field `name`.
    fn field(&self, name: &str) -> Option<String> {
        let body = String::from_utf8_lossy(&self.body);
        let (_, rest) = body.split_once(&format!("name=\"{name}\"\r\n\r\n"))?;
        rest.split_once("\r\n").map(|(value, _)| value.to_owned())
    }
}

async fn answer(
    reply: Reply,
    asked_tx: tokio::sync::mpsc::UnboundedSender<Asked>,
    request: Request,
) -> Response {
    let (authorization, accept) = {
        let header = |name: header::HeaderName| {
            request
                .headers()
                .get(name)
                .map(|value| value.to_str().expect("text").to_owned())
        };
        (header(header::AUTHORIZATION), header(header::ACCEPT))
    };
    let path = request.uri().path().to_owned();
    let body = to_bytes(request.into_body(), usize::MAX)
        .await
        .expect("body");
    let _ = asked_tx.send(Asked {
        path,
        authorization,
        accept,
        body: body.to_vec(),
    });
    match reply {
        Reply::Answer(status, content_type, body) => Response::builder()
            .status(StatusCode::from_u16(status).expect("status"))
            .header(header::CONTENT_TYPE, content_type)
            .body(Body::from(body))
            .expect("response"),
        Reply::Silence => std::future::pending().await,
    }
}

async fn serve(reply: Reply) -> (String, tokio::sync::mpsc::UnboundedReceiver<Asked>) {
    let (asked_tx, asked) = tokio::sync::mpsc::unbounded_channel();
    let app = Router::new()
        .fallback(move |request: Request| answer(reply.clone(), asked_tx.clone(), request));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = format!("http://{}/v1", listener.local_addr().expect("address"));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (address, asked)
}

fn live(address: &str, request: LiveRequest, key: &str, language: &str) -> OpenAiLive {
    OpenAiLive {
        settings: SecondaryStt::new(address, "whisper-1", key.to_owned()).expect("settings"),
        request,
        language: Language::parse(language).expect("language"),
    }
}

/// What one capture of the entry gave the user.
struct Heard {
    partials: Vec<String>,
    outcome: Result<String, RecognizerError>,
    language: Option<Language>,
}

/// Dictates `frames` frames to `entry`, recording its metrics under `dir`, and returns the metric lines.
async fn dictate(
    entry: OpenAiLive,
    words: &[&str],
    frames: usize,
    dir: std::path::PathBuf,
) -> (Heard, Vec<Value>) {
    let recorder = Recorder::in_dir(
        RecordKinds {
            metrics: true,
            text: false,
            audio: false,
        },
        &dir,
    )
    .expect("recorder");
    let words = WordList::new(words.iter().map(|word| (*word).to_owned()).collect()).expect("list");
    let recognizer = OpenAiRecognizer::new(
        "Cloud",
        entry,
        reqwest::Client::new(),
        recorder.metrics(),
        &words,
    );
    let mut session = recognizer.connect().await.expect("connects");
    for _ in 0..frames {
        session
            .send_frame(&[100; FRAME_SAMPLES])
            .await
            .expect("send");
    }
    session.finish_audio().await.expect("finish");
    let mut partials = Vec::new();
    let outcome = loop {
        match session.next_event().await {
            Ok(RecognizerEvent::Partial(text)) => partials.push(text),
            Ok(RecognizerEvent::Final(text)) => break Ok(text),
            Ok(RecognizerEvent::Ended) => {}
            Err(error) => break Err(error),
        }
    };
    let language = session.language();
    session.close().await;
    recorder.finish().await;
    let written = std::fs::read_to_string(dir.join("metrics.jsonl")).expect("metrics");
    let lines = written
        .lines()
        .map(|line| serde_json::from_str(line).expect("a metric line"))
        .collect();
    (
        Heard {
            partials,
            outcome,
            language,
        },
        lines,
    )
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("openai-live-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn events(lines: &[Value], name: &str) -> Vec<Value> {
    lines
        .iter()
        .filter(|line| line["event"] == name)
        .cloned()
        .collect()
}

const STREAM: &str = "text/event-stream";
const JSON: &str = "application/json";

fn delta(text: &str) -> String {
    format!(
        "data: {}\n\n",
        json!({"type": "transcript.text.delta", "delta": text})
    )
}

/// (case, content type, what the server sends, the previews, the final text, the language)
type UploadRow = (
    &'static str,
    &'static str,
    String,
    Vec<&'static str>,
    &'static str,
    Option<&'static str>,
);

fn upload_rows() -> Vec<UploadRow> {
    let done = format!(
        "data: {}\n\n",
        json!({"type": "transcript.text.done", "text": "Hello, world.", "language": "german"})
    );
    vec![
        (
            "plain JSON",
            JSON,
            r#"{"text": "Hello, world.", "language": "english"}"#.to_owned(),
            vec![],
            "Hello, world.",
            Some("en"),
        ),
        (
            "deltas then the finished text",
            STREAM,
            format!("{}{}{done}", delta("Hel"), delta("lo")),
            vec!["Hel", "Hello"],
            "Hello, world.",
            Some("de"),
        ),
        (
            "deltas then [DONE]",
            STREAM,
            format!("{}{}data: [DONE]\n\n", delta("Hel"), delta("lo")),
            vec!["Hel", "Hello"],
            "Hello",
            None,
        ),
        (
            "events without a space after the colon, and an empty one",
            STREAM,
            r#"data:{"type":"transcript.text.delta","delta":"Hel"}

data:

data:{"type":"transcript.text.delta","delta":"lo"}

data:[DONE]

"#
            .to_owned(),
            vec!["Hel", "Hello"],
            "Hello",
            None,
        ),
        (
            "untyped segments are joined with a space",
            STREAM,
            "data: {\"text\": \"Hello\"}\n\ndata: {\"text\": \"world.\"}\n\ndata: [DONE]\n\n"
                .to_owned(),
            vec!["Hello", "Hello world."],
            "Hello world.",
            None,
        ),
        (
            "a stream that ends without [DONE]",
            STREAM,
            delta("Hel"),
            vec!["Hel"],
            "Hel",
            None,
        ),
        (
            "comments and events of other types are ignored",
            STREAM,
            format!(
                ": ping\n\ndata: {{\"type\": \"other\", \"delta\": \"x\"}}\n\n{}data: [DONE]\n\n",
                delta("Hel")
            ),
            vec!["Hel"],
            "Hel",
            None,
        ),
    ]
}

#[tokio::test]
async fn a_transcriptions_upload_carries_its_options_and_each_kind_of_reply_is_read() {
    for (how, content_type, body, partials, text, language) in upload_rows() {
        let (address, mut asked) = serve(Reply::Answer(200, content_type, body)).await;
        let entry = live(&address, LiveRequest::Transcriptions, "sk-secret", "de");
        let (heard, _) = dictate(entry, &["Qwen", "Cybrex2"], 1, scratch("upload")).await;
        assert_eq!(heard.partials, partials, "{how}");
        assert_eq!(heard.outcome.expect("heard"), text, "{how}");
        assert_eq!(
            heard
                .language
                .map(|language| language.to_string())
                .as_deref(),
            language,
            "{how}"
        );
        let asked = asked.recv().await.expect("asked");
        assert_eq!(asked.path, "/v1/audio/transcriptions", "{how}");
        assert_eq!(
            asked.authorization.as_deref(),
            Some("Bearer sk-secret"),
            "{how}"
        );
        assert_eq!(
            asked.accept.as_deref(),
            Some("text/event-stream, application/json"),
            "{how}"
        );
        assert_eq!(asked.field("model").as_deref(), Some("whisper-1"), "{how}");
        assert_eq!(asked.field("stream").as_deref(), Some("true"), "{how}");
        assert_eq!(asked.field("language").as_deref(), Some("de"), "{how}");
        assert_eq!(
            asked.field("prompt").as_deref(),
            Some("Qwen, Cybrex2"),
            "{how}"
        );
    }

    let (address, mut asked) =
        serve(Reply::Answer(200, JSON, r#"{"text": "Hi."}"#.to_owned())).await;
    let entry = live(&address, LiveRequest::Transcriptions, "", "");
    let (heard, _) = dictate(entry, &[], 1, scratch("upload")).await;
    assert_eq!(heard.outcome.expect("heard"), "Hi.");
    let asked = asked.recv().await.expect("asked");
    assert_eq!(
        asked.authorization, None,
        "an entry without a key sends none"
    );
    assert_eq!(asked.field("language"), None);
    assert_eq!(asked.field("prompt"), None);
}

#[tokio::test]
async fn a_chat_entry_sends_the_capture_as_audio_and_reads_the_message_or_fails_loudly() {
    let reply = |message: Value| {
        json!({"choices": [{"message": message}], "language": "French"}).to_string()
    };
    let rows = [
        (
            "text",
            reply(json!({"content": "Bonjour."})),
            Some("Bonjour."),
        ),
        ("null content", reply(json!({"content": null})), None),
        (
            "array content",
            reply(json!({"content": [{"type": "text", "text": "x"}]})),
            None,
        ),
        ("no choices", json!({"choices": []}).to_string(), None),
        ("not JSON", "<html>".to_owned(), None),
    ];
    for (how, body, text) in rows {
        let (address, mut asked) = serve(Reply::Answer(200, JSON, body)).await;
        let entry = live(&address, LiveRequest::Chat, "sk-secret", "fr");
        let (heard, _) = dictate(entry, &["Qwen", "Cybrex2"], 1, scratch("chat")).await;
        match (text, heard.outcome) {
            (Some(text), outcome) => {
                assert_eq!(outcome.expect("heard"), text, "{how}");
                assert_eq!(
                    heard.language.map(|l| l.to_string()).as_deref(),
                    Some("fr"),
                    "{how}"
                );
            }
            (None, Err(RecognizerError::Transcription { failure, .. })) => {
                assert_eq!(failure, TranscriptionFailure::BadReply, "{how}");
            }
            (None, outcome) => panic!("{how}: expected an unreadable reply, got {outcome:?}"),
        }
        let asked = asked.recv().await.expect("asked");
        assert_eq!(asked.path, "/v1/chat/completions", "{how}");
        assert_eq!(
            asked.authorization.as_deref(),
            Some("Bearer sk-secret"),
            "{how}"
        );
        let request = asked.json();
        assert_eq!(request["model"], "whisper-1", "{how}");
        assert_eq!(request["language"], "fr", "{how}");
        assert_eq!(
            request["messages"][0],
            json!({"role": "system", "content": "Qwen, Cybrex2"}),
            "{how}"
        );
        let audio = &request["messages"][1]["content"][0];
        assert_eq!(audio["type"], "input_audio", "{how}");
        assert_eq!(audio["input_audio"]["format"], "wav", "{how}");
        let wav = base64::engine::general_purpose::STANDARD
            .decode(audio["input_audio"]["data"].as_str().expect("data"))
            .expect("base64");
        assert_eq!(&wav[..4], b"RIFF", "{how}");
    }

    let (address, mut asked) =
        serve(Reply::Answer(200, JSON, reply(json!({"content": "Hi."})))).await;
    let entry = live(&address, LiveRequest::Chat, "", "");
    dictate(entry, &[], 1, scratch("chat"))
        .await
        .0
        .outcome
        .expect("heard");
    let asked = asked.recv().await.expect("asked");
    assert_eq!(asked.authorization, None);
    let request = asked.json();
    assert_eq!(request["language"], Value::Null);
    assert_eq!(
        request["messages"].as_array().map(Vec::len),
        Some(1),
        "no word list, no system message"
    );
}

/// (case, what the server does, how it is classified, what the user reads after the entry's name)
type FailureRow = (&'static str, Reply, TranscriptionFailure, String);

fn failure_rows() -> Vec<FailureRow> {
    let check = "Nothing was delivered. Check the address and API key under Settings → Providers.";
    vec![
        (
            "unauthorized",
            Reply::Answer(401, JSON, String::new()),
            TranscriptionFailure::HttpStatus,
            format!("returned HTTP 401. {check}"),
        ),
        (
            "server error",
            Reply::Answer(500, JSON, String::new()),
            TranscriptionFailure::HttpStatus,
            format!("returned HTTP 500. {check}"),
        ),
        (
            "unreadable JSON",
            Reply::Answer(200, JSON, "no".to_owned()),
            TranscriptionFailure::BadReply,
            format!("returned an unreadable transcription. {check}"),
        ),
        (
            "no text",
            Reply::Answer(200, JSON, "{}".to_owned()),
            TranscriptionFailure::BadReply,
            format!("returned an unreadable transcription. {check}"),
        ),
        (
            "broken stream event",
            Reply::Answer(200, STREAM, "data: {oops\n\n".to_owned()),
            TranscriptionFailure::BadReply,
            format!("returned an unreadable transcription. {check}"),
        ),
        (
            "nobody listening",
            Reply::Silence,
            TranscriptionFailure::Unreachable,
            format!("could not be reached. {check}"),
        ),
        (
            "no answer",
            Reply::Silence,
            TranscriptionFailure::Timeout,
            format!("took too long to transcribe this capture. {check}"),
        ),
    ]
}

#[tokio::test]
async fn a_failed_upload_tells_the_user_what_to_check_and_every_call_records_its_outcome() {
    let (closed, _) = serve(Reply::Silence).await;
    // Bound but not listening: connections are refused, and no other listener can take the port.
    let reserved = tokio::net::TcpSocket::new_v4().expect("socket");
    reserved
        .bind("127.0.0.1:0".parse().expect("address"))
        .expect("bind");
    let refused = format!("http://{}/v1", reserved.local_addr().expect("address"));
    for (how, reply, failure, message) in failure_rows() {
        let address = match how {
            "nobody listening" => refused.clone(),
            "no answer" => {
                tokio::time::pause();
                closed.clone()
            }
            _ => serve(reply).await.0,
        };
        let entry = live(&address, LiveRequest::Transcriptions, "", "");
        let (heard, lines) = dictate(entry, &[], 1, scratch("failed")).await;
        if how == "no answer" {
            tokio::time::resume();
        }
        let Err(RecognizerError::Transcription {
            failure: got,
            message: said,
        }) = heard.outcome
        else {
            panic!("{how}: expected a transcription failure");
        };
        assert_eq!(got, failure, "{how}");
        assert_eq!(
            said,
            format!("The speech server \"Cloud\" at {address} {message}"),
            "{how}"
        );
        let calls = events(&lines, "desktop_live_stt");
        assert_eq!(calls.len(), 1, "{how}");
        assert_eq!(calls[0]["outcome"], "error", "{how}");
        assert!(
            events(&lines, "desktop_live_stt_first_text").is_empty(),
            "{how}: no text, no first text"
        );
    }

    let body = format!("{}{}data: [DONE]\n\n", delta("Hel"), delta("lo"));
    let (address, _) = serve(Reply::Answer(200, STREAM, body)).await;
    let (heard, lines) = dictate(
        live(&address, LiveRequest::Transcriptions, "", ""),
        &[],
        1,
        scratch("recorded"),
    )
    .await;
    heard.outcome.expect("heard");
    assert_eq!(
        events(&lines, "desktop_live_stt_delta").len(),
        2,
        "one line per preview"
    );
    let first = events(&lines, "desktop_live_stt_first_text");
    assert_eq!(first.len(), 1, "the first text is recorded once");
    assert!(first[0]["duration_ms"].is_number());
    let call = events(&lines, "desktop_live_stt");
    assert_eq!(call.len(), 1);
    assert_eq!(call[0]["outcome"], "ok");
    assert_eq!(call[0]["model"], "whisper-1");
    assert_eq!(call[0]["request"], "transcriptions");
    assert_eq!(call[0]["deltas"], 2);
    assert!(call[0]["duration_ms"].is_number());
}

/// A server that records the request, then answers after `delay` on the fake clock.
async fn serve_metered(
    body: String,
    delay: std::time::Duration,
) -> (String, tokio::sync::mpsc::UnboundedReceiver<()>) {
    let (seen_tx, seen) = tokio::sync::mpsc::unbounded_channel();
    let app = Router::new().fallback(move |request: Request| {
        let seen_tx = seen_tx.clone();
        let body = body.clone();
        async move {
            let _ = to_bytes(request.into_body(), usize::MAX)
                .await
                .expect("body");
            let _ = seen_tx.send(());
            tokio::time::sleep(delay).await;
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, JSON)
                .body(Body::from(body))
                .expect("response")
        }
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = format!("http://{}/v1", listener.local_addr().expect("address"));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (address, seen)
}

/// Each frame is 80 ms; the request timeout is 10 s plus the capture's length.
#[tokio::test(start_paused = true)]
async fn the_request_timeout_grows_with_the_capture() {
    let body = r#"{"text": "Hello."}"#.to_owned();

    // 100 frames = 8 s of audio; timeout = 18 s; a 15 s answer arrives in time.
    {
        let dir = scratch("timeout-grows");
        let (address, mut seen) =
            serve_metered(body.clone(), std::time::Duration::from_secs(15)).await;
        let entry = live(&address, LiveRequest::Transcriptions, "", "");
        let task = tokio::spawn(dictate(entry, &[], 100, dir));
        seen.recv().await.expect("the request reached the server");
        tokio::time::advance(std::time::Duration::from_secs(15)).await;
        let (heard, _) = task.await.expect("dictate task");
        assert_eq!(
            heard.outcome.as_deref().ok(),
            Some("Hello."),
            "100 frames (8 s), answered after 15 s, within the 18 s timeout"
        );
    }

    // 1 frame = 0.08 s; timeout = 10.08 s; a silent server fails close to 10 s.
    {
        let dir = scratch("timeout-grows");
        let (address, mut asked) = serve(Reply::Silence).await;
        let entry = live(&address, LiveRequest::Transcriptions, "", "");
        let task = tokio::spawn(dictate(entry, &[], 1, dir));
        asked.recv().await.expect("the request reached the server");
        let result = tokio::time::timeout(std::time::Duration::from_secs(11), task)
            .await
            .expect("the request times out within 11 s");
        let (heard, _) = result.expect("dictate task");
        let Err(RecognizerError::Transcription { failure, .. }) = heard.outcome else {
            panic!("1 frame to a silent server: expected a timeout");
        };
        assert_eq!(
            failure,
            TranscriptionFailure::Timeout,
            "1 frame (0.08 s) to a silent server fails close to 10 s"
        );
    }
}
