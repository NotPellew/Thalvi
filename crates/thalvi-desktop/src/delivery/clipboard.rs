//! Explicit clipboard copies. A file paste needs the WAV to outlive its clipboard offer.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{Delivery, Lock, call_host};
use crate::engine::{AudioClip, Screen};
use crate::host::{AudioDelivery, CopyKind, Host, HostError, Restored};
use crate::metrics::{Event, Metrics, RECORDING_RATE, Recorder, wav};
use crate::private;
use tokio::sync::watch;

const LIFETIME: Duration = Duration::from_secs(300);

/// How long after the last key of a paste the clipboard gets back what it held.
pub(super) const RESTORE_AFTER: Duration = Duration::from_millis(500);

/// Where a recording is pasted: the window bound at key-down, unless paste is off, its app is
/// skipped or it is a terminal. Every app by default.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "RawAudio")]
pub struct AudioConfig {
    paste: bool,
    /// Hyprland classes or Windows executables, trimmed.
    skip: Vec<String>,
}

impl AudioConfig {
    #[must_use]
    pub fn paste(&self) -> bool {
        self.paste
    }

    fn skips(&self, app: &str) -> bool {
        self.skip
            .iter()
            .any(|skipped| skipped.eq_ignore_ascii_case(app))
    }
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            paste: true,
            skip: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAudio {
    #[serde(default = "on")]
    paste: bool,
    #[serde(default)]
    skip: Vec<String>,
}

impl TryFrom<RawAudio> for AudioConfig {
    type Error = &'static str;

    fn try_from(raw: RawAudio) -> Result<Self, Self::Error> {
        let skip = raw
            .skip
            .iter()
            .map(|app| match app.trim() {
                "" => Err("audio.skip needs an app name in each entry."),
                app => Ok(app.to_owned()),
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            paste: raw.paste,
            skip,
        })
    }
}

const fn on() -> bool {
    true
}

fn directory() -> io::Result<PathBuf> {
    dirs::runtime_dir()
        .or_else(dirs::cache_dir)
        .map(|base| base.join("thalvi").join("clipboard"))
        .ok_or_else(|| io::Error::other("No temporary user folder is available."))
}

fn remove_expired(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|name| name.strip_prefix("Thalvi-"))
            .and_then(|name| {
                name.strip_suffix(".wav")
                    .or_else(|| name.strip_suffix(".wav.tmp"))
            })
        else {
            continue;
        };
        if id.len() == 16
            && id.bytes().all(|b| b.is_ascii_hexdigit())
            && let Ok(metadata) = entry.metadata()
            && metadata.is_file()
            && let Ok(modified) = metadata.modified()
            && modified.elapsed().is_ok_and(|age| age >= LIFETIME)
        {
            drop(AudioFile(entry.path()));
        }
    }
}

/// A lock before the clipboard handoff leaves the clip with the runner for the next unlock.
pub enum AudioCopy {
    Published(AudioFile, AudioDelivery),
    Deferred(AudioClip),
}

/// The private recording is removed on expiry, failed handoff or shutdown.
pub struct AudioFile(PathBuf);

impl AudioFile {
    /// Retry expired files left by a crash or a receiving app holding the file open.
    pub fn cleanup() {
        if let Ok(dir) = directory() {
            remove_expired(&dir);
        }
    }

    fn create(clip: &AudioClip) -> io::Result<Self> {
        let dir = directory()?;
        private::create_dir(&dir)?;
        remove_expired(&dir);
        let id = getrandom::u64().map_err(io::Error::other)?;
        let path = dir.join(format!("Thalvi-{id:016x}.wav"));
        private::write_atomically(&path, &wav(RECORDING_RATE, clip.samples()))?;
        Ok(Self(path))
    }

    /// Keep a pasted file readable while the receiving application imports it.
    pub async fn expire(self) {
        tokio::time::sleep(LIFETIME).await;
        drop(self);
    }
}

impl Drop for AudioFile {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.0)
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(kind = ?error.kind(), "could not delete a temporary audio copy");
        }
    }
}

