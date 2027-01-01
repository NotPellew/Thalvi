//! The contract's OpenAI-compatible session on a loopback HTTP server that streams a transcription.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::response::Response;
use serde_json::json;
use tokio::net::TcpListener;

use crate::chosen::ChosenSession;
use crate::metrics::Recorder;
use crate::openai_live::{OpenAiRecognizer, OpenAiSession};
use crate::phrases::WordList;
use crate::recognizer::Recognizer;
use crate::secondary::{LiveRequest, OpenAiLive, SecondaryStt};
use crate::whisper::ProcessLauncher;

use super::{Adapter, Counters, EndsWithTest, Hold, Opened, Plan, Says, Wrap, partial, the_final};

pub(super) struct OpenAi;

struct Server {
    plan: Plan,
    counters: Arc<Counters>,
}

/// Marks the request as over when its handler ends, answered or dropped by a client that left.
struct Over(Arc<Counters>);

impl Drop for Over {
    fn drop(&mut self) {
        self.0.let_go.store(true, Ordering::SeqCst);
    }
}

fn delta(text: &str) -> String {
    format!(
        "data: {}\n\n",
        json!({"type": "transcript.text.delta", "delta": text})
    )
}

async fn answer(State(server): State<Arc<Server>>, request: Request) -> Response {
    let _ = to_bytes(request.into_body(), usize::MAX).await;
    server.counters.received.fetch_add(1, Ordering::SeqCst);
    let _over = Over(Arc::clone(&server.counters));
    if server.plan.hold == Hold::Answer {
        server.counters.holding.store(true, Ordering::SeqCst);
        server.counters.gate.wait().await;
    }
    if server.plan.says == Says::Fails {
        return Response::builder()
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .body(Body::empty())
            .expect("a response");
    }
    let done = format!(
        "data: {}\n\n",
        json!({
            "type": "transcript.text.done",
            "text": "one two three",
            "language": "german",
            "lengthStop": true
        })
    );
    Response::builder()
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from(format!(
            "{}{}{done}",
            delta("one"),
            delta(" two")
        )))
        .expect("a response")
}

impl Adapter for OpenAi {
    type Session = OpenAiSession;
    type Launcher = ProcessLauncher;

    const BUFFERED: bool = true;
    const TRACKS_BACKLOG: bool = false;

    fn name(&self) -> String {
        "OpenAiSession".to_owned()
    }

    fn detected_language() -> Option<&'static str> {
        Some("de")
    }

    fn detected_length_stop() -> bool {
        true
    }

    async fn open(&self, plan: Plan) -> Opened<OpenAiSession> {
        let counters = Arc::new(Counters::new(plan.hold == Hold::Answer, Some(1)));
        let server = Arc::new(Server {
            plan,
            counters: Arc::clone(&counters),
        });
        let app = Router::new().fallback(answer).with_state(server);
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback port");
        let address = format!("http://{}/v1", listener.local_addr().expect("its address"));
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let live = OpenAiLive {
            settings: SecondaryStt::new(&address, "scripted", String::new()).expect("the settings"),
            request: LiveRequest::Transcriptions,
            language: None,
        };
        let recognizer = OpenAiRecognizer::new(
            "Scripted",
            live,
            reqwest::Client::new(),
            Recorder::disabled().metrics(),
            &WordList::new(Vec::new()).expect("an empty list"),
        );
        let session = recognizer.connect().await.expect("connecting is local");
        Opened {
            session,
            probe: Box::new(counters),
            answer: vec![
                partial("one"),
                partial("one two"),
                the_final("one two three"),
            ],
            preview: None,
            backend: Box::new((recognizer, EndsWithTest(task))),
        }
    }
}

impl Wrap for OpenAi {
    fn choose(session: OpenAiSession) -> ChosenSession {
        ChosenSession::OpenAi(Box::new(session))
    }
}
