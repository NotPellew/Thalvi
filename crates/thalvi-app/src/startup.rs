//! Whether Thalvi starts when the user logs in: the OS registration behind the Settings switch.

use std::fmt;

use tauri::{AppHandle, Builder, Runtime};

use crate::build::BuildKind;
use crate::switch::{SwitchState, Unavailable};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "linux")]
use linux as os;
#[cfg(target_os = "windows")]
use windows as os;

const TEST_BUILD_REASON: &str =
    "A test build never changes the login entry. Use your usual build to change it.";

/// The name of the login entry, which the system's startup list shows.
pub const APP_NAME: &str = "Thalvi";

/// The argument the login entry passes, so that starting at login stays in the tray.
pub const LOGIN_ARG: &str = "--login";

/// Registers what the startup entry needs from the app.
pub fn register<R: Runtime>(builder: Builder<R>) -> Builder<R> {
    os::register(builder)
}

/// The current user's startup entry.
pub trait Registration {
    /// # Errors
    /// Why the OS could not be asked.
    fn is_enabled(&self) -> Result<bool, String>;
    /// # Errors
    /// Why the entry could not be added.
    fn enable(&self) -> Result<(), String>;
    /// # Errors
    /// Why the entry could not be removed.
    fn disable(&self) -> Result<(), String>;
    /// Removes the entry for every user of this computer that an earlier version wrote, when this
    /// process has the right to. Only Windows ever had one.
    fn remove_machine_entry(&self);
    /// Whether such an entry is still there and would start Thalvi.
    fn starts_for_every_user(&self) -> bool;
    /// Whether the user turned Thalvi off in the system's own startup list, which an entry written
    /// by [`Registration::enable`] would silently override.
    fn turned_off_by_user(&self) -> bool;
    /// Why this session would never run the entry, when it would not.
    fn unavailable(&self) -> Option<Unavailable>;
}

/// The entry in the user's XDG autostart folder or Windows `Run` key.
impl<R: Runtime> Registration for AppHandle<R> {
    fn is_enabled(&self) -> Result<bool, String> {
        os::is_enabled(self)
    }

    fn enable(&self) -> Result<(), String> {
        os::enable(self)
    }

    fn disable(&self) -> Result<(), String> {
        os::disable(self)
    }

    fn remove_machine_entry(&self) {
        os::remove_machine_entry();
    }

    fn starts_for_every_user(&self) -> bool {
        os::starts_for_every_user()
    }

    fn turned_off_by_user(&self) -> bool {
        os::turned_off_by_user()
    }

    fn unavailable(&self) -> Option<Unavailable> {
        os::unavailable()
    }
}

/// Why the switch could not be read or changed; the text is what the user sees.
#[derive(Debug, PartialEq, Eq)]
pub enum StartupError {
    Read(String),
    Change {
        on: bool,
        reason: String,
    },
    /// The OS took the change but the choice could not be written to Thalvi's config.
    Remember {
        reason: String,
    },
    /// The user turned Thalvi off in the system's startup list, so Thalvi left the entry alone.
    TurnedOff,
    /// The user's own entry is off, but one for every user of this computer remains, which only an
    /// administrator can remove.
    EveryUser,
    /// Nothing in this session would run an entry, so none was written.
    Unavailable(String),
    /// The OS took the change but still reports the old state, for example because the user
    /// turned Thalvi off in the system's startup list.
    NotKept {
        on: bool,
    },
}

impl fmt::Display for StartupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(reason) => write!(f, "Thalvi could not check its startup entry: {reason}"),
            Self::Change { on: true, reason } => {
                write!(f, "Thalvi could not be set to start at login: {reason}")
            }
            Self::Change { on: false, reason } => {
                write!(
                    f,
                    "Thalvi could not be stopped from starting at login: {reason}"
                )
            }
            Self::Remember { reason } => write!(
                f,
                "Thalvi changed its startup entry but could not save that choice, so it may be undone when Thalvi next starts: {reason}"
            ),
            Self::TurnedOff => write!(
                f,
                "Thalvi is turned off in the system's list of startup apps. Turn it on there, or switch it off and on here."
            ),
            Self::EveryUser => write!(
                f,
                "An earlier version set Thalvi to start for every user of this computer, so an administrator has to turn that off. Quit Thalvi, then run it as administrator once."
            ),
            Self::Unavailable(reason) => f.write_str(reason),
            Self::NotKept { on: true } => write!(
                f,
                "Thalvi added its startup entry, but the system reports it as off. Check the system's list of startup apps."
            ),
            Self::NotKept { on: false } => write!(
                f,
                "Thalvi removed its startup entry, but the system still reports it as on. Check the system's list of startup apps."
            ),
        }
    }
}