impl<H: Host + 'static> Delivery<H> {
    /// Asks the host to put the clipboard back [`RESTORE_AFTER`] from now, instead of after an
    /// earlier paste.
    pub(super) fn restore_later(&self, metrics: Metrics) {
        let host = Arc::clone(&self.host);
        let clipboard = Arc::clone(&self.clipboard);
        let due = tokio::time::Instant::now() + RESTORE_AFTER;
        let restore = tokio::spawn(async move {
            tokio::time::sleep_until(due).await;
            // A new paste can abort this task while it waits here, before host work starts.
            let _clipboard = clipboard.lock().await;
            match call_host(host, &metrics, "restore_clipboard", H::restore_clipboard).await {
                Ok(restored) => record_restore(&metrics, restored),
                Err(HostError::Unsupported(_)) => {}
                Err(error) => {
                    tracing::warn!("The clipboard was not put back after a paste: {error}");
                }
            }
        });
        let earlier = self
            .restore
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(restore);
        if let Some(earlier) = earlier {
            earlier.abort();
        }
    }

    /// Puts `text` on the clipboard.
    ///
    /// # Errors
    /// Why the clipboard could not be set.
    pub async fn copy_text(&self, recorder: &Recorder, text: &str) -> Result<(), HostError> {
        let owned = text.to_owned();
        self.call(recorder, "copy", move |host| {
            host.copy(&owned, CopyKind::Requested)
        })
        .await
    }

    /// The window a recording may be pasted into, as `config` allows. A failed or unsupported
    /// focus lookup leaves the recording on the clipboard.
    pub async fn audio_target(&self, metrics: Metrics, config: &AudioConfig) -> Option<H::Target> {
        if !config.paste {
            return None;
        }
        let config = config.clone();
        call_host(
            Arc::clone(&self.host),
            &metrics,
            "audio_target",
            move |host| {
                Ok(host.audio_target()?.filter(|target| {
                    !host.is_terminal(target)
                        && host
                            .writing_target(target)
                            .is_ok_and(|window| !config.skips(window.app()))
                }))
            },
        )
        .await
        .ok()
        .flatten()
    }

    /// Publish the clip and request paste only for a window bound during the hold.
    ///
    /// # Errors
    /// Why the recording could not be written or put on the clipboard.
    pub async fn copy_audio(
        &self,
        recorder: &Recorder,
        clip: AudioClip,
        target: Option<H::Target>,
        screen: &watch::Receiver<Screen>,
    ) -> Result<AudioCopy, HostError> {
        let lock = Lock::watch(screen);
        let _clipboard = self.clipboard.lock().await;
        let call = if target.is_some() {
            "paste_audio"
        } else {
            "copy_audio"
        };
        self.call(recorder, call, move |host| {
            if lock.stopped() {
                return Ok(AudioCopy::Deferred(clip));
            }
            let file = AudioFile::create(&clip).map_err(|error| {
                HostError::NothingTyped(format!(
                    "Thalvi could not make a temporary WAV file: {error}"
                ))
            })?;
            if lock.stopped() {
                return Ok(AudioCopy::Deferred(clip));
            }
            let outcome = host.copy_audio(&file.0, target.as_ref())?;
            Ok(AudioCopy::Published(file, outcome))
        })
        .await
    }
}

/// Records what a clipboard restore did, as counts and the snapshot's latency, never contents.
fn record_restore(metrics: &Metrics, restored: Restored) {
    let (outcome, snapshot, fields) = match restored {
        Restored::Back {
            formats,
            bytes,
            skipped_formats,
            snapshot,
        } => (
            "restored",
            Some(snapshot),
            json!({"formats": formats, "bytes": bytes, "skipped_formats": skipped_formats}),
        ),
        Restored::Newer => ("newer", None, json!({})),
        Restored::Kept { why, snapshot } => ("kept", Some(snapshot), json!({"why": why})),
        Restored::Nothing => ("nothing", None, json!({})),
    };
    metrics.metric(Event::ClipboardRestore, outcome, snapshot, fields);
}

