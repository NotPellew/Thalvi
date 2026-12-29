//! Watching the hold keys and the Control key: starting the watch, and what a refusal means.

use std::sync::Arc;

use thalvi_desktop::config::DesktopConfig;
use thalvi_desktop::delivery::Delivery;
use thalvi_desktop::host::{Desktop, HoldSource, HoldWatch, HostError};

use crate::runner::{Control, EngineLink};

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
            link.command_problems(),
        ),
        keeping,
    )
}

/// Puts the `next` Control key watch, or none, in place of `previous` after an accepted change.
/// The old key's problem goes first, so one that dropping `previous` reports is still told.
pub(crate) fn replace_command(
    previous: &mut Option<HoldWatch>,
    next: Option<HoldWatch>,
    link: &EngineLink,
    enabled: bool,
) {
    link.command.enable(false);
    link.send(Control::CommandKeyWorks);
    *previous = next;
    link.command.enable(enabled);
}

fn command_registration(source: Result<HoldSource, HostError>, keeping: bool) -> Held {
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
        Ok(HoldSource::Refused { reason, .. }) | Err(reason) => Held {
            refusal: Some(format!("Desktop control is unavailable. {reason}")),
            ..Held::default()
        },
    }
}

/// Starts reporting the hold and write keys to the engine where the desktop lets the app see
/// them, by a hook or binds of its own. Where the desktop offers no hold key, Settings says so and
/// nothing looks like an error; where the desktop refuses, the refusal says so in plain words, and
/// the rest of the app goes on. `keeping` says that the keys in use stay when the desktop refuses.
pub(crate) fn watch_hold_keys(
    config: &DesktopConfig,
    link: &EngineLink,
    delivery: &Arc<Delivery<Desktop>>,
    keeping: bool,
) -> Held {
    let delivery = Arc::clone(delivery);
    let input = link.hold_input();
    let binds = config.keys.clone();
    let control = link.control.clone();
    held(
        Desktop::watch_hold_keys(
            &config.keys,
            move |row, change| {
                if let Some(bind) = binds.get(row) {
                    input.apply(row, bind, change);
                }
            },
            move |key| {
                let _ = control.send(Control::ListKey(key));
            },
            move || {
                let delivery = Arc::clone(&delivery);
                tauri::async_runtime::spawn(async move { delivery.enter_pressed().await });
            },
            link.hold_problems(),
        ),
        keeping,
    )
}