/// Whether the OS will start Thalvi at login.
///
/// # Errors
/// [`StartupError::Read`] when the OS cannot be asked.
pub fn state(registration: &impl Registration) -> Result<bool, StartupError> {
    registration.is_enabled().map_err(StartupError::Read)
}

/// What the Settings switch shows: the OS's state, or why this session offers no switch. A test
/// build never changes the login entry, so it offers no switch for it.
///
/// # Errors
/// [`StartupError::Read`] when the OS cannot be asked.
pub fn switch(
    registration: &impl Registration,
    restore_problem: Option<String>,
    build: BuildKind,
) -> Result<SwitchState, StartupError> {
    if build.test().is_some() {
        return Ok(SwitchState::Unavailable(Unavailable {
            reason: TEST_BUILD_REASON.to_owned(),
            line: None,
        }));
    }
    if let Some(unavailable) = registration.unavailable() {
        return Ok(SwitchState::Unavailable(unavailable));
    }
    Ok(SwitchState::available(
        state(registration)?,
        restore_problem,
    ))
}

/// Adds or removes the startup entry, checks that the OS holds it as asked, then has `remember`
/// save the choice as Thalvi's login preference. A change the OS did not take is not remembered,
/// except switching off while an entry for every user remains: no later start may add the user's
/// entry again. A test build refuses the change.
///
/// # Errors
/// [`StartupError::Unavailable`] when the session would never run the entry,
/// [`StartupError::Change`] when the OS refuses, [`StartupError::NotKept`] when it does not keep the
/// change; the entry is then as the OS reports it, which [`state`] tells. [`StartupError::Remember`]
/// when the entry changed but `remember` failed. [`StartupError::EveryUser`] when switching off left
/// an entry for every user.
pub fn set(
    registration: &impl Registration,
    on: bool,
    build: BuildKind,
    remember: impl FnOnce() -> Result<(), String>,
) -> Result<(), StartupError> {
    if build.test().is_some() {
        return Err(StartupError::Unavailable(TEST_BUILD_REASON.to_owned()));
    }
    if let Some(unavailable) = registration.unavailable() {
        return Err(StartupError::Unavailable(unavailable.reason));
    }
    if on {
        registration.enable()
    } else {
        registration.disable()
    }
    .map_err(|reason| StartupError::Change { on, reason })?;
    if !on && registration.starts_for_every_user() {
        remember().map_err(|reason| StartupError::Remember { reason })?;
        return Err(StartupError::EveryUser);
    }
    if state(registration)? != on {
        return Err(StartupError::NotKept { on });
    }
    remember().map_err(|reason| StartupError::Remember { reason })
}