#[test]
fn cleanup_only_removes_expired_audio_copies_and_interrupted_writes() {
    use std::fs::{File, create_dir, remove_dir_all};
    use std::time::SystemTime;

    let dir = std::env::temp_dir().join(format!(
        "thalvi-clipboard-{:016x}",
        getrandom::u64().unwrap()
    ));
    create_dir(&dir).unwrap();
    let old = SystemTime::now() - Duration::from_secs(301);
    let expired = [
        "Thalvi-1234567890abcdef.wav",
        "Thalvi-1234567890abcdef.wav.tmp",
    ];
    let unrelated = [
        "Thalvi-meeting.wav",
        "other.tmp",
        "Thalvi-0123456789abcdef.txt",
    ];
    for name in expired.into_iter().chain(unrelated) {
        File::create(dir.join(name))
            .unwrap()
            .set_modified(old)
            .unwrap();
    }
    let fresh = dir.join("Thalvi-fedcba0987654321.wav");
    File::create(&fresh).unwrap();
    remove_expired(&dir);
    for name in expired {
        assert!(!dir.join(name).exists(), "{name}");
    }
    for name in unrelated {
        assert!(dir.join(name).exists(), "{name}");
    }
    assert!(fresh.exists());
    remove_dir_all(dir).unwrap();
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{AudioClip, AudioConfig, AudioCopy, Screen, watch};
    use crate::delivery::Delivery;
    use crate::delivery::fakes::FakeHost;
    use crate::host::HostError;
    use crate::metrics::Recorder;

    fn audio(json: serde_json::Value) -> AudioConfig {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn audio_pastes_into_every_app_unless_set_otherwise() {
        for (read, paste, written) in [
            (json!({}), true, json!({"paste": true, "skip": []})),
            (
                json!({"paste": false}),
                false,
                json!({"paste": false, "skip": []}),
            ),
            (
                json!({"skip": [" Slack.exe "]}),
                true,
                json!({"paste": true, "skip": ["Slack.exe"]}),
            ),
        ] {
            let config = audio(read.clone());
            assert_eq!(config.paste(), paste, "{read}");
            assert_eq!(serde_json::to_value(&config).unwrap(), written, "{read}");
            assert_eq!(audio(written), config, "{read}");
        }
        for bad in [
            json!({"skip": ["  "]}),
            json!({"paste": "no"}),
            json!({"apps": []}),
        ] {
            assert!(
                serde_json::from_value::<AudioConfig>(bad.clone()).is_err(),
                "{bad}"
            );
        }
    }

    #[tokio::test]
    async fn a_lock_while_waiting_for_the_clipboard_keeps_audio_for_unlock_without_pasting() {
        let delivery = Delivery::new(FakeHost::default());
        let recorder = Recorder::disabled();
        let target = delivery
            .audio_target(recorder.metrics(), &AudioConfig::default())
            .await;
        let (sender, screen) = watch::channel(Screen::default());
        let busy = delivery.clipboard.lock().await;
        let clip = AudioClip::test_clip(vec![123, 456]);
        let mut copy = std::pin::pin!(delivery.copy_audio(&recorder, clip, target, &screen));
        assert!(futures_util::poll!(&mut copy).is_pending());
        sender.send_modify(|state| state.set(true));
        sender.send_modify(|state| state.set(false));
        drop(busy);
        let AudioCopy::Deferred(clip) = copy.await.unwrap() else {
            panic!("published the recording after a lock");
        };
        assert_eq!(clip.samples(), [123, 456]);
        assert_eq!(delivery.host.calls(), ["audio_target"]);
    }

    #[tokio::test]
    async fn a_recording_is_pasted_into_the_focused_app_unless_paste_is_off_the_app_is_skipped_or_it_is_a_terminal()
     {
        let gone = HostError::NothingTyped("No window is focused.".to_owned());
        for (host, config, pastes, asked) in [
            (FakeHost::default(), json!({}), true, true),
            (FakeHost::default(), json!({"paste": false}), false, false),
            (
                FakeHost::default(),
                json!({"skip": ["t3 code"]}),
                false,
                true,
            ),
            (
                FakeHost::default(),
                json!({"skip": ["Slack.exe"]}),
                true,
                true,
            ),
            (FakeHost::default().terminal(), json!({}), false, true),
            (
                FakeHost::default().failing("audio_target", gone),
                json!({}),
                false,
                true,
            ),
        ] {
            let delivery = Delivery::new(host);
            let target = delivery
                .audio_target(Recorder::disabled().metrics(), &audio(config.clone()))
                .await;
            assert_eq!(target.is_some(), pastes, "{config}");
            assert_eq!(
                delivery.host.calls().contains(&"audio_target".to_owned()),
                asked,
                "{config}"
            );
        }
    }
}
