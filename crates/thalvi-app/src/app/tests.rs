//! Tests for the app state, the Settings window wiring and the config saves.

use std::sync::Barrier;

use thalvi_desktop::config::Look;

use super::*;

#[test]
fn levels_reach_settings_only_while_the_window_is_visible() {
    let levels = SettingsLevels::new();
    let sent = Mutex::new(Vec::new());

    // Hidden: no level reaches the window.
    assert!(!levels.send(0.1, |l| sent.lock().unwrap().push(l)));
    assert!(!levels.send(0.2, |l| sent.lock().unwrap().push(l)));
    assert!(sent.lock().unwrap().is_empty(), "none while hidden");

    // Visible: every level reaches the window.
    levels.set_visible(true);
    assert!(levels.send(0.3, |l| sent.lock().unwrap().push(l)));
    assert!(levels.send(0.4, |l| sent.lock().unwrap().push(l)));
    assert_eq!(*sent.lock().unwrap(), [0.3, 0.4]);

    // Hidden again: no more levels reach the window.
    levels.set_visible(false);
    assert!(!levels.send(0.5, |l| sent.lock().unwrap().push(l)));
    assert_eq!(*sent.lock().unwrap(), [0.3, 0.4], "none while hidden again");
}

struct FormApplication {
    expected: DesktopConfig,
    sent: DesktopConfig,
}

fn writer(
    saves: &Arc<SyncedConfig>,
    applied: &Arc<Mutex<Vec<FormApplication>>>,
    line: &Arc<Barrier>,
    body: impl FnOnce(&SyncedConfig, &Mutex<Vec<FormApplication>>) + Send + 'static,
) -> std::thread::JoinHandle<()> {
    let saves = Arc::clone(saves);
    let applied = Arc::clone(applied);
    let line = Arc::clone(line);
    std::thread::spawn(move || {
        line.wait();
        body(&saves, &applied);
    })
}

fn save_look(saves: &SyncedConfig, applied: &Mutex<Vec<FormApplication>>, look: Look) {
    saves
        .save_form(
            |current| {
                let mut settings = crate::settings::settings_json(current)?;
                settings["look"] = serde_json::json!(look);
                Ok(((), Some(settings)))
            },
            |current, config, write| {
                let mut expected = current.clone();
                expected.look = look;
                write()?;
                saves.set(config);
                applied
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(FormApplication {
                        expected,
                        sent: config.clone(),
                    });
                Ok(())
            },
        )
        .unwrap();
}

#[test]
fn overlapping_saves_leave_the_file_and_the_running_config_agreeing() {
    for switch_last in [true, false] {
        check_overlapping_saves(switch_last);
    }
}

fn check_overlapping_saves(switch_last: bool) {
    let dir = std::env::temp_dir().join(format!("thalvi-app-race-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::new(Some(dir.join("desktop.json"))).unwrap();
    let start = DesktopConfig::from_json_str(r#"{"start_at_login":false}"#).unwrap();
    store.save_switches(&start).unwrap();
    let saves = Arc::new(SyncedConfig::new(store, start));
    let applied = Arc::new(Mutex::new(Vec::new()));
    let line = Arc::new(Barrier::new(if switch_last { 4 } else { 5 }));
    let stop = Arc::new(AtomicBool::new(false));
    let reader = {
        let saves = Arc::clone(&saves);
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                saves.store.load().expect("the file is always whole");
                std::thread::yield_now();
            }
        })
    };
    let form = |look: Look| {
        writer(&saves, &applied, &line, move |saves, applied| {
            for _ in 0..50 {
                save_look(saves, applied, look);
            }
        })
    };
    let switch = |saves: &SyncedConfig| {
        for round in 0..50 {
            saves
                .remember(|c| c.start_at_login = round % 2 == 0)
                .unwrap();
        }
        saves.remember(|c| c.start_at_login = true).unwrap();
    };
    let handles = [
        form(Look::Holo),
        form(Look::Neon),
        writer(&saves, &applied, &line, |saves, _| {
            for _ in 0..50 {
                let mut settings = crate::settings::settings_json(&saves.config()).unwrap();
                settings["ending_pause"] = serde_json::json!({"paste": 9});
                let error = saves
                    .save_form(|_| Ok(((), Some(settings))), |_, _, write| write())
                    .unwrap_err();
                assert_eq!(
                    error,
                    "The paste pause must be a number of seconds from 0 to 5."
                );
            }
        }),
    ];
    let login_writer =
        (!switch_last).then(|| writer(&saves, &applied, &line, move |saves, _| switch(saves)));
    line.wait();
    for handle in handles {
        handle.join().unwrap();
    }
    if let Some(handle) = login_writer {
        handle.join().unwrap();
    } else {
        switch(&saves);
    }
    stop.store(true, Ordering::SeqCst);
    reader.join().unwrap();
    let (running, file) = (saves.config(), saves.store.load().unwrap());
    let mut last = applied
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .pop()
        .expect("a form sent a config to the engine");
    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(file, running, "the running config matches the file");
    assert_eq!(
        last.sent, last.expected,
        "the engine got the last form save"
    );
    if switch_last {
        assert!(
            !last.sent.start_at_login,
            "the switch ran after the last form"
        );
    }
    last.expected.start_at_login = true;
    assert_eq!(
        file, last.expected,
        "the file keeps the last form save and the last switch save"
    );
    assert_eq!(leftovers, ["desktop.json"], "no temporary file is left");
}

