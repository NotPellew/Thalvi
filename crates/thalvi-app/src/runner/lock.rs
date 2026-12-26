//! The screen lock: nothing is recorded behind it, and what it stopped is told after the unlock.

use std::future::pending;
use std::rc::Rc;

use thalvi_desktop::audio::AudioError;
use thalvi_desktop::engine::{AudioClip, CaptureError, CaptureOutcome, Screen};
use thalvi_desktop::host::Desktop;
use thalvi_desktop::report::UserError;

use super::rig::Rig;
use super::run::{Flow, Runner};
use super::settle::copy_recording;
use super::{Control, EngineLink};
use crate::status::{Failure, FailureKind, LighterModel, Mode};

/// What the lock stopped or hid, to tell once the screen is unlocked.
pub(super) enum Stopped {
    /// A dictation or a command; whether its words are the last dictation.
    Words { kept: bool },
    /// An audio recording, which reaches the clipboard only then.
    Recording(AudioClip),
    /// A delivery that had begun, and how it ended behind the lock screen.
    Delivery(Mode, Option<LighterModel>),
}

impl Stopped {
    /// What the lock made of `outcome`; `None` when the user had cancelled the capture.
    pub(super) fn of(outcome: &CaptureOutcome) -> Option<Self> {
        match outcome {
            CaptureOutcome::Failed {
                recoverable_text, ..
            } => Some(Self::Words {
                kept: recoverable_text
                    .as_ref()
                    .is_some_and(|text| !text.trim().is_empty()),
            }),
            CaptureOutcome::Accepted(_) | CaptureOutcome::Cancelled { .. } => None,
        }
    }
}

/// What `outcome` is once the screen was locked before its delivery: its words are only kept.
pub(super) fn withheld(outcome: CaptureOutcome) -> CaptureOutcome {
    let recoverable_text = match outcome {
        CaptureOutcome::Accepted(request) => Some(request.text),
        CaptureOutcome::Failed {
            recoverable_text, ..
        } => recoverable_text,
        cancelled @ CaptureOutcome::Cancelled { .. } => return cancelled,
    };
    CaptureOutcome::Failed {
        error: AudioError::ScreenLocked.into(),
        recoverable_text,
    }
}

impl EngineLink {
    /// Where the desktop reports that the screen was locked or unlocked.
    pub(super) fn screen_lock(&self) -> impl Fn(bool) + Send + 'static {
        let (command, key, screen) = (self.command.clone(), self.key.clone(), self.screen.clone());
        move |locked| {
            // A command is revoked before its capture ends, so it ends as cancelled. After the
            // unlock the keys work before the engine listens for them.
            command.set_locked(locked);
            key.set_locked(locked);
            screen.send_modify(|state: &mut Screen| state.set(locked));
        }
    }
}

/// Follows the screen lock on a thread of its own. Without the desktop's signal the screen counts
/// as unlocked, and the log says so once.
pub(super) fn follow_screen(on_change: impl Fn(bool) + Send + 'static) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("thalvi-screen".to_owned())
        .spawn(move || {
            let on_change: Rc<dyn Fn(bool)> = Rc::new(on_change);
            let error = Desktop::watch_screen_lock(&on_change);
            on_change(false);
            tracing::warn!("a recording goes on when the screen is locked: {error}");
        })
        .map(drop)
}

impl<S: Rig> Runner<S> {
    /// Listens to nothing until the screen is unlocked; the controls still work.
    pub(super) async fn while_locked(&mut self) -> Flow {
        if let Some(config) = self.pending.take() {
            self.apply(config).await;
            return Flow::Continue;
        }
        let frames = self.session.as_mut().and_then(|session| {
            session.feeder.cancel();
            session.frames.as_mut()
        });
        let lost = async {
            match frames {
                Some(frames) => frames.discard().await,
                None => pending().await,
            }
        };
        let screen = &mut self.screen;
        let unlocked = async {
            // Without anyone to report an unlock the app is quitting, which the controls say.
            if screen.wait_for(|screen| !screen.is_locked()).await.is_err() {
                pending::<()>().await;
            }
        };
        tokio::select! {
            biased;
            () = unlocked => Flow::Continue,
            control = self.control.recv() => match control {
                Some(Control::Feed(feed)) => {
                    feed.refuse("The screen is locked.");
                    Flow::Continue
                }
                Some(control) => self.handle(control).await,
                None => Flow::Quit,
            },
            error = lost => self.stopped_listening(error.into()).await,
        }
    }

    /// Shows how a capture or a paste ended, or keeps it for the unlock.
    pub(super) fn show_result(&mut self, mode: Mode, offer: Option<LighterModel>) {
        if !self.screen.borrow().is_locked() {
            self.publisher.mode_with(mode, offer);
            return;
        }
        if self.stopped_by_lock.is_none() && !matches!(mode, Mode::Idle) {
            self.stopped_by_lock = Some(Stopped::Delivery(mode, offer));
        }
        self.publisher.mode(Mode::Idle);
    }

    /// Says what the lock stopped, now that the user is back.
    pub(super) async fn tell_stopped(&mut self) {
        let Some(stopped) = self.stopped_by_lock.take() else {
            return;
        };
        let error = CaptureError::from(AudioError::ScreenLocked);
        let mode = match (stopped, self.session.as_ref()) {
            // Listening was turned off since, which the status says instead.
            (Stopped::Delivery(Mode::Done { .. }, _), _) if self.paused => return,
            (Stopped::Delivery(mode, offer), _) => {
                self.publisher.mode_with(mode, offer);
                return;
            }
            (Stopped::Recording(clip), Some(session)) => {
                copy_recording(
                    &self.delivery,
                    session.engine.recorder(),
                    &mut self.audio_copies,
                    clip,
                    None,
                    Some(error),
                )
                .await
            }
            (stopped, _) => {
                let kept = matches!(stopped, Stopped::Words { kept: true });
                let mut failure = Failure::of(&error);
                failure.kind = FailureKind::Delivery;
                if let Some(notice) = error.kept_notice().filter(|_| kept) {
                    failure.notice = notice;
                }
                println!("{}", failure.notice);
                Mode::Failed(failure)
            }
        };
        self.publisher.mode(mode);
    }
}
