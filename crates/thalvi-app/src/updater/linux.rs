//! Whether a Linux install can replace itself: only the `AppImage` it runs from, while that file is
//! still there and in a folder its user can write.

use std::path::{Path, PathBuf};

use crate::appimage;
use crate::update::RELEASES_PAGE;

/// Why the running app cannot update itself, in words that say what to do instead.
pub fn unsupported() -> Option<String> {
    Install::of(appimage::path()).unsupported(can_write)
}

/// How this copy of Thalvi was installed, which decides whether it can replace itself.
#[derive(Debug, PartialEq, Eq)]
enum Install {
    /// Running from this `AppImage` file.
    AppImage(PathBuf),
    /// Not from an `AppImage`: a build from source or an unpacked image.
    Loose,
}

impl Install {
    fn of(appimage: Option<PathBuf>) -> Self {
        match appimage {
            Some(path) => Self::AppImage(path),
            None => Self::Loose,
        }
    }

    /// `can_write` tells whether the folder holding the `AppImage` can be written.
    fn unsupported(&self, can_write: impl FnOnce(&Path) -> bool) -> Option<String> {
        match self {
            Self::Loose => Some(format!(
                "Thalvi can update itself only when it runs as the AppImage. Download the newest AppImage from {RELEASES_PAGE} and run that instead."
            )),
            // A restart opens this path again, so without the file an update would close Thalvi for good.
            Self::AppImage(path) if !path.is_file() => Some(format!(
                "Thalvi cannot update itself because {} was moved, renamed or deleted. Quit Thalvi and open the AppImage from where it is now, or download the newest one from {RELEASES_PAGE}.",
                path.display()
            )),
            Self::AppImage(path) => {
                let folder = path.parent().filter(|folder| can_write(folder));
                folder.is_none().then(|| {
                    format!(
                        "Thalvi cannot replace {} because you cannot write to its folder. Move the AppImage to a folder you own, or download the newest one from {RELEASES_PAGE}.",
                        path.display()
                    )
                })
            }
        }
    }
}

/// Whether a new file can be made in `folder`.
fn can_write(folder: &Path) -> bool {
    let probe = folder.join(format!(".thalvi-update-probe-{}", std::process::id()));
    let made = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .is_ok();
    let _ = std::fs::remove_file(&probe);
    made
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_appimage_it_runs_from_still_there_in_a_writable_folder_updates_itself() {
        let from = Some(PathBuf::from("/home/me/Thalvi.AppImage"));
        assert_eq!(
            Install::of(from),
            Install::AppImage(PathBuf::from("/home/me/Thalvi.AppImage"))
        );
        assert_eq!(Install::of(None), Install::Loose);

        let dir = std::env::temp_dir().join(format!("thalvi-updater-image-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Thalvi.AppImage");
        std::fs::write(&path, "image").unwrap();
        let image = Install::AppImage(path.clone());
        assert_eq!(image.unsupported(|folder| folder == dir), None);

        let loose = Install::Loose.unsupported(|_| true).unwrap();
        assert!(
            loose.contains("only when it runs as the AppImage"),
            "{loose}"
        );
        assert!(loose.contains(RELEASES_PAGE), "{loose}");

        let named = path.display().to_string();
        let locked = image.unsupported(|_| false).unwrap();
        assert!(locked.contains(&named), "{locked}");
        assert!(locked.contains("cannot write to its folder"), "{locked}");
        assert!(locked.contains(RELEASES_PAGE), "{locked}");

        std::fs::rename(&path, dir.join("Thalvi-old.AppImage")).unwrap();
        let missing = image.unsupported(|_| true);
        let _ = std::fs::remove_dir_all(&dir);
        let missing = missing.expect("a missing AppImage cannot update itself");
        assert!(missing.contains(&named), "{missing}");
        assert!(missing.contains("moved, renamed or deleted"), "{missing}");
        assert!(missing.contains(RELEASES_PAGE), "{missing}");
    }

    #[test]
    fn a_folder_that_cannot_be_written_is_found_without_leaving_anything_behind() {
        let dir = std::env::temp_dir().join(format!("thalvi-updater-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!can_write(&dir), "a folder that is not there");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(can_write(&dir));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