fn held(source: Result<HoldSource, HostError>, keeping: bool) -> Held {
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

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use thalvi_desktop::host::{HoldSource, HoldWatch, HostError};

    use super::*;

    /// A watch that logs its name when it is dropped.
    struct Named(Arc<Mutex<Vec<&'static str>>>, &'static str);

    impl Drop for Named {
        fn drop(&mut self) {
            self.0.lock().unwrap().push(self.1);
        }
    }

    #[test]
    fn only_a_refused_hold_key_is_told_as_a_refusal() {
        const RESTART: &str = "Hook refused. Dictating by holding a key does not work until Thalvi is restarted or another key is set; the wake word still works.";
        // (what the desktop said, whether keys are in use, refusal told, watching, why unavailable)
        type Case = (
            Result<HoldSource, HostError>,
            bool,
            Option<&'static str>,
            bool,
            Option<&'static str>,
        );
        let refused = || Err(HostError::Unsupported("Hook refused.".to_owned()));
        assert_eq!(
            command_registration(Err(HostError::Unsupported("Alt+C is taken.".into())), false)
                .refusal
                .as_deref(),
            Some("Desktop control is unavailable. Alt+C is taken.")
        );
        let cases: Vec<Case> = vec![
            (
                Ok(HoldSource::Watching(HoldWatch::new(()))),
                false,
                None,
                true,
                None,
            ),
            (
                Ok(HoldSource::Unavailable("No release events.")),
                false,
                None,
                false,
                Some("No release events."),
            ),
            (refused(), false, Some(RESTART), false, None),
            (
                refused(),
                true,
                Some("Hook refused. The keys that were set before still work."),
                false,
                None,
            ),
        ];
        for (source, keeping, told, watching, unavailable) in cases {
            let held = held(source, keeping);
            assert_eq!(held.refusal.as_deref(), told);
            assert_eq!(held.watch.is_some(), watching);
            assert_eq!(held.unavailable, unavailable);
        }
    }

    #[test]
    fn a_refused_start_keeps_its_watch_but_a_refused_key_change_drops_it() {
        // (register, reason, refusal at start, refusal when keeping)
        type Case = (
            fn(Result<HoldSource, HostError>, bool) -> Held,
            &'static str,
            &'static str,
            &'static str,
        );
        let cases: [Case; 2] = [
            (
                held,
                "Hyprland refused F9.",
                "Hyprland refused F9. The hold keys work once that is fixed and the desktop reloads its config; the wake word still works meanwhile.",
                "Hyprland refused F9. The keys that were set before still work.",
            ),
            (
                command_registration,
                "Hyprland refused F11.",
                "Desktop control is unavailable. Hyprland refused F11. The Control key works once that is fixed and the desktop reloads its config.",
                "Desktop control is unavailable. Hyprland refused F11.",
            ),
        ];
        for (register, reason, at_start, when_keeping) in cases {
            for keeping in [false, true] {
                let dropped = Arc::new(Mutex::new(Vec::new()));
                let held = register(
                    Ok(HoldSource::Refused {
                        reason: HostError::Unsupported(reason.to_owned()),
                        watch: HoldWatch::new(Named(Arc::clone(&dropped), "waiting")),
                    }),
                    keeping,
                );
                assert_eq!(
                    held.watch.is_some(),
                    !keeping,
                    "start must keep its waiting watch"
                );
                assert_eq!(
                    held.refusal.as_deref(),
                    Some(if keeping { when_keeping } else { at_start })
                );
                assert_eq!(dropped.lock().unwrap().len(), usize::from(keeping));
                drop(held);
                assert_eq!(*dropped.lock().unwrap(), ["waiting"]);
            }
        }
    }

    #[test]
    fn a_refused_key_change_is_not_saved_and_an_accepted_one_is_saved_with_its_watch() {
        // (keys changed, refusal, write fails, result, writes, watches started, dropped in the end)
        type Case = (
            bool,
            Option<&'static str>,
            bool,
            Result<(), &'static str>,
            usize,
            usize,
            &'static [&'static str],
        );
        let cases: [Case; 4] = [
            (
                true,
                Some("Hyprland refused F7."),
                false,
                Err("Hyprland refused F7."),
                0,
                1,
                &["old"],
            ),
            (true, None, false, Ok(()), 1, 1, &["old", "new"]),
            (false, None, false, Ok(()), 1, 0, &["old"]),
            (
                true,
                None,
                true,
                Err("The settings could not be saved."),
                1,
                1,
                &["new", "old"],
            ),
        ];
        for (changed, refusal, write_fails, expected, writes, starts, dropped) in cases {
            let log = Arc::new(Mutex::new(Vec::new()));
            let mut watch = Some(HoldWatch::new(Named(Arc::clone(&log), "old")));
            let (mut started, mut written) = (0, 0);

            let result = save_keys(
                &mut watch,
                changed,
                |keeping| {
                    assert!(keeping, "the old watch is in place when the new starts");
                    assert!(log.lock().unwrap().is_empty(), "the old go only after");
                    started += 1;
                    Held {
                        watch: refusal
                            .is_none()
                            .then(|| HoldWatch::new(Named(Arc::clone(&log), "new"))),
                        refusal: refusal.map(str::to_owned),
                        ..Held::default()
                    }
                },
                || {
                    written += 1;
                    if write_fails {
                        Err("The settings could not be saved.".to_owned())
                    } else {
                        Ok(())
                    }
                },
            );

            let case = format!("{changed} {refusal:?} {write_fails}");
            assert_eq!(result, expected.map_err(str::to_owned), "{case}");
            assert_eq!((written, started), (writes, starts), "{case}");
            assert!(watch.is_some(), "{case}");
            drop(watch);
            assert_eq!(*log.lock().unwrap(), dropped, "{case}");
        }
    }
}
