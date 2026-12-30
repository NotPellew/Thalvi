//! What the user asked for while a capture ran, and the loop that follows the controls meanwhile.

use std::future::Future;
use std::pin::pin;

use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::models::ListedSpeech;
use tokio::sync::mpsc;

use super::Control;
use super::run::{note_overlay, switch_failure};
use crate::status::Failure;
use crate::update::Stop;

/// What the user asked for while a capture ran.
#[derive(Default)]
pub(super) struct Requests {
    /// The latest listening request was off.
    pub(super) listening_off: bool,
    pub(super) quit: bool,
    pub(super) refused: Option<thalvi_desktop::hold::Refusal>,
    /// A control ended the capture, and nothing later undoes that: the host is not to be acted on.
    pub(super) ended: bool,
    /// Settings to apply once the capture is over.
    pub(super) pending: Option<DesktopConfig>,
    /// A refused hold key, to show once the capture is over.
    pub(super) hold_problem: Option<String>,
    /// A refused Control key, to show once the capture is over.
    pub(super) command_problem: Option<String>,
    /// The latest overlay or lighter-model failure, to show once the capture is over.
    pub(super) unshown: Option<Failure>,
    /// A model whose download finished, to load once the capture is over.
    pub(super) reload: Option<ListedSpeech>,
}

impl Requests {
    /// Takes along the notices not yet shown, so that a recovery meanwhile drops them.
    pub(super) fn carrying(
        hold_problem: &mut Option<String>,
        command_problem: &mut Option<String>,
        unshown: &mut Option<Failure>,
    ) -> Self {
        Self {
            hold_problem: hold_problem.take(),
            command_problem: command_problem.take(),
            unshown: unshown.take(),
            ..Self::default()
        }
    }

    /// Notes every message already waiting; true when one of them ends the capture.
    pub(super) fn read_queued(&mut self, control: &mut mpsc::UnboundedReceiver<Control>) -> bool {
        let mut ends = false;
        while let Ok(received) = control.try_recv() {
            ends |= self.take(Some(received));
        }
        ends
    }

    /// Notes one control message; true when it ends the capture.
    pub(super) fn take(&mut self, control: Option<Control>) -> bool {
        let ends = self.ends(control);
        self.ended |= ends;
        ends
    }

    fn ends(&mut self, control: Option<Control>) -> bool {
        match control {
            Some(Control::Cancel) => true,
            Some(Control::ToggleListening) => {
                self.listening_off = !self.listening_off;
                self.listening_off
            }
            Some(Control::SetListening(on)) => {
                self.listening_off = !on;
                !on
            }
            Some(Control::Apply(config)) => {
                self.pending = Some(*config);
                false
            }
            Some(Control::HoldKeyFailed(notice)) => {
                self.hold_problem = Some(notice);
                false
            }
            Some(Control::HoldKeyWorks) => {
                self.hold_problem = None;
                false
            }
            Some(Control::CommandKeyFailed(notice)) => {
                self.command_problem = Some(notice);
                false
            }
            Some(Control::CommandKeyWorks) => {
                self.command_problem = None;
                false
            }
            Some(Control::Command(_)) => {
                self.refused = Some(thalvi_desktop::hold::Refusal::Capturing);
                false
            }
            Some(Control::Overlay(failure)) => {
                note_overlay(&mut self.unshown, failure);
                false
            }
            Some(Control::OfferFailed(notice)) => {
                self.unshown = Some(switch_failure(notice));
                false
            }
            // The end of the capture puts off freeing memory too.
            Some(Control::ListKey(_) | Control::DismissError | Control::ModelsUsed) => false,
            Some(Control::RemoveChat(reply)) => {
                let _ = reply.send(Err(
                    "Wait for the current dictation to finish before removing the chat model."
                        .to_owned(),
                ));
                false
            }
            Some(Control::ReloadSpeechModel(model)) => {
                self.reload = Some(model);
                false
            }
            Some(Control::Feed(feed)) => {
                feed.refuse("Thalvi was busy. Try again in a moment.");
                false
            }
            Some(Control::RestartIfIdle(restart)) => {
                let _ = restart.reply.send(Stop::Busy);
                false
            }
            Some(Control::Quit) | None => {
                self.quit = true;
                true
            }
        }
    }
}

/// Runs `capture` while following the controls; `None` when a control ended it before it
/// started, so it never ran. Every ending control it consumed, even as the capture finished, is
/// kept in `requests.ended`. The engine ignores a cancel that arrives before it starts, so those
/// are read first, and the capture is polled before any later control.
pub(super) async fn drive<O>(
    capture: impl Future<Output = O>,
    control: &mut mpsc::UnboundedReceiver<Control>,
    cancel: impl Fn(),
    requests: &mut Requests,
) -> Option<O> {
    if requests.read_queued(control) {
        return None;
    }
    let mut capture = pin!(capture);
    loop {
        tokio::select! {
            biased;
            outcome = &mut capture => {
                // What was asked while the capture wound down counts too.
                requests.read_queued(control);
                return Some(outcome);
            }
            received = control.recv(), if !requests.quit => {
                if requests.take(received) {
                    cancel();
                }
            }
        }
    }
}
