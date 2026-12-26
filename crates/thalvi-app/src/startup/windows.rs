//! The login entry on Windows: the current user's `Run` key, the Task Manager toggle beside it, and
//! the entry for every user that an earlier version wrote when run as administrator.

use auto_launch::{AutoLaunch, WindowsEnableMode};
use tauri::{Builder, Runtime};
use windows_registry::{CURRENT_USER, Key, LOCAL_MACHINE};

use super::{APP_NAME, LOGIN_ARG};
use crate::switch::Unavailable;

/// The registry's `HRESULT` for a missing key or value.
const NOT_FOUND: i32 = 0x8007_0002_u32.cast_signed();

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// The registry key Windows records a Task Manager or Settings toggle in, apart from the `Run` entry.
const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

/// Windows needs no plugin: the entry is written directly.
pub fn register<R: Runtime>(builder: Builder<R>) -> Builder<R> {
    builder
}

/// The plugin's default mode writes the machine's `Run` key whenever the process may.
fn entry() -> Result<AutoLaunch, String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    Ok(AutoLaunch::new(
        APP_NAME,
        &exe.display().to_string(),
        WindowsEnableMode::CurrentUser,
        &[LOGIN_ARG],
    ))
}

/// Either hive's entry starts Thalvi. `auto-launch` would also let the machine's off toggle hide the
/// user's own entry.
pub fn is_enabled<A>(_: &A) -> Result<bool, String> {
    starts(CURRENT_USER)
        .and_then(|user| Ok(user || starts(LOCAL_MACHINE)?))
        .map_err(|error| error.to_string())
}

/// An unreadable entry counts as none here; [`is_enabled`] then says why it cannot be read.
pub fn starts_for_every_user() -> bool {
    matches!(starts(LOCAL_MACHINE), Ok(true))
}

fn starts(hive: &Key) -> windows_registry::Result<bool> {
    match hive.open(RUN_KEY).and_then(|key| key.get_type(APP_NAME)) {
        Ok(_) => Ok(!toggled_off(hive)),
        Err(error) if error.code().0 == NOT_FOUND => Ok(false),
        Err(error) => Err(error),
    }
}

fn toggled_off(hive: &Key) -> bool {
    hive.open(KEY)
        .and_then(|key| key.get_value(APP_NAME))
        .is_ok_and(|value| is_off(&value))
}

pub fn enable<A>(_: &A) -> Result<(), String> {
    entry()?.enable().map_err(|error| error.to_string())
}

/// `auto-launch` also removes the machine's entry where it may.
pub fn disable<A>(_: &A) -> Result<(), String> {
    entry()?.disable().map_err(|error| error.to_string())
}

/// Without administrator rights the machine's keys cannot be opened for writing, and the entry
/// stays. An off toggle for it moves to the user's, so that no restore overrides it.
pub fn remove_machine_entry() {
    let Ok(run) = LOCAL_MACHINE.options().read().write().open(RUN_KEY) else {
        return;
    };
    if run.get_type(APP_NAME).is_err() {
        return;
    }
    if let Ok(toggles) = LOCAL_MACHINE.options().read().write().open(KEY)
        && let Ok(toggle) = toggles.get_value(APP_NAME)
    {
        if is_off(&toggle)
            && let Err(error) = CURRENT_USER
                .create(KEY)
                .and_then(|key| key.set_value(APP_NAME, &toggle))
        {
            tracing::warn!(%error, "the machine-wide startup entry stays: its off toggle could not be kept");
            return;
        }
        if let Err(error) = toggles.remove_value(APP_NAME) {
            tracing::warn!(%error, "the machine-wide startup toggle could not be removed");
        }
    }
    if let Err(error) = run.remove_value(APP_NAME) {
        tracing::warn!(%error, "the machine-wide startup entry could not be removed");
    }
}

/// Whether the user turned Thalvi off in the system's own startup list.
pub fn turned_off_by_user() -> bool {
    toggled_off(CURRENT_USER)
}

