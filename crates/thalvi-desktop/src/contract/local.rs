//! The contract's on-device session on a scripted model that hears loud frames as words.

use std::future::Future;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};

use crate::device::{Device, Fallback, Step};
use crate::frame::Frame;
use crate::local::{LocalRecognizer, LocalSession, ModelSource, SpeechModel, SpeechStream};
use crate::metrics::Recorder;
use crate::recognizer::{Recognizer, RecognizerError, RecognizerEvent, SpeechSource};
use crate::whisper::ProcessLauncher;

use super::{Adapter, Counters, Hold, Opened, Plan, Says, Voice, Wrap};

pub(super) struct Local;

struct Model {
    plan: Plan,
    counters: Arc<Counters>,
}

struct Source(Mutex<Option<Model>>);

impl ModelSource for Source {
    type Model = Model;

    fn load(
        &self,
        _step: impl Fn(Step) + Send + Sync,
    ) -> impl Future<Output = Result<Model, RecognizerError>> + Send {
        std::future::ready(
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
                .ok_or_else(|| RecognizerError::said("The scripted model loads once.")),
        )
    }
}

impl SpeechModel for Model {
    type Stream = Stream;

    fn device(&self) -> Device {
        Device::Cpu(Fallback::CpuModel)
    }

    fn holds_text_for_end(&self) -> bool {
        true
    }

    fn stream(&self) -> Stream {
        Stream {
            plan: self.plan,
            counters: Arc::clone(&self.counters),
            voice: Voice::default(),
        }
    }
}

struct Stream {
    plan: Plan,
    counters: Arc<Counters>,
    voice: Voice,
}

impl Stream {
    fn hold(&self) {
        self.counters.holding.store(true, Ordering::SeqCst);
        self.counters.gate.wait_blocking();
    }
}

impl SpeechStream for Stream {
    fn accept(&mut self, frames: &[Frame]) -> Result<Vec<RecognizerEvent>, RecognizerError> {
        let first = self.counters.received.fetch_add(1, Ordering::SeqCst) == 0;
        if first && self.plan.hold == Hold::Start {
            self.hold();
        }
        if self.plan.says == Says::Fails {
            return Err(RecognizerError::said("The scripted model failed."));
        }
        Ok(self
            .voice
            .hear(frames.as_flattened().iter().any(|sample| *sample != 0)))
    }

    fn end_input(&mut self) -> Result<Vec<RecognizerEvent>, RecognizerError> {
        if self.plan.hold == Hold::Answer {
            self.hold();
        }
        Ok(self.voice.end())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.counters.let_go.store(true, Ordering::SeqCst);
    }
}

impl Adapter for Local {
    type Session = LocalSession;
    type Launcher = ProcessLauncher;

    const BUFFERED: bool = false;
    const TRACKS_BACKLOG: bool = true;

    fn name(&self) -> String {
        "LocalSession".to_owned()
    }

    async fn open(&self, plan: Plan) -> Opened<LocalSession> {
        let counters = Arc::new(Counters::new(
            plan.hold != Hold::No,
            (plan.hold == Hold::Start).then_some(1),
        ));
        let recognizer = LocalRecognizer::new(
            Source(Mutex::new(Some(Model {
                plan,
                counters: Arc::clone(&counters),
            }))),
            "scripted",
            "Scripted",
            Recorder::disabled().metrics(),
        );
        let session = recognizer
            .connect()
            .await
            .expect("the scripted model loads");
        Opened {
            session,
            probe: Box::new(counters),
            answer: Vec::new(),
            preview: None,
            backend: Box::new(recognizer),
        }
    }
}

impl Wrap for Local {
    fn choose(session: LocalSession) -> crate::chosen::ChosenSession {
        crate::chosen::ChosenSession::Local(
            session,
            SpeechSource::on_device("Scripted", "scripted".to_owned()),
        )
    }
}

#[tokio::test]
async fn decoded_positions_follow_worker_output_including_silence_and_flush() {
    use crate::recognizer::{Observation, RecognizerSession};
    use std::time::Duration;
    let mut opened = super::Chosen(Local).open(Plan::SAYS).await;
    let session = &mut opened.session;
    for sample in [0, 1, 0, 0, 1] {
        session
            .send_frame(&[sample; crate::frame::FRAME_SAMPLES])
            .await
            .expect("send");
    }
    session.input_ended();
    for (ms, event) in [
        (80, None),
        (160, Some(RecognizerEvent::Partial("one".into()))),
        (240, Some(RecognizerEvent::Final("one".into()))),
        (320, None),
        (400, Some(RecognizerEvent::Partial("two".into()))),
        (400, Some(RecognizerEvent::Final("two".into()))),
        (400, Some(RecognizerEvent::Ended)),
    ] {
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), session.next_observation())
                .await
                .expect("worker responds")
                .expect("decode"),
            Observation::Decoded {
                position: Duration::from_millis(ms),
                event
            }
        );
    }
}
