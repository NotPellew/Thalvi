//! The contract's Whisper session on the scripted helper of the Whisper tests.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::chosen::ChosenSession;
use crate::recognizer::SpeechSource;
use crate::whisper::WhisperSession;
use crate::whisper::tests::{Fake, Scripted};

use super::{Adapter, Hold, Opened, Plan, Probe, Says, Wrap, the_final};

pub(super) struct Whisper;

const PREVIEW: &str = "one";

struct Helper {
    scripted: Scripted,
    held: bool,
    released: AtomicBool,
}

impl Probe for Arc<Helper> {
    fn received(&self) -> usize {
        self.scripted.final_requests()
    }

    fn settled(&self, _sent: usize) -> usize {
        1
    }

    fn holding(&self) -> bool {
        self.held && !self.released.load(Ordering::SeqCst) && self.received() >= 1
    }

    fn release(&self) {
        self.released.store(true, Ordering::SeqCst);
        self.scripted.release();
    }

    fn let_go(&self) -> bool {
        self.scripted.killed()
    }
}

impl Adapter for Whisper {
    type Session = WhisperSession<Fake>;
    type Launcher = Fake;

    const BUFFERED: bool = true;
    const TRACKS_BACKLOG: bool = false;

    fn name(&self) -> String {
        "WhisperSession".to_owned()
    }

    fn detected_language() -> Option<&'static str> {
        Some("de")
    }

    async fn open(&self, plan: Plan) -> Opened<WhisperSession<Fake>> {
        let held = plan.hold == Hold::Answer;
        let scripted = Scripted::new(
            plan.preview.then_some(PREVIEW),
            (plan.says == Says::Words).then_some("one two three"),
            held,
            (plan.says == Says::Words).then_some("german"),
        );
        let session = scripted.session().await.expect("the helper starts");
        let helper = Arc::new(Helper {
            scripted,
            held,
            released: AtomicBool::new(false),
        });
        Opened {
            session,
            probe: Box::new(Arc::clone(&helper)),
            answer: vec![the_final("one two three")],
            preview: plan.preview.then_some(PREVIEW),
            backend: Box::new(helper),
        }
    }
}

impl Wrap for Whisper {
    fn choose(session: WhisperSession<Fake>) -> ChosenSession<Fake> {
        ChosenSession::Whisper(
            Box::new(session),
            SpeechSource::on_device("Scripted", "scripted".to_owned()),
        )
    }
}
