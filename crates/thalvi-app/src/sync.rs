//! Syncs the word list and replacements with other computers through the folder the user chose.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::time::Duration;

use thalvi_desktop::config::words::Book;
use thalvi_desktop::private::write_atomically;
use tokio::sync::{mpsc, oneshot};

/// How long the folder has before Settings says that it does not answer.
const ANSWER_LIMIT: Duration = Duration::from_secs(5);

/// What a pass over the folder is to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Pass {
    /// Merge this computer's file, then write it, after a local edit.
    Write,
    /// Merge every computer's file, then write this one's.
    Read,
}

/// The app around the folder.
pub(crate) trait Local: Clone + Send + 'static {
    /// The folder chosen now.
    fn folder(&self) -> Option<PathBuf>;
    /// This computer's records as the last save left them, unless another folder than `folder` is
    /// chosen or the config file still holds the lists.
    fn copy(&self, folder: &Path) -> Option<Book>;
    /// Merges the copies found in `folder`, unless another folder was chosen meanwhile.
    fn merge(&self, folder: &Path, copies: Vec<Book>) -> Result<(), String>;
    /// Shows what is wrong with the folder and its files, and the lists as they are now.
    fn show(&self, notes: Vec<String>);
}

/// The files in the folder that can't be used, each with what Settings says about it.
type Unusable = BTreeMap<String, String>;

/// Runs the passes asked for, one after another. Each works on a thread of its own, because a
/// folder on a network or a sleeping disk can hold one up for as long as it likes.
pub(crate) async fn drive(mut asked: mpsc::UnboundedReceiver<Pass>, local: impl Local) {
    let mut unusable = Unusable::new();
    let mut next = None;
    loop {
        let wanted = match next.take() {
            Some(wanted) => wanted,
            None => match asked.recv().await {
                Some(wanted) => wanted,
                None => return,
            },
        };
        let Some(folder) = local.folder() else {
            unusable.clear();
            local.show(Vec::new());
            continue;
        };
        let (done, mut outcome) = oneshot::channel();
        let (at, known, app) = (folder.clone(), unusable.clone(), local.clone());
        std::thread::spawn(move || {
            let _ = done.send(pass(&at, wanted, known, &app));
        });
        let mut limit = pin!(tokio::time::sleep(ANSWER_LIMIT));
        let mut waiting = true;
        loop {
            tokio::select! {
                result = &mut outcome => {
                    local.show(match result {
                        Ok(Ok(files)) => {
                            unusable = files;
                            unusable.values().cloned().collect()
                        }
                        Ok(Err(problem)) => vec![problem],
                        Err(_) => vec!["The sync folder could not be read.".to_owned()],
                    });
                    break;
                }
                () = &mut limit, if waiting => {
                    waiting = false;
                    local.show(vec![unreachable(&folder, "it does not answer")]);
                }
                request = asked.recv() => {
                    let Some(request) = request else { return };
                    next = next.max(Some(request));
                    if local.folder().as_ref() != Some(&folder) {
                        unusable.clear();
                        break;
                    }
                }
            }
        }
    }
}

fn unreachable(folder: &Path, reason: &str) -> String {
    format!(
        "The sync folder {} can't be used: {reason}. Dictation goes on with this computer's copy, and Thalvi tries again when it starts or Settings opens.",
        folder.display()
    )
}

/// One pass over `folder`: which of its files can't be used, when `known` were before it, or why
/// the folder can't be.
fn pass(
    folder: &Path,
    wanted: Pass,
    known: Unusable,
    local: &impl Local,
) -> Result<Unusable, String> {
    let failed = |error: std::io::Error| unreachable(folder, &error.to_string());
    let Some(book) = local.copy(folder) else {
        return Ok(known);
    };
    let mut unusable = known;
    if wanted == Pass::Read {
        let (copies, skipped) = copies(folder).map_err(failed)?;
        local.merge(folder, copies)?;
        unusable = skipped;
    }
    let name = book.file_name();
    let path = folder.join(&name);
    let (kept, in_the_way) = match std::fs::read(&path) {
        Ok(kept) => match Book::parse(&kept) {
            Ok(copy) => {
                // This computer may know less than its file does, once restored from a backup.
                local.merge(folder, vec![copy])?;
                (Some(kept), None)
            }
            Err(error) => (None, Some(error.to_string())),
        },
        Err(error) if error.kind() == ErrorKind::NotFound => (None, None),
        Err(error) => (None, Some(error.to_string())),
    };
    let Some(book) = local.copy(folder) else {
        return Ok(unusable);
    };
    unusable.remove(&name);
    if let Some(reason) = in_the_way {
        // A newer Thalvi may have written it, and nobody else has what it holds.
        let note = format!(
            "This computer's file {name} in the sync folder can't be used: {reason}. Thalvi leaves it as it is, so other computers don't get this computer's changes. To share them again, move that file out of the folder."
        );
        unusable.insert(name, note);
        return Ok(unusable);
    }
    let json = book.to_json().map_err(|error| error.to_string())?;
    if kept.as_deref() == Some(json.as_bytes()) {
        return Ok(unusable);
    }
    // A missing folder is an unplugged disk or a share that is not mounted, so it is not made.
    write_atomically(&path, json.as_bytes()).map_err(failed)?;
    Ok(unusable)
}

/// The usable copies in `folder`, and why each other file of that name was skipped.
fn copies(folder: &Path) -> std::io::Result<(Vec<Book>, Unusable)> {
    let (mut copies, mut skipped) = (Vec::new(), Unusable::new());
    for file in std::fs::read_dir(folder)? {
        let name = file?.file_name();
        let Some(name) = name.to_str().filter(|name| Book::is_file_name(name)) else {
            continue;
        };
        let read = std::fs::read(folder.join(name))
            .map_err(|error| error.to_string())
            .and_then(|json| Book::parse(&json).map_err(|error| error.to_string()));
        match read {
            Ok(book) => copies.push(book),
            Err(reason) => {
                let note = format!(
                    "Skipped {name} in the sync folder: {reason}. What it held before stays in use."
                );
                skipped.insert(name.to_owned(), note);
            }
        }
    }
    Ok((copies, skipped))
}

#[cfg(test)]
mod tests;
