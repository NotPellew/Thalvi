//! Control key transitions happen at the source, independently of runner progress.

use super::{
    Control,
    lock::Stopped,
    requests::{Requests, drive},
    rig::{Rig, Session},
    run::{Flow, Runner},
};
use crate::status::Mode;
use std::sync::{Arc, Mutex, PoisonError};
use thalvi_desktop::capture::CaptureRoute;
use thalvi_desktop::control::{
    CommandCapture, CommandInput, Focus, Intent, Permit, StopEpoch, command_input,
};
use thalvi_desktop::history::{Capture, Outcome};
use thalvi_desktop::hold::HoldInput;
use thalvi_desktop::host::Host;
use thalvi_desktop::metrics::Event;
use tokio::sync::{mpsc, oneshot};

#[derive(Default)]
struct State {
    enabled: bool,
    /// The screen is locked, so no command starts.
    locked: bool,
    active: Option<Active>,
}

struct Active {
    end: Option<HoldInput>,
    cancel: Option<oneshot::Sender<()>>,
}

#[derive(Clone)]
pub(crate) struct Toggle {
    state: Arc<Mutex<State>>,
    epoch: StopEpoch,
    queue: mpsc::UnboundedSender<Control>,
}

impl Toggle {
    pub(super) fn new(queue: mpsc::UnboundedSender<Control>) -> Self {
        Self {
            state: Arc::default(),
            epoch: StopEpoch::default(),
            queue,
        }
    }

    pub(crate) fn enable(&self, on: bool) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.enabled = on;
        if !on && let Some(active) = state.active.as_mut() {
            self.revoke(active);
        }
    }

    pub(super) fn set_locked(&self, locked: bool) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .locked = locked;
        if locked {
            self.stop();
        }
    }

    pub(crate) fn press(&self) -> Result<(), &'static str> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if !state.enabled {
            return Err("Desktop control is off or its shortcut is unavailable.");
        }
        if state.locked {
            return Err("The screen is locked.");
        }
        if let Some(active) = state.active.as_mut() {
            if let Some(end) = active.end.take() {
                end.set(false);
            } else {
                self.revoke(active);
            }
            return Ok(());
        }
        let (end, input) = command_input();
        let (cancel, stopped) = oneshot::channel();
        state.active = Some(Active {
            end: Some(end),
            cancel: Some(cancel),
        });
        let request = Command {
            input,
            stopped,
            permit: self.epoch.request(),
            lease: Lease(Arc::clone(&self.state)),
        };
        drop(state);
        self.queue
            .send(Control::Command(Box::new(request)))
            .map_err(|_| "Thalvi is shutting down.")
    }

    fn revoke(&self, active: &mut Active) {
        self.epoch.stop();
        if let Some(end) = active.end.take() {
            end.set(false);
        }
        if let Some(cancel) = active.cancel.take() {
            let _ = cancel.send(());
        }
    }

    pub(super) fn stop(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(active) = state.active.as_mut() else {
            return;
        };
        self.revoke(active);
    }
}

struct Lease(Arc<Mutex<State>>);
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).active = None;
    }
}

pub struct Command {
    input: CommandInput,
    stopped: oneshot::Receiver<()>,
    permit: Permit,
    lease: Lease,
}

impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Control request")
    }
}

enum ResultNotice {
    Cancelled,
    Failed(String),
    Focus(Focus),
}

impl ResultNotice {
    fn finish(self, stopped: bool) -> (Outcome, String) {
        match self {
            Self::Focus(focus @ Focus::Stopped(_)) => (Outcome::Cancelled, focus.notice()),
            Self::Focus(Focus::Focused) if stopped => {
                (Outcome::Cancelled, "Stopped. Switched to Spotify.".into())
            }
            _ if stopped => (Outcome::Cancelled, "Stopped.".into()),
            Self::Cancelled => (Outcome::Cancelled, "Stopped.".into()),
            Self::Failed(reason) => (Outcome::Failed, reason),
            Self::Focus(focus) => (Outcome::Failed, focus.notice()),
        }
    }
}

async fn run_service<H: Host + 'static>(
    host: Arc<H>,
    service: thalvi_desktop::control::Service,
    permit: Permit,
    recorder: &thalvi_desktop::metrics::Recorder,
) -> Focus {
    let start = std::time::Instant::now();
    let focus = tokio::task::spawn_blocking(move || {
        if permit.stopped() {
            return Focus::Stopped(thalvi_desktop::control::Stopped { effect: None });
        }
        host.focus_service(service, &permit)
    })
    .await
    .unwrap_or(Focus::Unconfirmed);
    recorder.metric(
        Event::HostCall,
        focus.outcome(),
        Some(start.elapsed()),
        serde_json::json!({"method":"focus_service"}),
    );
    focus
}

