//! The contract's echo session: the test recognizer that answers from the audio it is sent, streaming and buffered.

use std::time::Duration;

use crate::recognizer::Recognizer;
use crate::recognizer::echo::{EchoCall, EchoControl, EchoRecognizer, EchoSession, Shape};
use crate::whisper::ProcessLauncher;

use super::{Adapter, Hold, Opened, Plan, Probe, Says, Words, partial, the_final};

/// `BUFFERED` picks the echo's shape. Its words name the stretch, which the contract's frames carry as 100.
pub(super) struct Echo<const BUFFERED: bool>;

struct Backend {
    control: EchoControl,
    buffered: bool,
}

impl Backend {
    fn called(&self, wanted: impl Fn(&EchoCall) -> bool) -> usize {
        self.control
            .calls()
            .iter()
            .filter(|logged| wanted(&logged.call))
            .count()
    }
}

impl Probe for Backend {
    fn received(&self) -> usize {
        if self.buffered {
            self.called(|call| matches!(call, EchoCall::FinishAudio))
        } else {
            self.called(|call| matches!(call, EchoCall::Frame(_)))
        }
    }

    fn settled(&self, sent: usize) -> usize {
        if self.buffered { 1 } else { sent }
    }

    fn holding(&self) -> bool {
        self.control.holding_answers()
            && self.called(|call| matches!(call, EchoCall::InputEnded | EchoCall::FinishAudio)) > 0
    }

    fn release(&self) {
        self.control.release_answers();
    }

    fn let_go(&self) -> bool {
        self.called(|call| matches!(call, EchoCall::Cancel | EchoCall::Close)) > 0
    }
}

impl<const BUFFERED: bool> Adapter for Echo<BUFFERED> {
    type Session = EchoSession;
    type Launcher = ProcessLauncher;

    const BUFFERED: bool = BUFFERED;
    const TRACKS_BACKLOG: bool = !BUFFERED;

    fn name(&self) -> String {
        format!(
            "EchoSession, {}",
            if BUFFERED { "buffered" } else { "streaming" }
        )
    }

    fn words(&self) -> Words {
        Words {
            two_stretches: vec![
                partial("w100"),
                the_final("w100"),
                partial("w100"),
                the_final("w100"),
            ],
            one_stretch: vec![partial("w100"), the_final("w100")],
        }
    }

    async fn open(&self, plan: Plan) -> Opened<EchoSession> {
        let shape = if BUFFERED {
            Shape::Buffered
        } else {
            Shape::Streaming
        };
        let (recognizer, control) = EchoRecognizer::new(shape, Duration::ZERO, Duration::ZERO);
        if plan.hold == Hold::Answer {
            control.hold_answers();
        }
        if plan.says == Says::Fails {
            control.fail();
        }
        let session = recognizer.connect().await.expect("the echo connects");
        Opened {
            session,
            probe: Box::new(Backend {
                control,
                buffered: BUFFERED,
            }),
            answer: if BUFFERED {
                vec![the_final("w100")]
            } else {
                Vec::new()
            },
            preview: None,
            backend: Box::new(recognizer),
        }
    }
}
