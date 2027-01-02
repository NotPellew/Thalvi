//! Exercises local writing through a fake child and a real loopback HTTP endpoint.

use super::*;
use crate::capture::CaptureRequest;
use crate::chat::{Build, Chat, Files, Launch, Line, Process, Spawn, fakes::FakeLaunch};
use crate::engine::fakes::{FakeCuePlayer, FakeWake};
use crate::models::{Asset, ModelKind, ModelStore};
use crate::recognizer::FakeRecognizer;
use crate::secondary::client::ProviderClient;
use crate::writing::{self, WritingError};
use axum::{Json, Router, extract::State, http::HeaderMap, routing::get, routing::post};
use serde_json::Value;
use std::cell::RefCell;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The requests the fake child's endpoint was sent.
type Requests = Arc<Mutex<Vec<(HeaderMap, Value)>>>;

async fn answer(
    State(asked): State<Requests>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> ([(&'static str, &'static str); 1], &'static str) {
    asked.lock().unwrap().push((headers, body));
    (
        [("content-type", "text/event-stream")],
        "data: {\"choices\":[{\"delta\":{\"content\":\"Hello.\"}}]}\n\ndata: [DONE]\n\n",
    )
}

/// A healthy chat-completions endpoint on loopback that answers "Hello." and keeps what it was sent.
async fn endpoint() -> (u16, Requests, tokio::task::JoinHandle<()>) {
    let asked = Requests::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let router = Router::new()
        .route("/health", get(|| async {}))
        .route("/v1/chat/completions", post(answer))
        .with_state(Arc::clone(&asked));
    let http = tokio::spawn(async {
        axum::serve(listener, router).await.unwrap();
    });
    (port, asked, http)
}

/// An installed model on this computer, in its own folder, whose server `launch` starts.
fn installed(test: &str, launch: Box<dyn Launch>) -> (PathBuf, Chat) {
    let dir = std::env::temp_dir().join(format!("thalvi-engine-{test}-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("runtime")).unwrap();
    std::fs::write(dir.join("runtime/llama-server"), "fake").unwrap();
    std::fs::write(dir.join("model.gguf"), "gguf").unwrap();
    let files = Files {
        runtime: Build::Cpu.files().runtime,
        folder: "runtime",
        model: Asset {
            kind: ModelKind::ChatModel,
            file_name: "model.gguf",
            url: "http://127.0.0.1:9/unused",
            size: 4,
            sha256: "unused",
        },
    };
    let chat = Chat::new(ModelStore::in_dir(dir.clone()), Build::Cpu, files, launch);
    (dir, chat)
}

/// An engine that writes as `config` says and keeps the states it published in `states`.
fn engine(
    config: &str,
    chat: Option<Chat>,
    states: std::rc::Rc<RefCell<Vec<EngineState>>>,
) -> Engine<FakeRecognizer, FakeWake, FakeCuePlayer> {
    let config = DesktopConfig::from_json_str(config).unwrap();
    let (recognizer, _) = FakeRecognizer::new();
    let (wake, _) = FakeWake::new();
    let (cues, _) = FakeCuePlayer::new();
    let (_, hold) = watch::channel(crate::hold::KeyState::default());
    let (engine, _) = Engine::new(
        Parts {
            recognizer,
            wake,
            cues,
            gate: InputGate::default(),
            http: ProviderClient::new().unwrap(),
            chat,
            hold,
            notice: Box::new(|_| {}),
            status: Box::new(move |event| {
                if let Feedback::State(state) = event {
                    states.borrow_mut().push(state.clone());
                }
            }),
        },
        &config,
        Recorder::disabled(),
    );
    engine
}

/// Has `engine`'s writing model write "hello" out.
async fn write(engine: &mut Engine<FakeRecognizer, FakeWake, FakeCuePlayer>) -> CaptureOutcome {
    let cancel = engine.cancel.clone();
    engine.writer(cancel).write("hello".to_owned()).await
}

/// Starts a real process that ends at once, with the health check of the server on this port.
struct ServerOn(u16);

impl Launch for ServerOn {
    fn line(&self) -> std::io::Result<Line> {
        Line::at_port(self.0)
    }

    fn launch(&self, _: &Path, _: &[OsString], line: &Line) -> std::io::Result<Box<dyn Process>> {
        Spawn.launch(&std::env::current_exe()?, &["--help".into()], line)
    }
}

#[tokio::test]
async fn a_proxy_is_used_for_the_users_own_server_but_not_for_the_one_on_this_computer() {
    const CHILD: &str = "THALVI_CHAT_PROXY_TEST";
    if std::env::var_os(CHILD).is_none() {
        // A proxy setting holds for the whole process, so only a child gets one. Nothing answers it.
        let child = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "engine::chat_tests::a_proxy_is_used_for_the_users_own_server_but_not_for_the_one_on_this_computer"])
            .env(CHILD, "1")
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("ALL_PROXY", "http://127.0.0.1:9")
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .output()
            .await
            .unwrap();
        let printed = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && printed.contains("1 passed"),
            "{printed}"
        );
        return;
    }
    let (port, asked, http) = endpoint().await;
    let (dir, chat) = installed("proxy", Box::new(ServerOn(port)));
    let mut local = engine(r#"{"writing":{"local":true}}"#, Some(chat), <_>::default());
    assert_eq!(
        write(&mut local).await,
        CaptureOutcome::Accepted(CaptureRequest {
            route: CaptureRoute::Paste,
            text: "Hello.".to_owned()
        })
    );
    assert_eq!(asked.lock().unwrap().len(), 1);

    let own = format!(r#"{{"writing":{{"url":"http://127.0.0.1:{port}/v1","model":"own"}}}}"#);
    assert!(matches!(
        write(&mut engine(&own, None, <_>::default())).await,
        CaptureOutcome::Failed {
            error: CaptureError::Writing(WritingError::Unreachable),
            ..
        }
    ));
    assert_eq!(asked.lock().unwrap().len(), 1, "it went to the proxy");
    drop(local);
    http.abort();
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn writing_uses_the_owned_runtime_and_a_second_crash_stays_failed() {
    let (port, asked, http) = endpoint().await;
    let (launch, child) = FakeLaunch::new();
    child.listen_on(port);
    let (dir, chat) = installed("chat", Box::new(launch));
    let states = std::rc::Rc::new(RefCell::new(Vec::new()));
    let mut engine = engine(
        r#"{"writing":{"local":true}}"#,
        Some(chat),
        std::rc::Rc::clone(&states),
    );
    assert_eq!(
        write(&mut engine).await,
        CaptureOutcome::Accepted(CaptureRequest {
            route: CaptureRoute::Paste,
            text: "Hello.".to_owned()
        })
    );
    {
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 1);
        let spawned = child.spawned(0);
        for (headers, body) in asked.iter() {
            assert_eq!(
                headers["authorization"],
                format!("Bearer {}", spawned.key().unwrap())
            );
            assert_eq!(body["model"], "model.gguf");
        }
        assert_eq!(
            asked[0].1["messages"][0]["content"],
            writing::DEFAULT_PROMPT
        );
    }
    assert_eq!(child.spawns(), 1);
    assert!(matches!(
        states.borrow().first(),
        Some(EngineState::StartingChat { again: false })
    ));
    child.exit(0);
    assert!(matches!(
        write(&mut engine).await,
        CaptureOutcome::Accepted(_)
    ));
    child.exit(1);
    assert!(matches!(
        write(&mut engine).await,
        CaptureOutcome::Failed {
            error: CaptureError::Writing(WritingError::Stopped),
            ..
        }
    ));
    assert_eq!(child.spawns(), 2);
    engine.remove_chat().await.unwrap();
    assert!(child.killed(1));
    assert!(!dir.join("model.gguf").exists());
    drop(engine);
    http.abort();
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_runtime_stopped_to_free_memory_starts_on_the_next_write_and_a_later_crash_gets_its_restart()
 {
    let (port, _, http) = endpoint().await;
    let (launch, child) = FakeLaunch::new();
    child.listen_on(port);
    let (dir, chat) = installed("idle", Box::new(launch));
    let mut engine = engine(r#"{"writing":{"local":true}}"#, Some(chat), <_>::default());
    assert!(!engine.free_memory(), "nothing was loaded");
    let written = async |engine: &mut Engine<_, _, _>| {
        matches!(write(engine).await, CaptureOutcome::Accepted(_))
    };

    assert!(written(&mut engine).await);
    assert!(engine.free_memory());
    assert!(child.killed(0), "the child still holds its memory");
    assert!(written(&mut engine).await, "the next write starts it again");
    assert_eq!(child.spawns(), 2);

    child.exit(1);
    assert!(written(&mut engine).await, "its first crash is restarted");
    child.exit(2);
    assert!(!engine.free_memory(), "a crashed child holds no memory");
    assert!(
        !written(&mut engine).await,
        "a second crash stays failed, also after an idle time"
    );
    assert_eq!(child.spawns(), 3);
    drop(engine);
    http.abort();
    std::fs::remove_dir_all(dir).unwrap();
}
