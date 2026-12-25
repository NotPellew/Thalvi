//! Watching the hold keys and the Control key: starting the watch, and what a refusal means.

use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::host::{Desktop, HoldSource, HoldWatch, HostError};

use crate::runner::EngineLink;

/// What watching the hold keys came to.
#[derive(Default)]
pub(crate) struct Held {
    pub(crate) watch: Option<HoldWatch>,
    /// Why this desktop offers no hold key, for Settings.
    pub(crate) unavailable: Option<&'static str>,
    /// What the user is told when the desktop refused the keys.
    pub(crate) refusal: Option<String>,
}

/// Starts watching the changed keys before `write` saves them, so that a desktop that refuses
/// them leaves the old keys in use and the file as it was; `start` is told whether there is a
/// watch to keep. Unchanged keys keep their watch.
pub(crate) fn save_keys<T>(
    previous: &mut Option<HoldWatch>,
    keys_changed: bool,
    start: impl FnOnce(bool) -> Held,
    write: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let next = if keys_changed {
        let next = start(previous.is_some());
        if let Some(refusal) = next.refusal {
            return Err(refusal);
        }
        Some(next.watch)
    } else {
        None
    };
    let saved = write()?;
    if let Some(watch) = next {
        *previous = watch;
    }
    Ok(saved)
}

pub(crate) fn watch_command(config: &DesktopConfig, link: &EngineLink, keeping: bool) -> Held {
    if !config.desktop_control {
        return Held::default();
    }
    let command = link.command.clone();
    command_registration(
        Desktop::watch_control_key(
            &config.control_key,
            move || {
                let _ = command.press();
            },
            link.hold_problems(),
        ),
        keeping,
    )
}

pub(crate) fn command_registration(source: Result<HoldSource, HostError>, keeping: bool) -> Held {
    match source {
        Ok(HoldSource::Watching(watch)) => Held {
            watch: Some(watch),
            ..Held::default()
        },
        Ok(HoldSource::Unavailable(_)) => Held::default(),
        Ok(HoldSource::Refused { reason, watch }) if !keeping => Held {
            watch: Some(watch),
            refusal: Some(format!(
                "Desktop control is unavailable. {reason} The Control key works once that is fixed and the desktop reloads its config."
            )),
            ..Held::default()
        },
        Ok(HoldSource::Refused { reason, .. }) => command_registration(Err(reason), keeping),
        Err(reason) => Held {
            refusal: Some(format!("Desktop control is unavailable. {reason}")),
            ..Held::default()
        },
    }
}

/// Starts reporting the hold and write keys to the engine where the desktop lets the app see
/// them, by a hook or binds of its own. Where the desktop offers no hold key, Settings says so and
/// nothing looks like an error; where the desktop refuses, the refusal says so in plain words, and
/// the rest of the app goes on. `keeping` says that the keys in use stay when the desktop refuses.
pub(crate) fn watch_hold_keys(config: &DesktopConfig, link: &EngineLink, keeping: bool) -> Held {
    let input = link.hold_input();
    let binds = config.keys.clone();
    held(
        Desktop::watch_hold_keys(
            &config.keys,
            move |row, change| {
                if let Some(bind) = binds.get(row) {
                    input.apply(row, bind, change);
                }
            },
            link.hold_problems(),
        ),
        keeping,
    )
}

pub(crate) fn held(source: Result<HoldSource, HostError>, keeping: bool) -> Held {
    match source {
        Ok(HoldSource::Watching(watch)) => Held {
            watch: Some(watch),
            ..Held::default()
        },
        Ok(HoldSource::Unavailable(reason)) => {
            println!("{reason}");
            Held {
                unavailable: Some(reason),
                ..Held::default()
            }
        }
        Ok(HoldSource::Refused { reason, watch }) if !keeping => Held {
            watch: Some(watch),
            refusal: Some(format!(
                "{reason} The hold keys work once that is fixed and the desktop reloads its config; the wake word still works meanwhile."
            )),
            ..Held::default()
        },
        Ok(HoldSource::Refused { reason, .. }) => held(Err(reason), keeping),
        Err(error) => Held {
            refusal: Some(if keeping {
                format!("{error} The keys that were set before still work.")
            } else {
                format!(
                    "{error} Dictating by holding a key does not work until Thalvi is restarted or another key is set; the wake word still works."
                )
            }),
            ..Held::default()
        },
    }
}
