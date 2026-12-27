//! Syncs the word list and replacements with other computers through the folder the user chose.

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
    /// Write this computer's file after a local edit.
    Write,
    /// Merge every computer's file, then write this one's.
    Read,
}

/// The app around the folder.
pub(crate) trait Local: Clone + Send + 'static {
    /// The folder chosen now.
    fn folder(&self) -> Option<PathBuf>;
    /// This computer's records, unless the config file still holds the lists.
    fn copy(&self) -> Option<Book>;
    /// Merges the copies found in `folder`, unless another folder was chosen meanwhile.
    fn merge(&self, folder: &Path, copies: Vec<Book>) -> Result<(), String>;
    /// Shows what is wrong with the folder and its files, and the lists as they are now.
    fn show(&self, notes: Vec<String>);
}

/// Runs the passes asked for, one after another. Each works on a thread of its own, because a
/// folder on a network or a sleeping disk can hold one up for as long as it likes.
pub(crate) async fn drive(mut asked: mpsc::UnboundedReceiver<Pass>, local: impl Local) {
    let mut skipped = Vec::new();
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
            skipped.clear();
            local.show(Vec::new());
            continue;
        };
        let (done, mut outcome) = oneshot::channel();
        let (at, app) = (folder.clone(), local.clone());
        std::thread::spawn(move || {
            let _ = done.send(pass(&at, wanted, &app));
        });
        let mut limit = pin!(tokio::time::sleep(ANSWER_LIMIT));
        let mut waiting = true;
        loop {
            tokio::select! {
                result = &mut outcome => {
                    let problem = match result {
                        Ok(Ok(files)) => {
                            skipped = files.unwrap_or(skipped);
                            None
                        }
                        Ok(Err(problem)) => Some(problem),
                        Err(_) => Some("The sync folder could not be read.".to_owned()),
                    };
                    let notes = problem.map_or_else(|| skipped.clone(), |problem| vec![problem]);
                    local.show(notes);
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
                        skipped.clear();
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

/// One pass over `folder`: the files a read skipped with the reasons, or why the folder can't be used.
fn pass(folder: &Path, wanted: Pass, local: &impl Local) -> Result<Option<Vec<String>>, String> {
    let failed = |error: std::io::Error| unreachable(folder, &error.to_string());
    let Some(own) = local.copy() else {
        return Ok(None);
    };
    let skipped = if wanted == Pass::Read {
        let (copies, skipped) = copies(folder, &own.file_name()).map_err(failed)?;
        local.merge(folder, copies)?;
        Some(skipped)
    } else {
        None
    };
    let Some(book) = local
        .copy()
        .filter(|_| local.folder().as_deref() == Some(folder))
    else {
        return Ok(skipped);
    };
    let json = book.to_json().map_err(|error| error.to_string())?;
    let path = folder.join(book.file_name());
    if !std::fs::read(&path).is_ok_and(|kept| kept == json.as_bytes()) {
        // A missing folder is an unplugged disk or a share that is not mounted, so it is not made.
        write_atomically(&path, json.as_bytes()).map_err(failed)?;
    }
    Ok(skipped)
}

/// The usable copies in `folder`, and why each other file of that name was skipped. The `own` file
/// is written again after this, so nothing needs to be said about it.
fn copies(folder: &Path, own: &str) -> std::io::Result<(Vec<Book>, Vec<String>)> {
    let (mut copies, mut skipped) = (Vec::new(), Vec::new());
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
            Err(_) if name == own => {}
            Err(reason) => skipped.push(format!(
                "Skipped {name} in the sync folder: {reason}. What it held before stays in use."
            )),
        }
    }
    skipped.sort_unstable();
    Ok((copies, skipped))
}

#[cfg(test)]
mod tests;
