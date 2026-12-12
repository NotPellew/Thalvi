//! Explicit clipboard copies. A file paste needs the WAV to outlive its clipboard offer.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{Delivery, call_host};
use crate::engine::AudioClip;
use crate::host::{AudioDelivery, Host, HostError};
use crate::metrics::{Metrics, Recorder, wav};
use crate::private;

const LIFETIME: Duration = Duration::from_secs(300);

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
        private::write_atomically(&path, &wav(clip.samples()))?;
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
    /// Puts `text` on the clipboard.
    ///
    /// # Errors
    /// Why the clipboard could not be set.
    pub async fn copy_text(&self, recorder: &Recorder, text: &str) -> Result<(), HostError> {
        let owned = text.to_owned();
        self.call(recorder, "copy", move |host| host.copy(&owned))
            .await
    }

    /// A failed or unsupported focus lookup leaves the recording in manual mode.
    pub async fn audio_target(&self, metrics: Metrics) -> Option<H::Target> {
        call_host(
            std::sync::Arc::clone(&self.host),
            &metrics,
            "audio_target",
            H::audio_target,
        )
        .await
        .ok()
        .flatten()
    }

    /// Publish the clip and request paste only for a T3 window bound during the hold.
    ///
    /// # Errors
    /// Why the recording could not be written or put on the clipboard.
    pub async fn copy_audio(
        &self,
        recorder: &Recorder,
        clip: AudioClip,
        t3: Option<H::Target>,
    ) -> Result<(AudioFile, AudioDelivery), HostError> {
        let _clipboard = self.clipboard.lock().await;
        let call = if t3.is_some() {
            "paste_audio"
        } else {
            "copy_audio"
        };
        self.call(recorder, call, move |host| {
            let file = AudioFile::create(&clip).map_err(|error| {
                HostError::NothingTyped(format!(
                    "Thalvi could not make a temporary WAV file: {error}"
                ))
            })?;
            let outcome = host.copy_audio(&file.0, t3.as_ref())?;
            Ok((file, outcome))
        })
        .await
    }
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
