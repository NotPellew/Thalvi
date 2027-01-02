//! An OpenAI-compatible entry sends the capture in its request kind, reads each kind of reply, tells the user what failed and records its latency.

#![cfg(test)]

use std::path::Path;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::response::Response;
use base64::Engine;
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use thalvi_desktop::frame::FRAME_SAMPLES;
use thalvi_desktop::metrics::{RecordKinds, Recorder};
use thalvi_desktop::openai_live::{OpenAiRecognizer, OpenAiSession};
use thalvi_desktop::phrases::WordList;
use thalvi_desktop::recognizer::{
    Recognizer, RecognizerError, RecognizerEvent, RecognizerSession, TranscriptionFailure,
};
use thalvi_desktop::secondary::client::ProviderClient;
use thalvi_desktop::secondary::{Language, LiveRequest, OpenAiLive, SecondaryStt};
use thalvi_desktop::writing::{Endpoint, WritingError, WritingServer};
use tokio::net::TcpListener;

/// What the fake server answers.
#[derive(Clone)]
enum Reply {
    Answer(u16, &'static str, String),
    /// Streams bytes that are not all text.
    Bytes(Vec<u8>),
    /// Streams the events and then neither goes on nor ends.
    Paused(String),
    /// Sends every request but one for `/v1/moved` to this location with this status.
    Redirect(u16, String),
    /// Answers with JSON after a delay on the fake clock.
    Late(std::time::Duration, &'static str),
    /// Answers with readable text and a byte that is not UTF-8 in a field that is not used.
    Garbled,
    /// Starts a JSON answer one byte over the limit and never ends it.
    Endless,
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
    let moved = path == "/v1/moved";
    let body = to_bytes(request.into_body(), usize::MAX)
        .await
        .expect("body");
    let _ = asked_tx.send(Asked {
        path,
        authorization,
        accept,
        body: body.to_vec(),
    });
    let (status, content_type, body) = match reply {
        Reply::Answer(status, content_type, body) => (status, content_type, Body::from(body)),
        Reply::Bytes(body) => (200, STREAM, Body::from(body)),
        Reply::Paused(events) => {
            let events = stream::iter([Ok::<_, std::io::Error>(events)]);
            (
                200,
                STREAM,
                Body::from_stream(events.chain(stream::pending())),
            )
        }
        Reply::Redirect(..) if moved => (200, JSON, Body::from(r#"{"text": "Hi."}"#)),
        Reply::Redirect(status, location) => {
            return Response::builder()
                .status(StatusCode::from_u16(status).expect("status"))
                .header(header::LOCATION, location)
                .body(Body::empty())
                .expect("response");
        }
        Reply::Late(delay, body) => {
            tokio::time::sleep(delay).await;
            (200, JSON, Body::from(body))
        }
        Reply::Garbled => (
            200,
            JSON,
            Body::from(&b"{\"text\": \"Hello.\", \"task\": \"\xff\"}"[..]),
        ),
        Reply::Endless => {
            let start = stream::iter([Ok::<_, std::io::Error>(vec![b' '; ANSWER_LIMIT + 1])]);
            (200, JSON, Body::from_stream(start.chain(stream::pending())))
        }
        Reply::Silence => std::future::pending().await,
    };
    Response::builder()
        .status(StatusCode::from_u16(status).expect("status"))
        .header(header::CONTENT_TYPE, content_type)
        .body(body)
        .expect("response")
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

/// A capture of one frame that has ended and waits for `reply`.
async fn listening(reply: Reply, recorder: &Recorder) -> OpenAiSession {
    let (address, _asked) = serve(reply).await;
    let recognizer = OpenAiRecognizer::new(
        "Cloud",
        live(&address, LiveRequest::Transcriptions, "", ""),
        ProviderClient::new().unwrap(),
        recorder.metrics(),
        &WordList::new(Vec::new()).expect("list"),
    );
    let mut session = recognizer.connect().await.expect("connects");
    session
        .send_frame(&[100; FRAME_SAMPLES])
        .await
        .expect("send");
    session.finish_audio().await.expect("finish");
    session
}

/// What one capture of the entry gave the user.
struct Heard {
    partials: Vec<String>,
    outcome: Result<String, RecognizerError>,
    language: Option<Language>,
    length_stop: bool,
}

/// Dictates `frames` frames to `entry`, recording its metrics under `dir`, and returns the metric lines.
async fn dictate(
    entry: OpenAiLive,
    words: &[&str],
    frames: usize,
    dir: &Path,
) -> (Heard, Vec<Value>) {
    let recorder = Recorder::in_dir(
        RecordKinds {
            metrics: true,
            text: false,
            audio: false,
        },
        dir,
    )
    .expect("recorder");
    let words = WordList::new(words.iter().map(|word| (*word).to_owned()).collect()).expect("list");
    let recognizer = OpenAiRecognizer::new(
        "Cloud",
        entry,
        ProviderClient::new().expect("client"),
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
    let until = tokio::time::Instant::now() + session.final_wait();
    let mut partials = Vec::new();
    let outcome = loop {
        match tokio::time::timeout_at(until, session.next_event()).await {
            Ok(Ok(RecognizerEvent::Partial(text))) => partials.push(text),
            Ok(Ok(RecognizerEvent::Final(text))) => break Ok(text.text().to_owned()),
            Ok(Ok(RecognizerEvent::Ended)) => {}
            Ok(Err(error)) => break Err(error),
            Err(_) => {
                break Err(RecognizerError::said(
                    "the final wait passed without an answer",
                ));
            }
        }
    };
    let language = session.language();
    let length_stop = session.length_stop();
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
            length_stop,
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

/// The largest JSON answer a speech server may send.
const ANSWER_LIMIT: usize = 4 * 1024 * 1024;

/// `json` followed by spaces until it is `length` bytes.
fn padded(json: &str, length: usize) -> String {
    format!("{json}{}", " ".repeat(length - json.len()))
}

fn delta(text: &str) -> String {
    format!(
        "data: {}\n\n",
        json!({"type": "transcript.text.delta", "delta": text})
    )
}

/// What a successful row's final answer is, or the failure kind it must report.
type UploadFinal = Result<(&'static str, Option<&'static str>, bool), TranscriptionFailure>;

/// (case, content type, what the server sends, the last preview, the final answer or failure)
type UploadRow = (
    &'static str,
    &'static str,
    String,
    Option<&'static str>,
    UploadFinal,
);

fn plain_upload_rows() -> Vec<UploadRow> {
    vec![
        (
            "plain JSON",
            JSON,
            r#"{"text": "Hello, world.", "language": "english"}"#.to_owned(),
            None,
            Ok(("Hello, world.", Some("en"), false)),
        ),
        (
            "plain JSON as large as allowed",
            JSON,
            padded(r#"{"text": "Hello, world."}"#, ANSWER_LIMIT),
            None,
            Ok(("Hello, world.", None, false)),
        ),
        (
            "plain JSON whose other fields have unexpected types",
            JSON,
            r#"{"language": ["english"], "choices": 0, "segments": [{"id": 0}], "text": "Hello, \u00e4 \"world\"."}"#
                .to_owned(),
            None,
            Ok(("Hello, ä \"world\".", None, false)),
        ),
        (
            "plain JSON marked cut short",
            JSON,
            r#"{"text": "Hey, hey, hey.", "lengthStop": true}"#.to_owned(),
            None,
            Ok(("Hey, hey, hey.", None, true)),
        ),
        (
            "plain JSON with lengthStop false",
            JSON,
            r#"{"text": "Hello, world.", "lengthStop": false}"#.to_owned(),
            None,
            Ok(("Hello, world.", None, false)),
        ),
        (
            "plain JSON with lengthStop of another type",
            JSON,
            r#"{"text": "Hello, world.", "lengthStop": "yes"}"#.to_owned(),
            None,
            Ok(("Hello, world.", None, false)),
        ),
    ]
}

fn stream_upload_rows() -> Vec<UploadRow> {
    let done = format!(
        "data: {}\n\n",
        json!({"type": "transcript.text.done", "text": "Hello, world.", "language": "german"})
    );
    vec![
        (
            "deltas then the finished text",
            STREAM,
            format!("{}{}{done}", delta("Hel"), delta("lo")),
            Some("Hello"),
            Ok(("Hello, world.", Some("de"), false)),
        ),
        (
            "deltas then a cut-short finished text",
            STREAM,
            format!(
                "{}{}data: {}\n\n",
                delta("Hel"),
                delta("lo"),
                json!({"type": "transcript.text.done", "text": "Hello, world.", "lengthStop": true})
            ),
            Some("Hello"),
            Ok(("Hello, world.", None, true)),
        ),
        (
            "deltas then [DONE]",
            STREAM,
            format!("{}{}data: [DONE]\n\n", delta("Hel"), delta("lo")),
            Some("Hello"),
            Ok(("Hello", None, false)),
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
            Some("Hello"),
            Ok(("Hello", None, false)),
        ),
        (
            "untyped segments are joined with a space",
            STREAM,
            "data: {\"text\": \"Hello\"}\n\ndata: {\"text\": \"world.\"}\n\ndata: [DONE]\n\n"
                .to_owned(),
            Some("Hello world."),
            Ok(("Hello world.", None, false)),
        ),
        (
            "a stream that ends without [DONE]",
            STREAM,
            delta("Hel"),
            Some("Hel"),
            Ok(("Hel", None, false)),
        ),
        (
            "a last event without a newline, and an error field that is null",
            STREAM,
            "data: {\"error\": null, \"text\": \"Hello\"}\n\ndata: {\"text\": \"world.\"}"
                .to_owned(),
            Some("Hello world."),
            Ok(("Hello world.", None, false)),
        ),
        (
            "comments and events of other types are ignored",
            STREAM,
            format!(
                ": ping\n\ndata: {{\"type\": \"other\", \"delta\": \"x\"}}\n\n{}data: [DONE]\n\n",
                delta("Hel")
            ),
            Some("Hel"),
            Ok(("Hel", None, false)),
        ),
        (
            "an error object before any text",
            STREAM,
            "data: {\"error\":{\"message\":\"SECRET-WORDS overloaded\"}}\n\ndata: [DONE]\n\n"
                .to_owned(),
            None,
            Err(TranscriptionFailure::ServerError),
        ),
        (
            "a typed error event after some text",
            STREAM,
            format!(
                "{}data: {}\n\ndata: [DONE]\n\n",
                delta("Hel"),
                json!({"type": "error", "message": "SECRET-WORDS failed"})
            ),
            Some("Hel"),
            Err(TranscriptionFailure::ServerError),
        ),
    ]
}

fn upload_rows() -> Vec<UploadRow> {
    let mut rows = plain_upload_rows();
    rows.extend(stream_upload_rows());
    rows
}

#[tokio::test]
async fn a_transcriptions_upload_carries_its_options_and_each_kind_of_reply_is_read() {
    for (how, content_type, body, preview, final_answer) in upload_rows() {
        let (address, mut asked) = serve(Reply::Answer(200, content_type, body)).await;
        let entry = live(&address, LiveRequest::Transcriptions, "sk-secret", "de");
        let (heard, lines) = dictate(entry, &["Qwen", "Cybrex2"], 1, &scratch("upload")).await;
        // How many previews come before it depends on how the network cut the reply.
        assert_eq!(heard.partials.last().map(String::as_str), preview, "{how}");
        match (final_answer, heard.outcome) {
            (Ok((text, language, length_stop)), outcome) => {
                assert_eq!(outcome.expect("heard"), text, "{how}");
                assert_eq!(
                    heard
                        .language
                        .map(|language| language.to_string())
                        .as_deref(),
                    language,
                    "{how}"
                );
                assert_eq!(heard.length_stop, length_stop, "{how}");
            }
            (
                Err(failure),
                Err(RecognizerError::Transcription {
                    failure: got,
                    message,
                }),
            ) => {
                assert_eq!(got, failure, "{how}");
                assert_eq!(
                    message,
                    format!(
                        "The speech server \"Cloud\" at {address} reported an error while transcribing. Nothing was delivered. Check the server's log."
                    ),
                    "{how}"
                );
                let calls = events(&lines, "desktop_live_stt");
                assert_eq!(calls.len(), 1, "{how}");
                assert_eq!(calls[0]["outcome"], "error", "{how}");
            }
            (Err(failure), outcome) => {
                panic!("{how}: expected {failure:?}, got {outcome:?}")
            }
        }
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
    let (heard, _) = dictate(entry, &[], 1, &scratch("upload")).await;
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
async fn a_finished_stream_is_final_although_the_server_goes_on_and_keeps_the_connection_open() {
    let finished = json!({"type": "transcript.text.done", "text": "Hello."});
    for end in [finished.to_string(), "[DONE]".to_owned()] {
        let events = format!("{}data: {end}\n\n{}", delta("Hello."), delta(" More."));
        let (address, _asked) = serve(Reply::Paused(events)).await;
        let entry = live(&address, LiveRequest::Transcriptions, "", "");
        let (heard, _) = dictate(entry, &[], 1, &scratch("finished")).await;
        assert_eq!(heard.outcome, Ok("Hello.".to_owned()), "{end}");
    }
}

#[tokio::test]
async fn a_stream_may_reach_the_limit_but_fails_past_it_however_it_grows() {
    let quarter = "x".repeat(256 * 1024);
    let done = "data: [DONE]\n\n";
    let (address, _asked) = serve(Reply::Answer(200, STREAM, delta(&quarter).repeat(4))).await;
    let entry = live(&address, LiveRequest::Transcriptions, "", "");
    let (heard, _) = dictate(entry, &[], 1, &scratch("endless")).await;
    assert_eq!(heard.outcome.map(|text| text.len()), Ok(1024 * 1024));

    let finished = json!({"type": "transcript.text.done", "text": quarter.repeat(5)});
    // Each byte that is not text is read as a mark of three.
    let unreadable = [
        &br#"data: {"type": "transcript.text.done", "text": ""#[..],
        &vec![0xff; 400 * 1024],
        b"\"}\n\n",
    ]
    .concat();
    for (how, body) in [
        ("text", delta(&quarter).repeat(5)),
        (
            "text in many pieces",
            delta(&quarter[..1024]).repeat(1_100) + done,
        ),
        ("a line that never ends", quarter.repeat(5)),
        ("the finished text", format!("data: {finished}\n\n")),
    ]
    .map(|(how, body)| (how, Reply::Answer(200, STREAM, body)))
    .into_iter()
    .chain([(
        "a finished text that decodes to more",
        Reply::Bytes(unreadable),
    )]) {
        let (address, _asked) = serve(body).await;
        let entry = live(&address, LiveRequest::Transcriptions, "", "");
        let (heard, _) = dictate(entry, &[], 1, &scratch("endless")).await;
        let Err(RecognizerError::Transcription { failure, message }) = heard.outcome else {
            panic!("{how}: {:?}", heard.outcome.map(|text| text.len()));
        };
        assert_eq!(failure, TranscriptionFailure::BadReply, "{how}");
        assert!(
            message.contains("sent more text than a dictation can have"),
            "{how}: {message}"
        );
    }
}

#[tokio::test]
async fn a_burst_shows_its_newest_text_and_a_slow_capture_still_gets_the_final() {
    // Fewer pieces than the recorder queues lines, so none of its lines is lost.
    let all = "word ".repeat(100);
    let burst = delta("word ").repeat(100);
    let mut session = listening(Reply::Paused(burst.clone()), &Recorder::disabled()).await;
    let shown = tokio::time::timeout(session.final_wait(), async {
        loop {
            match session.next_event().await {
                Ok(RecognizerEvent::Partial(text)) if text == all => break,
                Ok(RecognizerEvent::Partial(_)) => {}
                other => panic!("the server has not finished: {other:?}"),
            }
        }
    })
    .await;
    session.close().await;
    assert!(shown.is_ok(), "stuck on an older text");

    let dir = scratch("slow-capture");
    let kinds = RecordKinds {
        metrics: true,
        text: false,
        audio: false,
    };
    let recorder = Recorder::in_dir(kinds, &dir).expect("recorder");
    let body = burst + "data: [DONE]\n\n";
    let mut session = listening(Reply::Answer(200, STREAM, body), &recorder).await;
    let first = session.next_event().await;
    assert!(
        matches!(first, Ok(RecognizerEvent::Partial(_))),
        "{first:?}"
    );
    // The upload ends although the capture reads nothing meanwhile.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let written = std::fs::read_to_string(dir.join("metrics.jsonl")).unwrap_or_default();
            if written.contains("\"desktop_live_stt\"") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the upload waits for the capture");
    let mut answer = session.next_event().await;
    if answer == Ok(RecognizerEvent::Partial(all.clone())) {
        answer = session.next_event().await;
    }
    assert_eq!(
        answer,
        Ok(RecognizerEvent::Final(all.into())),
        "at most the newest preview comes before the final"
    );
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
        (
            "text as large as allowed",
            padded(&reply(json!({"content": "Bonjour."})), ANSWER_LIMIT),
            Some("Bonjour."),
        ),
        (
            "text one byte over the limit",
            padded(&reply(json!({"content": "Bonjour."})), ANSWER_LIMIT + 1),
            None,
        ),
        ("null content", reply(json!({"content": null})), None),
        (
            "array content",
            reply(json!({"content": [{"type": "text", "text": "x"}]})),
            None,
        ),
        ("no choices", json!({"choices": []}).to_string(), None),
        (
            "a choice that is a list",
            json!({"choices": [[{"content": "Bonjour."}]]}).to_string(),
            None,
        ),
        ("a message that is a list", reply(json!(["Bonjour."])), None),
        ("not JSON", "<html>".to_owned(), None),
    ];
    for (how, body, text) in rows {
        let (address, mut asked) = serve(Reply::Answer(200, JSON, body)).await;
        let entry = live(&address, LiveRequest::Chat, "sk-secret", "fr");
        let (heard, _) = dictate(entry, &["Qwen", "Cybrex2"], 1, &scratch("chat")).await;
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
    dictate(entry, &[], 1, &scratch("chat"))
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
            "a list instead of an object",
            Reply::Answer(200, JSON, r#"["Hello.", null, "fr", true]"#.to_owned()),
            TranscriptionFailure::BadReply,
            format!("returned an unreadable transcription. {check}"),
        ),
        (
            "an unused field that is not UTF-8",
            Reply::Garbled,
            TranscriptionFailure::BadReply,
            format!("returned an unreadable transcription. {check}"),
        ),
        (
            "an answer over the limit that never ends",
            Reply::Endless,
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
    #[expect(clippy::disallowed_methods, reason = "the test keeps it open")]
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
        let (heard, lines) = dictate(entry, &[], 1, &scratch("failed")).await;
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
        &scratch("recorded"),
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

#[tokio::test]
async fn a_redirect_takes_the_capture_and_the_words_to_no_other_server() {
    for status in [302, 307, 308] {
        let (other, mut reached) =
            serve(Reply::Answer(200, JSON, r#"{"text": "Hi."}"#.to_owned())).await;
        let (address, _asked) = serve(Reply::Redirect(status, format!("{other}/moved"))).await;
        for request in [LiveRequest::Transcriptions, LiveRequest::Chat] {
            let entry = live(&address, request, "sk-secret", "");
            let (heard, _) = dictate(entry, &[], 1, &scratch("redirect")).await;
            let Err(RecognizerError::Transcription { message, .. }) = heard.outcome else {
                panic!("{status}, {request:?}: expected a transcription failure");
            };
            assert!(message.contains(&format!("HTTP {status}")), "{message}");
        }
        let writing = Endpoint {
            url: address,
            model: "m".to_owned(),
            key: "sk-secret".to_owned().into(),
        };
        let client = ProviderClient::new().expect("client");
        assert_eq!(
            WritingServer::Provider(&writing, client)
                .ask("system", "words")
                .await
                .err(),
            Some(WritingError::Status(status))
        );
        assert!(
            reached.try_recv().is_err(),
            "{status}: the other server was asked"
        );
    }

    let (address, mut asked) = serve(Reply::Redirect(307, "/v1/moved".to_owned())).await;
    let entry = live(&address, LiveRequest::Transcriptions, "sk-secret", "");
    let (heard, _) = dictate(entry, &[], 1, &scratch("redirect")).await;
    assert_eq!(heard.outcome.expect("heard"), "Hi.");
    let (first, second) = (asked.recv().await, asked.recv().await);
    let (first, second) = (first.expect("asked"), second.expect("asked again"));
    assert_eq!(second.path, "/v1/moved");
    assert_eq!(second.body, first.body, "the same server gets the capture");
    assert_eq!(second.authorization, first.authorization);
}

/// Each frame is 80 ms; the request timeout is 10 s plus the capture's length.
#[tokio::test(start_paused = true)]
async fn the_request_timeout_grows_with_the_capture() {
    let late = |body| Reply::Late(std::time::Duration::from_secs(15), body);
    let upload = late(r#"{"text": "Hello."}"#);
    let chat = late(r#"{"choices": [{"message": {"content": "Hello."}}]}"#);
    let rows = [
        (LiveRequest::Transcriptions, 100, upload, Some("Hello."), 15),
        (LiveRequest::Chat, 100, chat, Some("Hello."), 15),
        (LiveRequest::Transcriptions, 1, Reply::Silence, None, 10),
    ];
    for (request, frames, reply, text, seconds) in rows {
        let (address, _) = serve(reply).await;
        let entry = live(&address, request, "", "");
        let started = tokio::time::Instant::now();
        let (heard, _) = dictate(entry, &[], frames, &scratch("timeout-grows")).await;
        let how = format!("{request:?}, {frames} frames");
        assert_eq!(started.elapsed().as_secs(), seconds, "{how}");
        assert_eq!(heard.outcome.as_deref().ok(), text, "{how}");
    }
}
