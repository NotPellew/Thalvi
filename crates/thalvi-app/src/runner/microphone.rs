//! Opening, closing and switching the microphone, and the audio status that says how that went.

use std::time::Duration;

use thalvi_desktop::audio::AudioError;
use thalvi_desktop::chosen::Preload;
use thalvi_desktop::engine::{Screen, UntilLocked};
use tokio::sync::watch;

use super::AudioStatus;
use super::requests::Requests;
use super::rig::{Input, Rig, Session};
use super::run::{Reopen, Runner};
use crate::status::{Failure, FailureKind, Mode};

/// How long replacing a silent stream may take while the status still says listening; a sound system
/// that hangs holds the open for as long as it hangs.
const REPLACE_LIMIT: Duration = Duration::from_secs(1);

impl<S: Rig> Session<S> {
    fn active_device(&self) -> Option<String> {
        self.frames.as_ref()?;
        self.microphone
            .as_ref()
            .and_then(|microphone| microphone.active_name().map(str::to_owned))
    }

    pub(super) fn close_microphone(&mut self) {
        self.engine.stop_listening();
        self.feeder.cancel();
        self.frames = None;
        if let Some(microphone) = &mut self.microphone {
            microphone.pause();
        }
    }

    async fn open_microphone(
        &mut self,
        rig: &S,
        screen: &watch::Receiver<Screen>,
    ) -> Result<(), Failure> {
        let microphone = self.microphone.take().unwrap_or_else(|| {
            rig.input(self.gate.clone(), self.device.clone(), self.metrics.clone())
        });
        let (microphone, frames) = microphone.open().await?;
        self.microphone = Some(microphone);
        self.frames = Some(UntilLocked::new(self.feeder.wrap(frames?), screen));
        Ok(())
    }

    /// Selects `device` for every later open and, while the microphone is open, opens it beside the
    /// open one and swaps them once it works. A device that cannot be opened leaves the open one
    /// running; a crash while opening it loses both.
    async fn switch_microphone(
        &mut self,
        device: Option<String>,
        screen: &watch::Receiver<Screen>,
    ) -> Result<(), Failure> {
        self.device.clone_from(&device);
        let Some(mut microphone) = self.microphone.take() else {
            return Ok(());
        };
        microphone.select(device);
        if self.frames.is_none() {
            self.microphone = Some(microphone);
            return Ok(());
        }
        let (microphone, frames) = microphone.replace().await?;
        self.microphone = Some(microphone);
        let frames = frames?;
        let presses = self.engine.stop_listening();
        self.frames = Some(UntilLocked::new(self.feeder.wrap(frames), screen));
        self.engine.resume_listening(presses);
        Ok(())
    }

    /// Opens the microphone again beside its silent stream and swaps them, so a device that only
    /// paused is never closed. A press meanwhile starts its capture on the new stream. Past
    /// [`REPLACE_LIMIT`] both streams are given up; the audio thread closes them once it returns.
    async fn replace_silent_microphone(
        &mut self,
        screen: &watch::Receiver<Screen>,
    ) -> Result<(), Failure> {
        let Some(microphone) = self.microphone.take() else {
            return Ok(());
        };
        let presses = self.engine.stop_listening();
        let (microphone, frames) = tokio::time::timeout(REPLACE_LIMIT, microphone.replace())
            .await
            .map_err(|_| Failure::of(&AudioError::Stalled))??;
        self.microphone = Some(microphone);
        self.frames = Some(UntilLocked::new(self.feeder.wrap(frames?), screen));
        self.engine.resume_listening(presses);
        self.engine.renew_cues();
        Ok(())
    }
}

impl<S: Rig> Runner<S> {
    pub(super) fn publish_audio(&self) {
        let next = AudioStatus {
            selected: self.config.microphone.clone(),
            active: self.session.as_ref().and_then(Session::active_device),
            paused: self.paused,
            problem: self.microphone_problem.clone(),
        };
        self.audio.send_if_modified(|current| {
            if *current == next {
                return false;
            }
            *current = next;
            true
        });
    }

    pub(super) fn close_microphone(&mut self) {
        if let Some(session) = self.session.as_mut() {
            session.close_microphone();
        }
        self.microphone_problem = None;
        self.level.send_replace(0.0);
        self.publish_audio();
    }

    /// Replaces a stream that went silent while listening; the status only changes if that fails.
    pub(super) async fn microphone_stalled(&mut self) -> Result<(), Failure> {
        let Some(session) = self.session.as_mut() else {
            return Ok(());
        };
        self.key.skip();
        let replaced = session.replace_silent_microphone(&self.screen).await;
        self.publish_audio();
        replaced
    }

