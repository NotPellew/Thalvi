//! Where a dictation's words, the window's title and the writing key end up.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use serde_json::json;
use thalvi_desktop::feed::Feed;
use thalvi_desktop::recognizer::RecognizerEvent;
use thalvi_desktop::wake::WakeEvent;
use tokio::task::LocalSet;

use super::fed::spoken_clip;
use super::*;

const WORD: &str = "Quagmirelle";
const KEY: &str = "zebra-writing-key";

/// A writing server that answers with the word, then fails by repeating what it was sent.
async fn writing_server() -> (u16, Arc<Mutex<Vec<(HeaderMap, String)>>>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&asked);
    let count = Arc::new(AtomicUsize::new(0));
    let answer = move |headers: HeaderMap, body: String| async move {
        let repeated = format!("{headers:?} {body}");
        seen.lock().unwrap().push((headers, body));
        if count.fetch_add(1, Ordering::SeqCst) < 2 {
            let delta = json!({"choices": [{"delta": {"content": WORD}}]});
            let events = format!("data: {delta}\n\ndata: [DONE]\n\n");
            ([("content-type", "text/event-stream")], events).into_response()
        } else {
            (StatusCode::BAD_REQUEST, repeated).into_response()
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let router = axum::Router::new().fallback(answer);
    tokio::spawn(async { axum::serve(listener, router).await.unwrap() });
    (port, asked)
}

async fn dictate(script: &mut FedRun, words: String) {
    let before = script.pasted().len();
    script.server.ready();
    script.wake.fire(WakeEvent::Capture);
    let (feed, _ended) = Feed::new(spoken_clip());
    script.link.send(Control::Feed(feed));
    status_until(&mut script.status, "no capture started", |status| {
        matches!(status, Status::Capturing { .. })
    })
    .await;
    script
        .server
        .emit(Ok(RecognizerEvent::Partial(WORD.to_owned())));
    script.server.emit(Ok(RecognizerEvent::Final(words.into())));
    pump_until("nothing was pasted", || script.pasted().len() > before).await;
    pump_until("the file did not end", || !*script.feeding.borrow()).await;
    script.server.connect_again();
}

/// Dictates with every recording on, and every log line of Thalvi's own on stderr.
async fn dictate_everything(port: &str, dir: &Path) {
    tracing_subscriber::fmt()
        .with_env_filter("warn,thalvi_app=trace,thalvi_desktop=trace,thalvi_asr=trace")
        .with_writer(std::io::stderr)
        .init();
    let config = json!({
        "ending_pause": {"paste": 0},
        "recordings": {"metrics": true, "text": true},
        "writing": {
            "url": format!("http://127.0.0.1:{port}/v1"),
            "model": "m",
            "api_key": KEY,
            "clean_dictation": true,
            "apps": [{"app": "Editor", "title": WINDOW_TITLE, "prompt": "Be brief."}],
        },
    });
    let config = DesktopConfig::from_json_str(&config.to_string()).unwrap();
    let recorder = Recorder::in_dir(config.recordings, dir.join("recordings")).unwrap();
    let options = FedOptions {
        history: Arc::new(History::at(dir.join("history"))),
        recorder,
        config,
        ..FedOptions::default()
    };
    let mut script = FedRun::configured(false, false, options);
    status_until(&mut script.status, "listening did not start", |status| {
        matches!(status, Status::Listening)
    })
    .await;
    for ending in ["paste that", "write that out", "paste that"] {
        dictate(&mut script, format!("{WORD} {ending}")).await;
    }
    script.stop().await;
}

/// What the files below `dir` hold, apart from the metrics.
fn recorded_text(dir: &Path) -> String {
    let mut text = String::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            text.push_str(&recorded_text(&path));
        } else if !path.ends_with("metrics.jsonl") {
            text.push_str(&std::fs::read_to_string(path).unwrap());
        }
    }
    text
}

/// The dictations run in a second run of this test, whose output is read whole.
#[tokio::test]
async fn words_a_window_title_and_the_writing_key_reach_only_their_own_places() {
    const TEST: &str = "runner::tests::privacy::words_a_window_title_and_the_writing_key_reach_only_their_own_places";
    const PORT: &str = "THALVI_PRIVACY_TEST_PORT";
    let dir = |id: u32| -> PathBuf { std::env::temp_dir().join(format!("thalvi-privacy-{id}")) };

    if let Ok(port) = std::env::var(PORT) {
        LocalSet::new()
            .run_until(dictate_everything(&port, &dir(std::process::id())))
            .await;
        return;
    }

    let (port, asked) = writing_server().await;
    let run = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture"])
        .env(PORT, port.to_string())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let dir = dir(run.id().unwrap());
    let run = run.wait_with_output().await.unwrap();
    let printed = String::from_utf8(run.stdout).unwrap();
    let logged = String::from_utf8(run.stderr).unwrap();
    assert!(run.status.success(), "{printed}\n{logged}");

    let (headers, bodies): (Vec<_>, Vec<_>) = asked.lock().unwrap().iter().cloned().unzip();
    assert_eq!(bodies.len(), 3, "each dictation asked the writing server");
    let metrics = std::fs::read_to_string(dir.join("recordings/metrics.jsonl")).unwrap();
    assert!(metrics.contains(Event::Cleanup.name()), "{metrics}");
    assert!(printed.contains("Delivered."), "{printed}");
    let text = recorded_text(&dir.join("recordings"));
    let history = std::fs::read_to_string(dir.join("history")).unwrap();
    let places = [
        ("metrics", metrics),
        ("printed notices", printed),
        ("log", logged),
        ("text recordings", text),
        ("history", history),
        ("request bodies", bodies.concat()),
        ("request headers", format!("{headers:?}")),
    ];
    let found = places.map(|(place, held)| {
        let private = [WORD, WINDOW_TITLE, KEY].into_iter();
        let found: Vec<_> = private.filter(|private| held.contains(private)).collect();
        (place, found)
    });
    let allowed = [
        ("metrics", vec![]),
        ("printed notices", vec![]),
        ("log", vec![]),
        ("text recordings", vec![WORD]),
        ("history", vec![WORD]),
        ("request bodies", vec![WORD]),
        ("request headers", vec![KEY]),
    ];
    assert_eq!(found, allowed);
    std::fs::remove_dir_all(dir).unwrap();
}
