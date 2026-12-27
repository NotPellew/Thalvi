//! Whether a Linux session runs the login entry, and the advice Hyprland needs instead.

use tauri::{AppHandle, Builder, Runtime};
use tauri_plugin_autostart::ManagerExt;

use thalvi_desktop::host::Session;

use super::{APP_NAME, LOGIN_ARG};
use crate::switch::Unavailable;

/// Adds the plugin that writes the XDG autostart file.
pub fn register<R: Runtime>(builder: Builder<R>) -> Builder<R> {
    builder.plugin(
        tauri_plugin_autostart::Builder::new()
            .app_name(APP_NAME)
            .arg(LOGIN_ARG)
            .build(),
    )
}

pub fn is_enabled<R: Runtime>(app: &AppHandle<R>) -> Result<bool, String> {
    app.autolaunch()
        .is_enabled()
        .map_err(|error| error.to_string())
}

pub fn enable<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    app.autolaunch().enable().map_err(|error| error.to_string())
}

pub fn disable<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    app.autolaunch()
        .disable()
        .map_err(|error| error.to_string())
}

/// XDG autostart is per user here; Thalvi never wrote a system-wide file.
pub fn remove_machine_entry() {}

pub fn starts_for_every_user() -> bool {
    false
}

/// The plugin's entry is an XDG autostart file, which the user's system startup list governs.
pub fn turned_off_by_user() -> bool {
    false
}

/// Why this session would never run the entry, when it would not.
pub fn unavailable() -> Option<Unavailable> {
    unavailable_on(Session::detect().ok(), hyprland::unavailable)
}

/// GNOME runs XDG autostart entries itself, so its login switch is the plain OS entry; only
/// Hyprland needs advice. `hyprland` is asked only on Hyprland.
fn unavailable_on(
    session: Option<Session>,
    hyprland: impl FnOnce() -> Option<Unavailable>,
) -> Option<Unavailable> {
    match session {
        Some(Session::Hyprland) => hyprland(),
        Some(Session::Gnome) | None => None,
    }
}

/// Hyprland runs only the `exec-once` lines of `hyprland.conf`. A session manager such as uwsm
/// runs XDG autostart entries by starting systemd's `xdg-desktop-autostart.target`; that target
/// being up is what tells an entry will be read.
mod hyprland {
    use std::process::Command;

    use crate::appimage;
    use crate::startup::LOGIN_ARG;
    use crate::switch::Unavailable;

    pub fn unavailable() -> Option<Unavailable> {
        if autostart_runs(&target_state()) {
            return None;
        }
        Some(no_autostart(launcher().as_deref()))
    }

    /// Empty when `systemctl` is missing or fails, as on a session without a systemd user manager.
    fn target_state() -> String {
        Command::new("systemctl")
            .args([
                "--user",
                "show",
                "--property=ActiveState",
                "--value",
                "xdg-desktop-autostart.target",
            ])
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
            .unwrap_or_default()
    }

    /// `activating` counts: an entry that starts Thalvi at login runs while the target is still coming up.
    fn autostart_runs(active_state: &str) -> bool {
        matches!(active_state, "active" | "activating")
    }

    /// The `AppImage` when there is one, since the executable then sits in a temporary mount.
    fn launcher() -> Option<String> {
        appimage::path()
            .or_else(|| std::env::current_exe().ok())
            .and_then(|path| path.to_str().map(str::to_owned))
    }

    fn no_autostart(launcher: Option<&str>) -> Unavailable {
        let (reason, line) = match launcher {
            Some(path) => (
                "Hyprland does not start login entries by itself, so a switch here would do nothing. To start Thalvi at login, add this line to hyprland.conf:",
                Some(exec_once(path)),
            ),
            None => (
                "Hyprland does not start login entries by itself, so a switch here would do nothing. To start Thalvi at login, add an exec-once line to hyprland.conf that runs Thalvi with --login.",
                None,
            ),
        };
        Unavailable {
            reason: reason.to_owned(),
            line,
        }
    }

