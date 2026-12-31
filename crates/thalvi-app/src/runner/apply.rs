//! Applying changed settings to the running engine, rebuilding it when they need that.

use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::hold::Presses;

use super::pressed;
use super::rig::Rig;
use super::run::Runner;
use crate::status::Mode;

impl<S: Rig> Runner<S> {
    /// Brings the stored history within a changed limit now, rather than at the next capture.
    fn take_history(&self, config: &DesktopConfig) {
        if config.history != self.config.history {
            self.history.trim_in_background(config.history);
        }
    }

    /// Applies `config` to the running engine where possible. A failed rebuild keeps the old engine.
    pub(super) async fn apply(&mut self, config: DesktopConfig) {
        let seq = self.publisher.start_apply();
        // No engine runs (the first start failed): a saved config starts one, even when nothing
        // changed, so a downloaded model takes effect. `apply_engine` holds back while paused.
        let start = self.session.is_none();
        let mut microphone_lost = false;
        if start || config != self.config {
            // The engine is rebuilt with the microphone it has; a changed one is opened beside it afterwards.
            let wanted = config.microphone.clone();
            let rest = DesktopConfig {
                microphone: self.config.microphone.clone(),
                ..config
            };
            if start || rest != self.config {
                if !retunes_only(&self.config, &rest) {
                    self.publisher.set_applying(true);
                }
                self.apply_engine(rest).await;
            }
            if !self.stopping && wanted != self.config.microphone {
                self.config.microphone = wanted;
                microphone_lost = !self.switch_microphone().await;
            }
        }
        // A session left without an open microphone (a retune, or a start or rebuild whose
        // open deferred to a pending config) opens it now, unless paused or stopping. One lost in
        // the switch waits for its scheduled reopening.
        if !microphone_lost
            && !self.paused
            && !self.stopping
            && self
                .session
                .as_ref()
                .is_some_and(|session| session.frames.is_none())
        {
            self.open_microphone().await;
        }
        self.publisher.finish_apply(seq);
    }

    async fn apply_engine(&mut self, config: DesktopConfig) {
        if retunes_only(&self.config, &config) {
            if let Some(session) = self.session.as_mut() {
                session.engine.set_recordings(config.recordings);
                session.engine.set_wake_words(config.wake.enabled());
                session.engine.retune(&config).await;
            }
            self.publisher
                .update(|view| view.wake_words = config.wake.enabled());
            self.take_history(&config);
            self.set_learning(config.stt.learn_from_corrections);
            self.set_paste_keys(config.gnome_paste);
            self.config = config.clone();
            if self.session.is_some() || self.paused || self.stopping {
                return;
            }
            // No engine runs: fall through to rebuild so the saved config starts one. The
            // settings above are already stored, so a failed rebuild does not lose them.
        }
        let mut presses = if let Some(session) = self.session.as_mut() {
            session.engine.stop_listening()
        } else {
            let mut presses = Presses::new(self.key_state.clone());
            presses.skip();
            presses
        };
        self.rebuild(config).await;
        if self.stopping {
            return;
        }
        let count = pressed(&mut presses);
        if let Some(session) = self.session.as_mut()
            && session.frames.is_some()
        {
            session.engine.resume_listening(presses);
        }
        self.refuse_unheard(count);
    }

    /// Closes the microphone and replaces the engine by one built from `config`.
    async fn rebuild(&mut self, config: DesktopConfig) {
        if !self.paused {
            self.publisher.mode(Mode::Starting);
        }
        self.close_microphone();
        let Some(built) = self.build_interruptible(&config).await else {
            return;
        };
        match built {
            Ok(session) => {
                if let Some(old) = self.session.replace(session) {
                    old.close().await;
                }
                self.publisher.update(|view| {
                    view.pauses = config.ending_pause;
                    view.wake_words = config.wake.enabled();
                });
                self.take_history(&config);
                self.set_learning(config.stt.learn_from_corrections);
                self.set_paste_keys(config.gnome_paste);
                self.config = config;
                self.load_speech_model();
                self.open_microphone().await;
            }
            Err(failure) => {
                self.open_microphone().await;
                self.fail(failure);
            }
        }
    }
}

/// Whether changing from `old` to `new` rebuilds the engine (closing and reopening the microphone).
pub(crate) fn needs_rebuild(old: &DesktopConfig, new: &DesktopConfig) -> bool {
    let rest = DesktopConfig {
        microphone: old.microphone.clone(),
        ..new.clone()
    };
    rest != *old && !retunes_only(old, &rest)
}

/// Whether `new` differs from `old` only in settings a running engine takes without a rebuild.
fn retunes_only(old: &DesktopConfig, new: &DesktopConfig) -> bool {
    *old == DesktopConfig {
        look: old.look,
        color_scheme: old.color_scheme,
        overlay: old.overlay,
        recordings: old.recordings,
        history: old.history,
        update_channel: old.update_channel,
        start_at_login: old.start_at_login,
        show_in_menu: old.show_in_menu,
        audio: old.audio.clone(),
        wake: new.wake.clone().with_enabled(old.wake.enabled()),
        stt: thalvi_desktop::config::SttConfig {
            learn_from_corrections: old.stt.learn_from_corrections,
            words_folder: old.stt.words_folder.clone(),
            unload_after: old.stt.unload_after,
            ..new.stt.clone()
        },
        desktop_control: old.desktop_control,
        control_key: old.control_key.clone(),
        gnome_paste: old.gnome_paste,
        ..new.clone()
    }
}