/// The `Run` key is the OS's own startup list on Windows, so every session runs an entry.
pub fn unavailable() -> Option<Unavailable> {
    None
}

/// The first byte has bit 0 set when the entry is disabled (`03`, `07`) and clear when it is
/// enabled (`02`, `06`); a disabled value then carries the time it was turned off.
fn is_off(value: &[u8]) -> bool {
    value.first().is_some_and(|first| first & 1 == 1)
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RegOverridePredefKey,
    };
    use windows_registry::Type;

    use super::*;
    use crate::build::BuildKind;
    use crate::startup::{Registration, StartupError, restore, set};

    const LOGIN_TEST: &str = "startup::windows::tests::login_writes_only_the_users_entry_and_clears_an_old_machine_wide_one";
    const ON: [u8; 12] = [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    const OFF: [u8; 12] = [3, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8];

    /// This module's entry without a Tauri app, which a Windows test binary cannot load.
    struct Login;

    impl Registration for Login {
        fn is_enabled(&self) -> Result<bool, String> {
            is_enabled(self)
        }

        fn enable(&self) -> Result<(), String> {
            enable(self)
        }

        fn disable(&self) -> Result<(), String> {
            disable(self)
        }

        fn remove_machine_entry(&self) {
            remove_machine_entry();
        }

        fn starts_for_every_user(&self) -> bool {
            starts_for_every_user()
        }

        fn turned_off_by_user(&self) -> bool {
            turned_off_by_user()
        }

        fn unavailable(&self) -> Option<Unavailable> {
            unavailable()
        }
    }

    /// Points a predefined hive of this process at a key made for the test.
    #[expect(unsafe_code, reason = "no safe wrapper redirects a predefined hive")]
    fn redirect(hive: HKEY, to: &Key) {
        // SAFETY: `to` is an open key, and the override holds its own reference to it.
        unsafe { RegOverridePredefKey(hive, Some(HKEY(to.as_raw()))) }
            .ok()
            .unwrap();
    }

    /// Adds or removes the rule that keeps this user from writing the stand-in for the machine's
    /// `Run` key, which is how that key looks to a process without administrator rights.
    fn deny_machine_writes(root: &str, change: &str) {
        let script = format!(
            "$key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey(\
               '{root}\\machine\\{RUN_KEY}', 'ReadWriteSubTree', 'ReadPermissions,ChangePermissions'); \
             $user = [Security.Principal.WindowsIdentity]::GetCurrent().User; \
             $acl = $key.GetAccessControl('Access'); \
             $null = $acl.{change}((New-Object Security.AccessControl.RegistryAccessRule(\
               $user, 'SetValue', 'Deny'))); \
             $key.SetAccessControl($acl)"
        );
        let status = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            // A PowerShell 7 module path, as CI's shell passes on, breaks Windows PowerShell.
            .env_remove("PSModulePath")
            .status()
            .unwrap();
        assert!(status.success(), "{change}");
    }

    fn registered(hive: &Key) -> bool {
        hive.open(RUN_KEY)
            .and_then(|key| key.get_string(APP_NAME))
            .is_ok()
    }

    fn entries() -> (bool, bool) {
        (registered(LOCAL_MACHINE), registered(CURRENT_USER))
    }

    /// What an earlier version wrote when run as administrator, on a clean user.
    fn old_machine_entry(toggle: [u8; 12]) {
        let _ = CURRENT_USER
            .create(RUN_KEY)
            .and_then(|key| key.remove_value(APP_NAME));
        let _ = CURRENT_USER
            .create(KEY)
            .and_then(|key| key.remove_value(APP_NAME));
        LOCAL_MACHINE
            .create(RUN_KEY)
            .and_then(|key| key.set_string(APP_NAME, "old"))
            .unwrap();
        LOCAL_MACHINE
            .create(KEY)
            .and_then(|key| key.set_bytes(APP_NAME, Type::Bytes, &toggle))
            .unwrap();
    }

    /// The hives are redirected for a whole process, so the cases run in a child of their own.
    #[test]
    fn login_writes_only_the_users_entry_and_clears_an_old_machine_wide_one() {
        let Ok(root) = std::env::var("THALVI_LOGIN_TEST_KEY") else {
            let root = format!(r"Software\ThalviTests\login-{}", std::process::id());
            let child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", LOGIN_TEST, "--nocapture"])
                .env("THALVI_LOGIN_TEST_KEY", &root)
                .output()
                .unwrap();
            if !child.status.success() {
                deny_machine_writes(&root, "RemoveAccessRule");
            }
            CURRENT_USER.remove_tree(&root).unwrap();
            assert!(
                child.status.success(),
                "{}{}",
                String::from_utf8_lossy(&child.stdout),
                String::from_utf8_lossy(&child.stderr)
            );
            return;
        };
        let machine = CURRENT_USER.create(format!(r"{root}\machine")).unwrap();
        let user = CURRENT_USER.create(format!(r"{root}\user")).unwrap();
        redirect(HKEY_LOCAL_MACHINE, &machine);
        redirect(HKEY_CURRENT_USER, &user);
        let switch = |on| set(&Login, on, BuildKind::Release, || Ok(()));

        assert_eq!(switch(true), Ok(()));
        assert_eq!(entries(), (false, true), "only the user's entry is written");
        assert_eq!(switch(false), Ok(()));
        assert_eq!(entries(), (false, false));

        // An elevated process may write the machine's keys.
        for preferred in [true, false] {
            old_machine_entry(ON);
            assert_eq!(restore(&Login, preferred, BuildKind::Release), Ok(()));
            assert_eq!(entries(), (false, preferred), "elevated, {preferred}");
        }
        old_machine_entry(ON);
        assert_eq!(switch(false), Ok(()));
        assert_eq!(entries(), (false, false), "elevated, switched off");
        old_machine_entry(OFF);
        assert_eq!(
            restore(&Login, true, BuildKind::Release),
            Err(StartupError::TurnedOff),
            "turned off for everyone stays off"
        );
        assert_eq!(entries(), (false, false));

        // An ordinary process may not.
        old_machine_entry(ON);
        deny_machine_writes(&root, "AddAccessRule");
        assert_eq!(restore(&Login, true, BuildKind::Release), Ok(()));
        assert_eq!(entries(), (true, true), "ordinary, on start");
        let preferred = std::cell::Cell::new(true);
        assert_eq!(
            set(&Login, false, BuildKind::Release, || {
                preferred.set(false);
                Ok(())
            }),
            Err(StartupError::EveryUser)
        );
        assert_eq!(restore(&Login, preferred.get(), BuildKind::Release), Ok(()));
        assert_eq!(entries(), (true, false), "ordinary, switched off");
        deny_machine_writes(&root, "RemoveAccessRule");

        // An entry turned off for everyone neither hides the user's own nor needs an administrator.
        old_machine_entry(OFF);
        deny_machine_writes(&root, "AddAccessRule");
        assert_eq!(switch(true), Ok(()));
        assert_eq!(switch(false), Ok(()));
        assert_eq!(entries(), (true, false), "ordinary, off for everyone");
        deny_machine_writes(&root, "RemoveAccessRule");
    }

    #[test]
    fn windows_marks_a_startup_entry_off_by_bit_zero_of_its_first_byte() {
        let with_time = |first: u8| {
            let mut value = vec![first, 0, 0, 0];
            value.extend([0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x01]);
            value
        };
        for (value, expected) in [
            (with_time(2), false),
            (with_time(3), true),
            (with_time(6), false),
            (with_time(7), true),
            (vec![2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], false),
            (vec![], false),
        ] {
            assert_eq!(is_off(&value), expected, "{value:?}");
        }
    }
}