    /// `exec-once` runs its value with `sh -c`, and `hyprland.conf` reads `#` as a comment unless doubled.
    fn exec_once(path: &str) -> String {
        let safe = !path.is_empty()
            && path
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_-./:@%+=,".contains(&byte));
        let quoted = if safe {
            path.to_owned()
        } else {
            format!("'{}'", path.replace('\'', r"'\''"))
        };
        format!("exec-once = {quoted} {LOGIN_ARG}").replace('#', "##")
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn only_a_started_autostart_target_means_login_entries_run() {
            for (state, runs) in [
                ("active", true),
                ("activating", true),
                ("inactive", false),
                ("failed", false),
                ("", false),
            ] {
                assert_eq!(autostart_runs(state), runs, "{state:?}");
            }
        }

        #[test]
        fn the_line_for_hyprland_conf_quotes_what_the_shell_and_the_config_would_misread() {
            for (path, line) in [
                (
                    "/home/me/Thalvi.AppImage",
                    "exec-once = /home/me/Thalvi.AppImage --login",
                ),
                (
                    "/home/me/My Apps/Thalvi.AppImage",
                    "exec-once = '/home/me/My Apps/Thalvi.AppImage' --login",
                ),
                (
                    "/home/me/it's $HOME;x/thalvi",
                    r"exec-once = '/home/me/it'\''s $HOME;x/thalvi' --login",
                ),
                (
                    "/home/me/#1/thalvi",
                    "exec-once = '/home/me/##1/thalvi' --login",
                ),
            ] {
                assert_eq!(exec_once(path), line, "{path}");
            }
        }

        #[test]
        fn the_note_carries_the_line_unless_the_path_is_unknown() {
            let known = no_autostart(Some("/opt/thalvi"));
            assert_eq!(
                known.line.as_deref(),
                Some("exec-once = /opt/thalvi --login")
            );
            let unknown = no_autostart(None);
            assert_eq!(unknown.line, None);
            assert!(unknown.reason.contains("exec-once"));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::process::Command;

    use super::*;
    use crate::appimage;
    use crate::build::BuildKind;
    use crate::startup::{APP_NAME, LOGIN_ARG, restore, set};

    #[test]
    fn only_hyprland_gets_login_advice_and_gnome_keeps_the_plain_os_entry() {
        let advice = || {
            Some(Unavailable {
                reason: "Hyprland advice".to_owned(),
                line: None,
            })
        };
        for (session, shown) in [
            (Some(Session::Hyprland), true),
            (Some(Session::Gnome), false),
            (None, false),
        ] {
            let mut asked = false;
            let result = unavailable_on(session, || {
                asked = true;
                advice()
            });
            assert_eq!(result.is_some(), shown, "{session:?}");
            assert_eq!(asked, shown, "{session:?}: Hyprland alone is asked");
        }
    }

    const LAUNCH_TEST: &str =
        "startup::linux::tests::a_login_entry_starts_an_appimage_whose_path_contains_a_space";

    /// The entry goes into the home folder and names `APPIMAGE`, so each path runs in a child
    /// process with its own of both.
    #[test]
    fn a_login_entry_starts_an_appimage_whose_path_contains_a_space() {
        if let Some(home) = std::env::var_os("THALVI_LOGIN_TEST_HOME").map(PathBuf::from) {
            let appimage = appimage::path().unwrap();
            fs::create_dir_all(appimage.parent().unwrap()).unwrap();
            fs::write(&appimage, "#!/bin/sh\necho \"started with $*\"\n").unwrap();
            fs::set_permissions(&appimage, fs::Permissions::from_mode(0o700)).unwrap();
            let entry = home.join(".config/autostart/Thalvi.desktop");
            fs::create_dir_all(entry.parent().unwrap()).unwrap();
            let unquoted = format!(
                "[Desktop Entry]\nType=Application\nName=Thalvi\nExec={} --login",
                appimage.display()
            );
            fs::write(&entry, unquoted).unwrap();

            let app = tauri::test::mock_builder()
                .plugin(
                    tauri_plugin_autostart::Builder::new()
                        .app_name(APP_NAME)
                        .arg(LOGIN_ARG)
                        .build(),
                )
                .build(tauri::test::mock_context(tauri::test::noop_assets()))
                .unwrap();
            assert_eq!(restore(app.handle(), true, BuildKind::Release), Ok(()));
            let launched = Command::new("gio")
                .arg("launch")
                .arg(&entry)
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&launched.stdout),
                "started with --login\n",
                "{}",
                String::from_utf8_lossy(&launched.stderr)
            );

            assert_eq!(
                set(app.handle(), false, BuildKind::Release, || Ok(())),
                Ok(())
            );
            assert!(!entry.exists(), "switching off removes the entry");
            return;
        }

        for path in ["Thalvi_0.1.5_amd64 (1).AppImage", "My Apps/Thalvi.AppImage"] {
            let home = std::env::temp_dir().join(format!("thalvi-login-{}", std::process::id()));
            let child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", LAUNCH_TEST, "--nocapture"])
                .env("THALVI_LOGIN_TEST_HOME", &home)
                .env("HOME", &home)
                .env("APPIMAGE", home.join(path))
                .env_remove("HYPRLAND_INSTANCE_SIGNATURE")
                .env_remove("XDG_CURRENT_DESKTOP")
                .output()
                .unwrap();
            let _ = fs::remove_dir_all(&home);
            assert!(
                child.status.success(),
                "{path}: {}",
                String::from_utf8_lossy(&child.stderr)
            );
        }
    }
}
