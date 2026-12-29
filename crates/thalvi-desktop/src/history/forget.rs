//! Deleting a dictation everywhere it is kept: the history, the last draft and the recordings.

use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use crate::draft::Drafts;
use crate::history::{HistoryError, Store};
use crate::metrics::{Dictation, delete_recording};

/// Why a dictation could not be deleted. Shown to the user as written.
#[derive(Debug, thiserror::Error)]
pub enum ForgetError {
    #[error(transparent)]
    History(#[from] HistoryError),
    #[error("The recording in {path} could not be deleted: {source}")]
    Recording {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// Every place that keeps a dictation. A recording goes first, so one that cannot be deleted
/// leaves the entry and the draft to try again from.
pub struct Traces {
    pub history: Arc<Store>,
    pub drafts: Arc<Drafts>,
    /// The folder recordings are written under.
    pub recordings: PathBuf,
}

impl Traces {
    /// Deletes history entry `id` with its recordings and draft; one already gone is no error.
    ///
    /// # Errors
    /// When a file cannot be deleted or the history is damaged.
    pub fn forget_entry(&self, id: u64) -> Result<(), ForgetError> {
        let entries = self.history.list()?;
        let dictation = entries
            .into_iter()
            .find(|entry| entry.id == id)
            .and_then(|entry| entry.dictation);
        if let Some(dictation) = &dictation {
            self.delete_recording(dictation)?;
        }
        self.history.delete(id)?;
        self.discard_draft_of(dictation.as_ref());
        Ok(())
    }

    /// Deletes draft `id` with its history entry and recordings; one already gone is no error.
    ///
    /// # Errors
    /// When a file cannot be deleted or the history is damaged.
    pub fn forget_draft(&self, id: u64) -> Result<(), ForgetError> {
        if let Some(dictation) = self.drafts.dictation(id) {
            self.delete_recording(&dictation)?;
            for entry in self.history.list()? {
                if entry.dictation.as_ref() == Some(&dictation) {
                    self.history.delete(entry.id)?;
                }
            }
        }
        self.drafts.discard(id);
        Ok(())
    }

    /// Deletes every history entry with its recordings and draft. A damaged history is deleted
    /// too, but no longer says which recordings were its own, so those stay.
    ///
    /// # Errors
    /// When a file cannot be read or deleted.
    pub fn forget_history(&self) -> Result<(), ForgetError> {
        let entries = match self.history.list() {
            Err(HistoryError::Corrupt { .. }) => Vec::new(),
            entries => entries?,
        };
        for dictation in entries.iter().filter_map(|entry| entry.dictation.as_ref()) {
            self.delete_recording(dictation)?;
        }
        self.history.clear()?;
        for entry in &entries {
            self.discard_draft_of(entry.dictation.as_ref());
        }
        Ok(())
    }

    fn delete_recording(&self, dictation: &Dictation) -> Result<(), ForgetError> {
        delete_recording(&self.recordings, dictation).map_err(|source| ForgetError::Recording {
            path: self.recordings.join(dictation.to_string()),
            source,
        })
    }

    fn discard_draft_of(&self, dictation: Option<&Dictation>) {
        if let Some(draft) = dictation.and_then(|dictation| self.drafts.of(dictation)) {
            self.drafts.discard(draft);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DesktopConfig;
    use crate::delivery::{Delivery, fakes::FakeHost};
    use crate::draft::Draft;
    use crate::engine::CaptureOutcome;
    use crate::history::{Capture, HistoryConfig};
    use crate::metrics::Recorder;

    const OLD: &str = "2026-12-27/04-13-00";
    const LAST: &str = "2026-12-27/04-21-00";

    struct Kept {
        dir: PathBuf,
        history: Arc<Store>,
        drafts: Arc<Drafts>,
    }

    impl Drop for Kept {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Kept {
        /// Two recorded dictations in the history, the later one also the draft with a correction.
        async fn new(tag: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("thalvi-forget-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let kept = Self {
                history: Arc::new(Store::at(dir.join("history.json"))),
                drafts: Arc::default(),
                dir,
            };
            let delivery = Delivery::new(FakeHost::default());
            let bound = delivery.bind(&Recorder::disabled()).await;
            for name in [OLD, LAST] {
                let dictation = Dictation::try_from(name.to_owned()).unwrap();
                let outcome = if name == LAST {
                    CaptureOutcome::Failed {
                        error: crate::engine::CaptureError::MicStopped,
                        recoverable_text: Some(name.to_owned()),
                    }
                } else {
                    CaptureOutcome::Cancelled {
                        dictated: Some(name.to_owned()),
                    }
                };
                let mut capture = Capture::of(&outcome, None, None).unwrap();
                capture.dictation = Some(dictation.clone());
                let config = DesktopConfig::from_json_str("{}").unwrap().history;
                let entry = kept.history.record(config, capture).unwrap().unwrap();
                let draft = Draft::with_raw(&outcome, None, &bound, None, Some(dictation)).unwrap();
                let draft = kept.drafts.offer(draft);
                kept.history
                    .set_corrected(HistoryConfig::default(), entry, "fixed".to_owned())
                    .unwrap();
                kept.drafts.set_corrected(draft, "fixed".to_owned());
                let folder = kept.recordings().join(name);
                std::fs::create_dir_all(&folder).unwrap();
                for file in ["wake.wav", "speech.wav", "text.txt"] {
                    std::fs::write(folder.join(file), name).unwrap();
                }
            }
            kept
        }

        fn recordings(&self) -> PathBuf {
            self.dir.join("recordings")
        }

        fn forget(&self, act: impl FnOnce(&Traces) -> Result<(), ForgetError>) {
            act(&Traces {
                history: Arc::clone(&self.history),
                drafts: Arc::clone(&self.drafts),
                recordings: self.recordings(),
            })
            .unwrap();
        }

        /// The dictations still in the history and still recorded, and the draft's text.
        fn left(&self) -> (Vec<String>, Vec<&'static str>, Option<String>) {
            (
                self.history
                    .list()
                    .unwrap()
                    .into_iter()
                    .map(|entry| entry.text)
                    .collect(),
                [OLD, LAST]
                    .into_iter()
                    .filter(|name| self.recordings().join(name).exists())
                    .collect(),
                self.drafts.view().map(|draft| draft.original),
            )
        }
    }

    #[tokio::test]
    async fn one_delete_removes_the_entry_the_draft_and_the_recordings_of_that_dictation_only() {
        let kept = Kept::new("draft").await;
        let draft = kept.drafts.view().unwrap().id;
        kept.forget(|traces| traces.forget_draft(draft));
        assert_eq!(kept.left(), (vec![OLD.to_owned()], vec![OLD], None));

        let kept = Kept::new("last-entry").await;
        let last = kept.history.list().unwrap()[0].id;
        kept.drafts.edit("edited".to_owned()).unwrap();
        let picker = || {
            kept.drafts
                .recent(&kept.history.list().unwrap())
                .into_iter()
                .map(|row| row.text)
                .collect::<Vec<_>>()
        };
        assert_eq!(picker(), ["edited"]);
        kept.forget(|traces| traces.forget_entry(last));
        assert_eq!(picker(), Vec::<String>::new());
        assert_eq!(kept.drafts.to_paste(), None);
        assert_eq!(kept.left(), (vec![OLD.to_owned()], vec![OLD], None));

        let kept = Kept::new("old-entry").await;
        let old = kept.history.list().unwrap()[1].id;
        kept.forget(|traces| traces.forget_entry(old));
        let last = LAST.to_owned();
        assert_eq!(kept.left(), (vec![last.clone()], vec![LAST], Some(last)));

        let kept = Kept::new("all").await;
        kept.forget(Traces::forget_history);
        assert_eq!(kept.left(), (vec![], vec![], None));
        assert!(
            !kept.recordings().join("2026-12-27").exists(),
            "an empty day goes with its last dictation"
        );
    }

    #[test]
    fn a_stored_dictation_that_could_leave_the_recordings_folder_is_refused() {
        for name in [
            "../..",
            "2026-12-27/..",
            "2026-12-27",
            "/04-21-00",
            "1/2/3",
            "",
        ] {
            assert!(Dictation::try_from(name.to_owned()).is_err(), "{name}");
        }
        assert!(Dictation::try_from(format!("{LAST}-2")).is_ok());
    }
}
