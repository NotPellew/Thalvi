//! Control key transitions happen at the source, independently of runner progress.

use super::{
    Control,
    requests::{Requests, drive},
    rig::{Rig, Session},
    run::{Flow, Runner},
};
use crate::status::Mode;
use std::sync::{Arc, Mutex, PoisonError};
use thalvi_desktop::capture::CaptureRoute;
use thalvi_desktop::control::{
    CommandCapture, CommandInput, Intent, Permit, Playback, StopEpoch, command_input,
};
use thalvi_desktop::engine::CaptureError;
use thalvi_desktop::history::{Capture, Outcome};
use thalvi_desktop::hold::HoldInput;
use thalvi_desktop::host::Host;
use thalvi_desktop::metrics::Event;
use tokio::sync::{mpsc, oneshot};

#[derive(Default)]
struct State {
    enabled: bool,
    active: Option<Active>,
}

struct Active {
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

    pub(crate) fn press(&self) -> Result<(), &'static str> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if !state.enabled {
            return Err("Desktop control is off or its shortcut is unavailable.");
        }
        if let Some(active) = state.active.as_mut() {
            self.revoke(active);
            return Ok(());
        }
        let input = command_input();
        let (cancel, stopped) = oneshot::channel();
        state.active = Some(Active {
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
    input: (HoldInput, CommandInput),
    stopped: oneshot::Receiver<()>,
    permit: Permit,
    lease: Lease,
}

impl std::fmt::Debug for Command {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Control request")
    }
}

enum Turn {
    Listen(String),
    Off(String),
}

fn playback_result(playback: &Playback, stopped: bool) -> (Outcome, String) {
    match playback {
        Playback::Stopped(_) => (Outcome::Cancelled, playback.notice()),
        Playback::Playing { .. } if stopped => (
            Outcome::Cancelled,
            "Stopped. Playback may have started.".into(),
        ),
        _ if stopped => (Outcome::Cancelled, "Stopped.".into()),
        Playback::Playing { .. } => (Outcome::Accepted, playback.notice()),
        _ => (Outcome::Failed, playback.notice()),
    }
}

async fn run_service<H: Host + 'static>(
    host: Arc<H>,
    request: thalvi_desktop::control::PlayRequest,
    permit: Permit,
    recorder: &thalvi_desktop::metrics::Recorder,
) -> Playback {
    let start = std::time::Instant::now();
    let playback = tokio::task::spawn_blocking(move || {
        if permit.stopped() {
            return Playback::Stopped(thalvi_desktop::control::Stopped { effect: None });
        }
        host.play_service(&request, &permit)
    })
    .await
    .unwrap_or(Playback::Unconfirmed);
    recorder.metric(
        Event::HostCall,
        playback.outcome(),
        Some(start.elapsed()),
        serde_json::json!({"method":"play_service"}),
    );
    playback
}

impl<S: Rig> Runner<S> {
    pub(super) async fn command(&mut self, command: Command) -> Flow {
        let Command {
            mut input,
            mut stopped,
            permit,
            lease,
        } = command;
        let mut prompt = "Control on. Listening for a command.".to_owned();
        loop {
            let mut requests = Requests::default();
            let turn = self
                .command_turn(input, &mut stopped, &permit, prompt, &mut requests)
                .await;
            match turn {
                Turn::Listen(notice)
                    if !permit.stopped()
                        && !self.feed_only()
                        && !requests.ended
                        && requests.pending.is_none()
                        && requests.reload.is_none() =>
                {
                    self.hold_problem = requests.hold_problem;
                    input = command_input();
                    prompt = format!("Control on. {notice}");
                    self.publisher.mode(Mode::Done {
                        route: CaptureRoute::Control,
                        notice,
                    });
                }
                Turn::Off(notice) | Turn::Listen(notice) => {
                    drop(lease);
                    return self.after_capture(
                        requests,
                        Mode::Done {
                            route: CaptureRoute::Control,
                            notice,
                        },
                        None,
                    );
                }
            }
        }
    }

    async fn command_turn(
        &mut self,
        input: (HoldInput, CommandInput),
        stopped: &mut oneshot::Receiver<()>,
        permit: &Permit,
        prompt: String,
        requests: &mut Requests,
    ) -> Turn {
        let Some(Session {
            engine,
            handle,
            frames: Some(frames),
            feeder,
            ..
        }) = self.session.as_mut().filter(|_| !self.paused)
        else {
            return Turn::Off("Control off. The microphone is unavailable.".to_owned());
        };
        super::stop_watch(&mut self.watch_cancel);
        requests.hold_problem = self.hold_problem.take();
        self.publisher.woke(None, false);
        self.publisher.mode(Mode::Idle);
        let outcome = if permit.stopped() {
            None
        } else {
            drive(
                async {
                    let capture = engine.listen_command(frames, input, prompt);
                    tokio::pin!(capture);
                    tokio::select! {
                        biased;
                        result=&mut capture=>result,
                        _=stopped=>{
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
                requests,
            )
            .await
        };
        if outcome.is_none() {
            feeder.cancel();
        }
        if requests.ended || permit.stopped() {
            return Turn::Off("Stopped.".into());
        }
        let words = match outcome {
            None | Some(CommandCapture::Cancelled(_)) => return Turn::Off("Stopped.".into()),
            Some(CommandCapture::Failed(
                CaptureError::NothingHeard
                | CaptureError::NoWords(_)
                | CaptureError::HeldSilence(_),
                _,
            )) => return Turn::Listen("No words heard. Try again.".into()),
            Some(CommandCapture::Failed(error, _)) => {
                return Turn::Off(format!("{error} No command ran. Control off."));
            }
            Some(CommandCapture::Settled(words)) => words,
        };
        let Some(Intent::Play { service, query }) = Intent::parse(&words) else {
            return Turn::Listen("Can't do that yet. Try “Play a song on Spotify.”".into());
        };
        self.publisher.mode(Mode::Delivering(CaptureRoute::Control));
        let playback = run_service(
            Arc::clone(self.delivery.host()),
            thalvi_desktop::control::PlayRequest {
                service,
                query: query.to_owned(),
                shortcut: self.config.control_key.clone(),
                metrics: engine.recorder().metrics(),
            },
            permit.clone(),
            engine.recorder(),
        )
        .await;
        let (outcome, notice) = playback_result(&playback, permit.stopped());
        self.history.record_in_background(
            self.config.history,
            Capture {
                text: words,
                target: None,
                route: Some(CaptureRoute::Control),
                outcome,
                cleanup: None,
            },
        );
        Turn::Listen(notice)
    }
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
            assert_eq!(fresh.permit.step("playback", || 123), Ok(123));
            assert!(
                stale
                    .step("playback", || panic!("stale request reached host"))
                    .is_err()
            );
            toggle.enable(false);
            assert!(fresh.permit.stopped());
            assert!(toggle.press().is_err());
        }
    }
}