    /// Closes a microphone that sent nothing during a capture and schedules its reopening. The
    /// status keeps saying what became of the capture.
    pub(super) fn microphone_silent(&mut self) {
        self.close_microphone();
        self.reopen = Some(Reopen::after(0));
    }

    /// Opens the microphone unless listening is paused; a failure becomes the status.
    pub(super) async fn open_microphone(&mut self) {
        let mut requests = Requests {
            listening_off: self.paused,
            ..Requests::carrying(
                &mut self.hold_problem,
                &mut self.command_problem,
                &mut self.unshown,
            )
        };
        requests.read_queued(&mut self.control);
        self.paused = requests.listening_off;
        self.stopping |= requests.quit;
        self.hold_problem = requests.hold_problem;
        self.command_problem = requests.command_problem;
        self.unshown = requests.unshown;
        self.missed_command |= requests.refused.is_some();
        if let Some(model) = requests.reload {
            self.reload_speech_model(model);
        }
        if let Some(config) = requests.pending {
            self.pending = Some(config);
        }
        if self.paused && !self.stopping {
            self.publisher.mode(Mode::Paused);
        }
        if self.stopping || self.paused || self.pending.is_some() {
            self.publish_audio();
            return;
        }
        if self.reopen.is_none() {
            self.publisher.mode(Mode::Starting);
        }
        self.publish_audio();
        let Some(session) = self.session.as_mut() else {
            return;
        };
        // The cue output was built with the first microphone and can die with the sound system.
        let renew_cues = session.microphone.is_some() || self.reopen.is_some();
        match session.open_microphone(&self.rig, &self.screen).await {
            Ok(()) => {
                if renew_cues {
                    session.engine.renew_cues();
                }
                let reopened = self.reopen.take().is_some();
                self.open_failure = None;
                // What became of a capture stays, as it does while the microphone keeps working.
                let told = self
                    .publisher
                    .failure()
                    .is_some_and(|shown| shown.kind != FailureKind::Other);
                let model_unloaded = session
                    .local
                    .as_ref()
                    .is_some_and(|local| local.device().is_none());
                if !(reopened && told) {
                    self.publisher.microphone_opened(model_unloaded);
                }
            }
            Err(failure) => self.microphone_failed(failure),
        }
        self.publish_audio();
    }

    /// Shows why listening has no microphone, unless the status already says so or still says
    /// where a capture's words went, and schedules the next attempt to reopen it.
    fn microphone_failed(&mut self, failure: Failure) {
        let failures = self.reopen.as_ref().map_or(0, |reopen| reopen.failures + 1);
        match self.publisher.failure() {
            Some(shown) if shown == failure => {
                tracing::warn!(notice = failure.notice, "microphone still unavailable");
            }
            // The overlay shows a failure for 5 s; the attempts at 1 s and 3 s leave a capture's up.
            Some(shown) if shown.kind != FailureKind::Other && failures < 3 => {
                tracing::warn!(notice = failure.notice, "microphone still unavailable");
            }
            _ => self.fail(failure.clone()),
        }
        self.open_failure = Some(failure);
        self.reopen = Some(Reopen::after(failures));
    }

    /// A clip is the only input: the microphone is not open.
    pub(super) fn feed_only(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| session.frames.is_some() && session.active_device().is_none())
    }

    /// Drops a clip's source once it is finished and puts the microphone failure back.
    pub(super) fn end_unopened_feed(&mut self) {
        if self
            .session
            .as_ref()
            .and_then(Session::active_device)
            .is_some()
        {
            return;
        }
        if let Some(session) = self.session.as_mut() {
            session.gate.set_enabled(true);
        }
        self.close_microphone();
        if self.paused || self.stopping {
            return;
        }
        if let Some(failure) = self.open_failure.clone() {
            self.fail(failure);
        }
    }

    /// Opens the selected microphone beside the one open, or says why it could not and leaves the
    /// open one running. `false` when a crash lost both; the microphone then reopens on schedule.
    pub(super) async fn switch_microphone(&mut self) -> bool {
        self.microphone_problem = None;
        if let Some(session) = self.session.as_mut()
            && let Err(failure) = session
                .switch_microphone(self.config.microphone.clone(), &self.screen)
                .await
        {
            tracing::warn!(
                notice = failure.notice,
                "the selected microphone could not be opened"
            );
            if session.microphone.is_none() {
                self.close_microphone();
                self.microphone_failed(failure);
                return false;
            }
            self.microphone_problem = Some(failure.notice);
        }
        self.publish_audio();
        true
    }
}
