//! Explicit clipboard copies. A file paste needs the WAV to outlive its clipboard offer.

use std::io;
use std::path::PathBuf;
use std::time::Duration;

use super::Delivery;
use crate::engine::AudioClip;
use crate::host::{Host, HostError};
use crate::metrics::{Recorder, wav};
use crate::private;

/// The private recording is removed on expiry, failed handoff or shutdown.
pub struct AudioFile(PathBuf);

impl AudioFile {
    fn create(clip: &AudioClip) -> io::Result<Self> {
        let base = dirs::runtime_dir()
            .or_else(dirs::cache_dir)
            .ok_or_else(|| io::Error::other("No temporary user folder is available."))?;
        let dir = base.join("thalvi").join("clipboard");
        private::create_dir(&dir)?;
        let id = getrandom::u64().map_err(io::Error::other)?;
        let path = dir.join(format!("Thalvi-{id:016x}.wav"));
        private::write_atomically(&path, &wav(clip.samples()))?;
        Ok(Self(path))
    }

    /// Keep a pasted file readable while the receiving application imports it.
    pub async fn expire(self) {
        tokio::time::sleep(Duration::from_secs(300)).await;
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

    /// Publish the clip as a file, leaving the choice of destination to the user.
    ///
    /// # Errors
    /// Why the recording could not be written or put on the clipboard.
    pub async fn copy_audio(
        &self,
        recorder: &Recorder,
        clip: AudioClip,
    ) -> Result<AudioFile, HostError> {
        let _clipboard = self.clipboard.lock().await;
        self.call(recorder, "copy_audio", move |host| {
            let file = AudioFile::create(&clip).map_err(|error| {
                HostError::NothingTyped(format!(
                    "Thalvi could not make a temporary WAV file: {error}"
                ))
            })?;
            host.copy_audio(&file.0)?;
            Ok(file)
        })
        .await
    }
}