/// Re-adds the startup entry on start when the user's preference is on: a Windows upgrade removes
/// it, and an `AppImage` that moved needs its path refreshed. First removes a machine-wide entry,
/// whatever the preference. Adds nothing when the preference is off or when the session would never
/// run the entry, and does nothing for a test build, which never rewrites the entry; the switch then
/// says why.
///
/// # Errors
/// [`StartupError::TurnedOff`] when the user turned Thalvi off in the system's startup list,
/// otherwise as [`set`].
pub fn restore(
    registration: &impl Registration,
    preferred: bool,
    build: BuildKind,
) -> Result<(), StartupError> {
    if build.test().is_some() {
        return Ok(());
    }
    registration.remove_machine_entry();
    if !preferred || registration.unavailable().is_some() {
        return Ok(());
    }
    if registration.turned_off_by_user() {
        return Err(StartupError::TurnedOff);
    }
    set(registration, true, build, || Ok(()))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[derive(Clone, Copy, PartialEq)]
    enum Fault {
        /// Reports the entry as off however it is set.
        IgnoresChanges,
        Unreadable,
    }

    /// An OS whose startup entry the test controls.
    #[derive(Default)]
    struct Fake {
        entry: Cell<bool>,
        refuse: Option<&'static str>,
        fault: Option<Fault>,
        turned_off_in_system: bool,
        every_user: bool,
        unavailable: Option<Unavailable>,
        enables: Cell<u32>,
        disables: Cell<u32>,
        machine_removals: Cell<u32>,
    }

    impl Registration for Fake {
        fn is_enabled(&self) -> Result<bool, String> {
            if self.fault == Some(Fault::Unreadable) {
                return Err("the registry is locked".to_owned());
            }
            Ok(self.entry.get())
        }

        fn enable(&self) -> Result<(), String> {
            self.enables.set(self.enables.get() + 1);
            if let Some(reason) = self.refuse {
                return Err(reason.to_owned());
            }
            self.entry.set(self.fault != Some(Fault::IgnoresChanges));
            Ok(())
        }

        fn disable(&self) -> Result<(), String> {
            self.disables.set(self.disables.get() + 1);
            if let Some(reason) = self.refuse {
                return Err(reason.to_owned());
            }
            self.entry.set(self.fault == Some(Fault::IgnoresChanges));
            Ok(())
        }

        fn remove_machine_entry(&self) {
            self.machine_removals.set(self.machine_removals.get() + 1);
        }

        fn starts_for_every_user(&self) -> bool {
            self.every_user
        }

        fn turned_off_by_user(&self) -> bool {
            self.turned_off_in_system
        }

        fn unavailable(&self) -> Option<Unavailable> {
            self.unavailable.clone()
        }
    }

    #[test]
    fn the_entry_is_off_until_enabled_and_each_change_is_read_back() {
        let os = Fake::default();
        assert_eq!(state(&os), Ok(false));
        assert_eq!(set(&os, true, BuildKind::Release, || Ok(())), Ok(()));
        assert_eq!(state(&os), Ok(true), "a later read, such as on relaunch");
        assert_eq!(set(&os, false, BuildKind::Release, || Ok(())), Ok(()));
        assert_eq!(state(&os), Ok(false));
    }

    #[test]
    fn a_failed_change_leaves_the_entry_as_it_was_and_says_whether_it_was_refused_unkept_or_unread()
    {
        type Step = (
            bool,
            bool,
            Result<(), StartupError>,
            Result<bool, StartupError>,
        );
        let reason = || "permission denied".to_owned();
        let locked = || "the registry is locked".to_owned();
        let rows: [(&str, Fake, Vec<Step>); 3] = [
            (
                "refused",
                Fake {
                    refuse: Some("permission denied"),
                    ..Fake::default()
                },
                vec![
                    (
                        false,
                        true,
                        Err(StartupError::Change {
                            on: true,
                            reason: reason(),
                        }),
                        Ok(false),
                    ),
                    (
                        true,
                        false,
                        Err(StartupError::Change {
                            on: false,
                            reason: reason(),
                        }),
                        Ok(true),
                    ),
                ],
            ),
            (
                "not kept",
                Fake {
                    fault: Some(Fault::IgnoresChanges),
                    ..Fake::default()
                },
                vec![
                    (
                        false,
                        true,
                        Err(StartupError::NotKept { on: true }),
                        Ok(false),
                    ),
                    (
                        true,
                        false,
                        Err(StartupError::NotKept { on: false }),
                        Ok(true),
                    ),
                ],
            ),
            (
                "unreadable",
                Fake {
                    fault: Some(Fault::Unreadable),
                    ..Fake::default()
                },
                vec![(
                    false,
                    true,
                    Err(StartupError::Read(locked())),
                    Err(StartupError::Read(locked())),
                )],
            ),
        ];
        for (name, os, steps) in rows {
            for (entry, on, changed, read) in steps {
                os.entry.set(entry);
                assert_eq!(
                    set(&os, on, BuildKind::Release, || Ok(())),
                    changed,
                    "{name} {on}"
                );
                assert_eq!(state(&os), read, "{name} {on}");
            }
        }
        for (on, text) in [
            (
                true,
                "Thalvi could not be set to start at login: permission denied",
            ),
            (
                false,
                "Thalvi could not be stopped from starting at login: permission denied",
            ),
        ] {
            let error = StartupError::Change {
                on,
                reason: reason(),
            };
            assert_eq!(error.to_string(), text);
        }
    }

    #[test]
    fn a_change_is_remembered_only_when_the_os_keeps_it() {
        let remembered = Cell::new(0);
        let remember = || {
            remembered.set(remembered.get() + 1);
            Ok(())
        };
        let os = Fake::default();
        assert_eq!(set(&os, true, BuildKind::Release, remember), Ok(()));
        assert_eq!(remembered.get(), 1);

        for os in [
            Fake {
                refuse: Some("permission denied"),
                ..Fake::default()
            },
            Fake {
                fault: Some(Fault::IgnoresChanges),
                ..Fake::default()
            },
            Fake {
                fault: Some(Fault::Unreadable),
                ..Fake::default()
            },
        ] {
            assert!(set(&os, true, BuildKind::Release, remember).is_err());
        }
        assert_eq!(
            remembered.get(),
            1,
            "a change the OS did not take is not remembered"
        );

        let every_user = Fake {
            every_user: true,
            ..Fake::default()
        };
        assert_eq!(
            set(&every_user, false, BuildKind::Release, remember),
            Err(StartupError::EveryUser)
        );
        assert_eq!(
            remembered.get(),
            2,
            "off is remembered, so that no start adds the user's entry again"
        );

        let error = set(&Fake::default(), true, BuildKind::Release, || {
            Err("disk full".to_owned())
        })
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Thalvi changed its startup entry but could not save that choice, so it may be undone when Thalvi next starts: disk full"
        );
    }

    #[test]
    fn a_wanted_entry_is_put_back_on_start_and_an_unwanted_one_is_left_alone() {
        let missing = Fake::default();
        assert_eq!(restore(&missing, true, BuildKind::Release), Ok(()));
        assert_eq!(state(&missing), Ok(true));

        let moved = Fake::default();
        moved.entry.set(true);
        assert_eq!(restore(&moved, true, BuildKind::Release), Ok(()));
        assert_eq!(
            moved.enables.get(),
            1,
            "the entry is rewritten with the current path"
        );

        for entry in [false, true] {
            let untouched = Fake::default();
            untouched.entry.set(entry);
            assert_eq!(restore(&untouched, false, BuildKind::Release), Ok(()));
            assert_eq!(
                (
                    untouched.entry.get(),
                    untouched.enables.get(),
                    untouched.disables.get()
                ),
                (entry, 0, 0)
            );
            assert_eq!(
                untouched.machine_removals.get(),
                1,
                "a machine-wide entry goes whatever the preference"
            );
        }
    }

    #[test]
    fn a_restore_that_fails_says_why_and_never_overrides_the_systems_startup_list() {
        let refused = Fake {
            refuse: Some("permission denied"),
            ..Fake::default()
        };
        assert_eq!(
            restore(&refused, true, BuildKind::Release)
                .unwrap_err()
                .to_string(),
            "Thalvi could not be set to start at login: permission denied"
        );

        let ignored = Fake {
            fault: Some(Fault::IgnoresChanges),
            ..Fake::default()
        };
        assert_eq!(
            restore(&ignored, true, BuildKind::Release),
            Err(StartupError::NotKept { on: true })
        );

        let off_in_system = Fake {
            turned_off_in_system: true,
            ..Fake::default()
        };
        assert_eq!(
            restore(&off_in_system, true, BuildKind::Release),
            Err(StartupError::TurnedOff)
        );
        assert_eq!(off_in_system.enables.get(), 0);
        assert_eq!(restore(&off_in_system, false, BuildKind::Release), Ok(()));
    }

    #[test]
    fn a_session_that_runs_no_entry_gets_a_reason_instead_of_a_switch_or_an_entry() {
        let reason = Unavailable {
            reason: "Nothing runs it.".to_owned(),
            line: Some("exec-once = thalvi --login".to_owned()),
        };
        let os = Fake {
            unavailable: Some(reason.clone()),
            ..Fake::default()
        };
        assert_eq!(
            switch(&os, None, BuildKind::Release),
            Ok(SwitchState::Unavailable(reason))
        );
        assert_eq!(
            set(&os, true, BuildKind::Release, || Ok(())),
            Err(StartupError::Unavailable("Nothing runs it.".to_owned()))
        );
        assert_eq!(restore(&os, true, BuildKind::Release), Ok(()));
        assert_eq!((os.enables.get(), os.disables.get()), (0, 0));
    }

    #[test]
    fn a_test_build_never_rewrites_the_login_entry_or_changes_its_preference() {
        let test = BuildKind::Test(crate::build::TestBuild {
            pr: 1020,
            commit: "a4c7246",
        });
        let remembered = Cell::new(0);
        let remember = || {
            remembered.set(remembered.get() + 1);
            Ok(())
        };

        let os = Fake::default();
        for on in [true, false] {
            assert_eq!(
                set(&os, on, test, remember),
                Err(StartupError::Unavailable(
                    "A test build never changes the login entry. Use your usual build to change it."
                        .to_owned()
                ))
            );
        }
        assert_eq!(remembered.get(), 0);
        assert_eq!(
            (os.enables.get(), os.disables.get(), os.entry.get()),
            (0, 0, false)
        );

        let moved = Fake::default();
        moved.entry.set(true);
        assert_eq!(restore(&moved, true, test), Ok(()));
        assert_eq!(moved.enables.get(), 0, "no rewrite on start either");
        assert_eq!(moved.machine_removals.get(), 0);

        let unreadable = Fake {
            fault: Some(Fault::Unreadable),
            ..Fake::default()
        };
        assert_eq!(
            switch(&unreadable, None, test),
            Ok(SwitchState::Unavailable(Unavailable {
                reason:
                    "A test build never changes the login entry. Use your usual build to change it."
                        .to_owned(),
                line: None,
            })),
            "no switch is offered, and the OS is not even asked"
        );
    }

    #[test]
    fn the_switch_shows_the_os_state_and_a_restore_problem_only_while_off() {
        let os = Fake::default();
        let problem = Some("Thalvi could not be set to start at login: busy".to_owned());
        assert_eq!(
            switch(&os, problem.clone(), BuildKind::Release),
            Ok(SwitchState::Available {
                on: false,
                problem: problem.clone()
            })
        );
        os.entry.set(true);
        assert_eq!(
            switch(&os, problem, BuildKind::Release),
            Ok(SwitchState::Available {
                on: true,
                problem: None
            })
        );
    }
}