#[test]
fn only_a_download_of_the_saved_wake_head_reapplies_the_saved_config_under_the_save_lock() {
    use thalvi_desktop::models::CatalogHead;
    // (what the saved config selects, the head that was downloaded, whether the engine hears it)
    type Case = (&'static str, &'static str, CatalogHead, bool);
    let cases: [Case; 4] = [
        (
            "the selected head",
            r#"{"wake":{"capture":{"model":"hey_mycroft"}}}"#,
            CatalogHead::HeyMycroft,
            true,
        ),
        (
            "another head",
            r#"{"wake":{"capture":{"model":"hey_mycroft"}}}"#,
            CatalogHead::HeyJarvis,
            false,
        ),
        (
            "the default head",
            r#"{"microphone":"USB Mic"}"#,
            CatalogHead::HeyThalvi,
            true,
        ),
        (
            "a head from a file",
            r#"{"wake":{"capture":{"model":"/models/me.onnx"}}}"#,
            CatalogHead::HeyMycroft,
            false,
        ),
    ];
    for (at, (case, json, downloaded, reapplied)) in cases.into_iter().enumerate() {
        let dir = std::env::temp_dir().join(format!("thalvi-app-wake-{}-{at}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let saved = DesktopConfig::from_json_str(json).unwrap();
        let synced = SyncedConfig::new(
            Store::new(Some(dir.join("desktop.json"))).unwrap(),
            saved.clone(),
        );
        let applied = Mutex::new(Vec::new());

        synced.wake_head_downloaded(downloaded, |config| {
            assert!(
                synced.lock.try_lock().is_err(),
                "{case}: the config is read and sent under the save lock"
            );
            applied
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(config.clone());
        });
        let applied = applied.into_inner().unwrap_or_else(PoisonError::into_inner);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(
            applied,
            if reapplied { vec![saved] } else { Vec::new() },
            "{case}"
        );
    }
}

/// Saves like `Live::save` does, for a form built under the lock.
fn save_over(
    saves: &SyncedConfig,
    form: impl FnOnce(&DesktopConfig) -> Result<((), Option<serde_json::Value>), String>,
) -> Result<(), String> {
    saves
        .save_form(form, |_, config, write| {
            write()?;
            saves.set(config);
            Ok(())
        })
        .map(|(value, _)| value)
}

#[test]
fn a_settings_patch_is_merged_over_the_config_read_under_the_lock() {
    use serde_json::json;
    type Holds = fn(&DesktopConfig) -> bool;
    // (what an agent saved first, what Settings then sends, built before that save, and what both leave)
    let cases: [(&str, serde_json::Value, serde_json::Value, Holds); 3] = [
        (
            "a different setting",
            json!({"microphone": "USB Mic"}),
            json!({"look": "holo"}),
            |config| {
                config.microphone.as_deref() == Some("USB Mic")
                    && config.look == thalvi_desktop::config::Look::Holo
            },
        ),
        (
            "another field of the same group",
            json!({"overlay": {"show": false}}),
            json!({"overlay": {"draft": false}}),
            |config| !config.overlay.show && !config.overlay.draft,
        ),
        (
            "a setting the agent removed",
            json!({"microphone": null}),
            json!({"look": "neon"}),
            |config| {
                config.microphone.is_none() && config.look == thalvi_desktop::config::Look::Neon
            },
        ),
    ];
    for (at, (name, agent, patch, holds)) in cases.into_iter().enumerate() {
        let dir =
            std::env::temp_dir().join(format!("thalvi-app-patch-{}-{at}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("desktop.json");
        let start = DesktopConfig::from_json_str(r#"{"microphone": "Old Mic"}"#).unwrap();
        let saves = SyncedConfig::new(Store::new(Some(path.clone())).unwrap(), start);

        save_over(&saves, |current| {
            Ok(((), Some(crate::settings::merged(current, &agent)?)))
        })
        .unwrap();
        save_over(&saves, crate::commands::settings_patch(&patch)).unwrap();

        let file = DesktopConfig::load(&path).unwrap().config;
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            holds(&saves.config()),
            "{name}: the running config keeps both"
        );
        assert_eq!(file, saves.config(), "{name}: the file holds what runs");
    }
}

#[test]
fn a_settings_patch_that_makes_the_config_invalid_is_refused_and_changes_nothing() {
    use serde_json::json;
    for (patch, error) in [
        (
            json!({"capture_limits": {"idle": 9}}),
            "idle limit must be a whole number of seconds from 10 to 600",
        ),
        (json!([1, 2]), "The settings change must be a JSON object."),
    ] {
        let dir = std::env::temp_dir().join(format!("thalvi-app-bad-patch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("desktop.json");
        let start = DesktopConfig::from_json_str("{}").unwrap();
        let saves = SyncedConfig::new(Store::new(Some(path.clone())).unwrap(), start.clone());

        let refused = save_over(&saves, crate::commands::settings_patch(&patch)).unwrap_err();
        let written = path.exists();
        let _ = std::fs::remove_dir_all(&dir);

        assert!(refused.contains(error), "{refused}");
        assert!(!written, "nothing is written");
        assert_eq!(saves.config(), start, "the running config is unchanged");
    }
}

#[test]
fn a_save_the_file_system_refuses_is_reported_and_changes_nothing() {
    let dir = std::env::temp_dir().join(format!("thalvi-app-refused-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("block"), b"not a directory").unwrap();
    let store = Store::new(Some(dir.join("block").join("desktop.json"))).unwrap();
    let start = DesktopConfig::from_json_str("{}").unwrap();
    let saves = SyncedConfig::new(store, start.clone());
    let mut settings = crate::settings::settings_json(&start).unwrap();
    settings["look"] = serde_json::json!("holo");
    let mut applied = false;

    let form = saves
        .save_form(
            |_| Ok(((), Some(settings))),
            |_, _, write| {
                write()?;
                applied = true;
                Ok(())
            },
        )
        .unwrap_err();
    let switch = saves
        .remember(|c| c.start_at_login = !start.start_at_login)
        .unwrap_err();
    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    let _ = std::fs::remove_dir_all(&dir);

    for error in [form, switch] {
        assert!(
            error.starts_with("The settings could not be saved to "),
            "{error}"
        );
    }
    assert!(!applied, "a refused form is not applied");
    assert_eq!(saves.config(), start, "the running config is unchanged");
    assert_eq!(leftovers, ["block"], "nothing is written");
}

#[test]
fn a_change_refused_before_writing_leaves_the_file_and_the_running_config() {
    let dir = std::env::temp_dir().join(format!("thalvi-app-keys-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("desktop.json");
    let start = DesktopConfig::from_json_str("{}").unwrap();
    let saves = SyncedConfig::new(Store::new(Some(path.clone())).unwrap(), start.clone());
    let mut settings = crate::settings::settings_json(&start).unwrap();
    settings["keys"] = serde_json::json!([
        {"action": "dictate", "mode": "hold", "key": "F7"}
    ]);

    let error = saves
        .save_form(
            |_| Ok(((), Some(settings))),
            |_, _, _| Err("F7 is already bound in Hyprland.".to_owned()),
        )
        .unwrap_err();
    let written = path.exists();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(error, "F7 is already bound in Hyprland.");
    assert!(!written, "nothing is written");
    assert_eq!(saves.config(), start, "the running config is unchanged");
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
        command_registration(Err(HostError::Unsupported("Alt+C is taken.".into())))
            .err()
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

/// A watch that logs its name when it is dropped.
struct Named(Arc<Mutex<Vec<&'static str>>>, &'static str);

impl Drop for Named {
    fn drop(&mut self) {
        self.0.lock().unwrap().push(self.1);
    }
}

#[test]
fn a_refused_hold_start_keeps_its_watch_but_a_refused_key_change_drops_it() {
    for keeping in [false, true] {
        let dropped = Arc::new(Mutex::new(Vec::new()));
        let held = held(
            Ok(HoldSource::Refused {
                reason: HostError::Unsupported("Hyprland refused F9.".to_owned()),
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
            Some(if keeping {
                "Hyprland refused F9. The keys that were set before still work."
            } else {
                "Hyprland refused F9. The hold keys work once that is fixed and the desktop reloads its config; the wake word still works meanwhile."
            })
        );
        assert_eq!(dropped.lock().unwrap().len(), usize::from(keeping));
        drop(held);
        assert_eq!(*dropped.lock().unwrap(), ["waiting"]);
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

#[tokio::test]
async fn quitting_or_cancelling_a_command_download_drops_it_and_says_why_it_stopped() {
    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    for (name, quit, expected) in [
        ("wake", true, Stopped::Quitting),
        ("parakeet_tdt_v3", false, Stopped::Cancelled),
    ] {
        let downloads = Arc::new(ActiveDownloads::new());
        let dropped = Arc::new(AtomicBool::new(false));
        let (entered_tx, entered) = tokio::sync::oneshot::channel();
        let task = tokio::spawn({
            let downloads = Arc::clone(&downloads);
            let dropped = Arc::clone(&dropped);
            async move {
                downloads
                    .run(name, async move {
                        let _flag = DropFlag(dropped);
                        let _ = entered_tx.send(());
                        std::future::pending::<()>().await;
                    })
                    .await
            }
        });
        tokio::time::timeout(Duration::from_secs(2), entered)
            .await
            .expect("download entered")
            .expect("entered sender");

        if quit {
            downloads.begin_quit();
            tokio::task::spawn_blocking({
                let downloads = Arc::clone(&downloads);
                move || downloads.wait_drained(Duration::from_secs(2))
            })
            .await
            .expect("wait_drained returned");
        } else {
            downloads.cancel("nemotron_160ms");
            downloads.cancel(name);
        }

        assert_eq!(task.await.expect("task finished"), Err(expected), "{name}");
        assert!(
            dropped.load(Ordering::SeqCst),
            "{name}: download future dropped"
        );
        if quit {
            assert_eq!(
                downloads.run("other", async { 1 }).await,
                Err(Stopped::Quitting)
            );
        }
    }

    let downloads = Arc::new(ActiveDownloads::new());
    let (entered_tx, entered) = tokio::sync::oneshot::channel();
    let first = tokio::spawn({
        let downloads = Arc::clone(&downloads);
        async move {
            downloads
                .run("wake", async move {
                    let _ = entered_tx.send(());
                    std::future::pending::<()>().await;
                })
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(2), entered)
        .await
        .expect("first download entered")
        .expect("entered sender");
    assert_eq!(downloads.run("wake", async { 1 }).await, Ok(1));
    downloads.cancel("wake");
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), first)
            .await
            .expect("the first download stopped")
            .expect("first finished"),
        Err(Stopped::Cancelled),
        "a later download of the same name ending leaves the first cancellable"
    );
    assert_eq!(
        downloads.run("wake", async { 2 }).await,
        Ok(2),
        "a cancelled name starts again"
    );
}
