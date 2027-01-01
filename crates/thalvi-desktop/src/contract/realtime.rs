//! The contract's realtime session on a loopback WebSocket server that hears loud audio as words.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

use crate::chosen::ChosenSession;
use crate::entries::Realtime as Entry;
use crate::phrases::WordList;
use crate::realtime::{RealtimeRecognizer, RealtimeSession};
use crate::recognizer::{Recognizer, RecognizerEvent};
use crate::whisper::ProcessLauncher;

use super::{Adapter, Counters, EndsWithTest, Hold, Opened, Plan, Says, Scores, Voice, Wrap};

pub(super) struct Realtime;

fn message(event: RecognizerEvent, scores: Scores) -> Option<Message> {
    let (kind, text) = match event {
        RecognizerEvent::Partial(text) => ("transcript", text),
        RecognizerEvent::Final(text) => ("speechComplete", text.text().to_owned()),
        RecognizerEvent::Ended => return None,
    };
    let mut body =
        json!({"type": kind, "turnId": "turn-0", "transcript": text.as_str(), "lengthStop": true});
    if kind == "speechComplete" && scores != Scores::Absent {
        let words: Vec<Value> = text
            .split_whitespace()
            .enumerate()
            .map(|(index, word)| {
                let (word, confidence) = match scores {
                    Scores::Valid => (word.to_owned(), [0.9, 0.8, 0.7][index % 3]),
                    Scores::Mismatch => (format!("{word}?"), 0.5),
                    Scores::OutOfRange => (word.to_owned(), 1.5),
                    Scores::Absent => (word.to_owned(), 0.5),
                };
                json!({"word": word, "confidence": confidence})
            })
            .collect();
        body["words"] = json!(words);
    }
    Some(Message::Text(body.to_string().into()))
}

/// Whether the 24 kHz audio in `bytes` is loud; the upsampling filter's tail after a loud frame is not.
fn loud(bytes: &[u8]) -> bool {
    let samples = bytes.as_chunks::<2>().0;
    let loud = samples
        .iter()
        .filter(|pair| i16::from_le_bytes(**pair).abs() > 10)
        .count();
    loud * 2 > samples.len()
}

async fn serve(listener: TcpListener, plan: Plan, counters: Arc<Counters>) {
    let Ok((stream, _)) = listener.accept().await else {
        return;
    };
    let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else {
        return;
    };
    let _ = socket.next().await;
    let handshake = json!({"sessionId": "scripted"}).to_string();
    if socket.send(Message::Text(handshake.into())).await.is_err() {
        return;
    }
    let mut voice = Voice::default();
    while let Some(Ok(received)) = socket.next().await {
        match received {
            Message::Binary(audio) => {
                counters.received.fetch_add(1, Ordering::SeqCst);
                if plan.says == Says::Fails {
                    break;
                }
                for event in voice.hear(loud(&audio)) {
                    if plan.hold == Hold::Answer && matches!(event, RecognizerEvent::Final(_)) {
                        counters.holding.store(true, Ordering::SeqCst);
                        counters.gate.wait().await;
                    }
                    if let Some(message) = message(event, plan.scores)
                        && socket.send(message).await.is_err()
                    {
                        break;
                    }
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
    counters.let_go.store(true, Ordering::SeqCst);
}

impl Adapter for Realtime {
    type Session = RealtimeSession;
    type Launcher = ProcessLauncher;

    const BUFFERED: bool = false;
    const TRACKS_BACKLOG: bool = false;

    fn name(&self) -> String {
        "RealtimeSession".to_owned()
    }

    fn detected_length_stop() -> bool {
        true
    }

    fn scripted_scores() -> bool {
        true
    }

    async fn open(&self, plan: Plan) -> Opened<RealtimeSession> {
        let counters = Arc::new(Counters::new(plan.hold == Hold::Answer, None));
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback port");
        let address = format!("ws://{}", listener.local_addr().expect("its address"));
        let server = tokio::spawn(serve(listener, plan, Arc::clone(&counters)));
        let entry = Entry::new(&address, "scripted", "key".to_owned()).expect("the entry");
        let recognizer = RealtimeRecognizer::new(
            "Scripted",
            &entry,
            &WordList::new(Vec::new()).expect("an empty list"),
        );
        let session = recognizer.connect().await.expect("the server answers");
        Opened {
            session,
            probe: Box::new(counters),
            answer: Vec::new(),
            preview: None,
            backend: Box::new(EndsWithTest(server)),
        }
    }
}

impl Wrap for Realtime {
    fn choose(session: RealtimeSession) -> ChosenSession {
        ChosenSession::Realtime(Box::new(session))
    }
}
