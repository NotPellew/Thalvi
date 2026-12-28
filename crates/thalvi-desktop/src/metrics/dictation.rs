//! The name of one dictation, which is also the folder of its recordings.

use std::fmt::{self, Display};
use std::io;
use std::path::Path;

use jiff::ZonedDateTime;
use serde::{Deserialize, Serialize};

/// The folder of one wake's recordings: `<date>/<time>` in local time, with `-2`, `-3` for
/// wakes within the same second. Nothing exists on disk until a file is written into it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct Dictation(String);

/// A stored name that is no `<date>/<time>`; joined to the recordings folder it could leave it.
#[derive(Debug, thiserror::Error)]
#[error("\"{0}\" does not name a dictation")]
pub struct NotADictation(String);

impl TryFrom<String> for Dictation {
    type Error = NotADictation;

    fn try_from(name: String) -> Result<Self, NotADictation> {
        let part = |part: &str| {
            part.starts_with(|c: char| c.is_ascii_digit())
                && part.chars().all(|c| c.is_ascii_digit() || c == '-')
        };
        if name
            .split_once('/')
            .is_some_and(|(date, time)| part(date) && part(time))
        {
            Ok(Self(name))
        } else {
            Err(NotADictation(name))
        }
    }
}

impl From<Dictation> for String {
    fn from(dictation: Dictation) -> Self {
        dictation.0
    }
}

/// Deletes what was recorded of `dictation` under `root`, if anything was, and the day's folder
/// once it is empty.
pub(crate) fn delete_recording(root: &Path, dictation: &Dictation) -> io::Result<()> {
    let dir = root.join(&dictation.0);
    match std::fs::remove_dir_all(&dir) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    if let Some(day) = dir.parent() {
        // Fails while the day holds other dictations, which is what keeps them.
        let _ = std::fs::remove_dir(day);
    }
    Ok(())
}

impl Display for Dictation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Names dictation folders by the second they began.
#[derive(Default)]
pub(super) struct Names {
    last: String,
    repeats: u32,
}

impl Names {
    pub(super) fn next(&mut self, at: &ZonedDateTime) -> Dictation {
        let name = at.strftime("%Y-%m-%d/%H-%M-%S").to_string();
        if name == self.last {
            self.repeats += 1;
            return Dictation(format!("{name}-{}", self.repeats + 1));
        }
        self.last.clone_from(&name);
        self.repeats = 0;
        Dictation(name)
    }
}