impl<S: Rig> Runner<S> {
    fn record_command(&mut self, text: Option<String>, outcome: Outcome, length_stop: bool) {
        let dictation = self
            .session
            .as_mut()
            .and_then(|session| session.engine.take_dictation());
        if let Some(text) = text.filter(|s| !s.trim().is_empty()) {
            self.history.record_in_background(
                self.config.history,
                Capture {
                    text,
                    target: None,
                    route: Some(CaptureRoute::Control),
                    outcome,
                    cleanup: None,
                    dictation,
                    length_stop,
                },
            );
        }
    }

    pub(super) async fn command(&mut self, command: Command) -> Flow {
        let Command {
            input,
            mut stopped,
            permit,
            lease,
        } = command;
        let Some(Session {
            engine,
            handle,
            frames: Some(frames),
            feeder,
            ..
        }) = self.session.as_mut().filter(|_| !self.paused)
        else {
            self.refuse_unheard(1);
            return Flow::Continue;
        };
        super::stop_watch(&mut self.watch_cancel);
        let mut requests = Requests::carrying(
            &mut self.hold_problem,
            &mut self.command_problem,
            &mut self.unshown,
        );
        self.publisher.woke(None, false);
        self.publisher.mode(Mode::Idle);
        let outcome = if permit.stopped() {
            None
        } else {
            drive(
                async {
                    let capture = engine.capture_control(frames, input);
                    tokio::pin!(capture);
                    tokio::select! {
                        biased;
                        result=&mut capture=>result,
                        _=&mut stopped=>{
                            handle.cancel();
                            feeder.cancel();
                            capture.await
                        }
                    }
                },
                &mut self.control,
                || {
                    handle.cancel();
                    feeder.cancel();
                },
                &mut requests,
            )
            .await
        };
        if outcome.is_none() {
            feeder.cancel();
        }
        if !requests.ended && frames.stopped() && cut_short(outcome.as_ref()) {
            self.stopped_by_lock = Some(Stopped::Words { kept: false });
        }
        let cancelled = requests.ended || permit.stopped();
        let (text, result) = match outcome {
            None => (None, ResultNotice::Cancelled),
            Some(CommandCapture::Cancelled(words)) => (words, ResultNotice::Cancelled),
            Some(CommandCapture::Failed(error, words)) => (
                words,
                ResultNotice::Failed(format!("{error} No command ran.")),
            ),
            Some(CommandCapture::Settled(words)) => {
                let result = if cancelled {
                    ResultNotice::Cancelled
                } else if let Some(Intent::Play { service, .. }) = Intent::parse(&words) {
                    self.publisher.mode(Mode::Delivering(CaptureRoute::Control));
                    let focus = run_service(
                        Arc::clone(self.delivery.host()),
                        service,
                        permit.clone(),
                        engine.recorder(),
                    )
                    .await;
                    ResultNotice::Focus(focus)
                } else {
                    ResultNotice::Failed("Can't do that yet.".into())
                };
                (Some(words), result)
            }
        };
        drop(lease);
        let length_stop = engine.take_length_stop();
        let (history, notice) = result.finish(cancelled || permit.stopped());
        self.record_command(text, history, length_stop);
        self.after_capture(
            requests,
            Mode::Done {
                route: CaptureRoute::Control,
                notice,
                in_window: false,
            },
            None,
        )
    }
}

/// Whether the command's capture began and ended without a final command.
fn cut_short(outcome: Option<&CommandCapture>) -> bool {
    matches!(
        outcome,
        Some(CommandCapture::Cancelled(_) | CommandCapture::Failed(..))
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::EngineLink;
    use thalvi_desktop::config::DesktopConfig;

    #[test]
    fn both_stop_sources_revoke_queued_work_without_a_runner() {
        for key in [true, false] {
            let config = DesktopConfig::from_json_str("{}").unwrap();
            let (link, mut ends, _) = EngineLink::wire(&config, false);
            let toggle = &link.command;
            toggle.enable(true);
            toggle.press().unwrap();
            toggle.press().unwrap();
            let Control::Command(old) = ends.control.try_recv().unwrap() else {
                panic!()
            };
            assert!(!old.permit.stopped());
            if key {
                toggle.press().unwrap();
            } else {
                link.send(Control::Cancel);
            }
            assert!(old.permit.stopped());
            toggle.press().unwrap();
            while let Ok(message) = ends.control.try_recv() {
                assert!(matches!(message, Control::Cancel));
            }
            let stale = old.permit.clone();
            drop(old);
            toggle.press().unwrap();
            let Control::Command(fresh) = ends.control.try_recv().unwrap() else {
                panic!()
            };
            assert_eq!(fresh.permit.step("focus", || 123), Ok(123));
            assert!(
                stale
                    .step("focus", || panic!("stale request reached host"))
                    .is_err()
            );
            toggle.enable(false);
            assert!(fresh.permit.stopped());
            assert!(toggle.press().is_err());
        }
    }
}
