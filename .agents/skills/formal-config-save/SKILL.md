---
name: formal-config-save
description: Check that concurrent Settings, agent and switch saves and merges from the sync folder keep desktop.json whole and in step with words.json, preserve independent edits and agree with the running config. Use when changing the files in source.json, including wake-model reactivation and the request servers.
---

# Formal config save

Run `.agents/skills/formal-config-save/scripts/check.py` from the repository root.
See [Run](#run) for prerequisites and negative controls.

TLC checks one save each from Settings, the agent and the switch, and one merge
of other computers' files. A pass covers whole files and agreement after all four finish. It assumes atomic
replacement and ordered updates. Wake-model reactivation is mapped separately.

## Property

Every save leaves `desktop.json` a whole config. Once all saves have returned,
the running app and the files hold the same settings, and each setting holds the
value of the last save that reported success for it. The word list and
replacements are in `words.json`, all other settings in `desktop.json`.
Breaking this can leave a config the next start cannot load. It can also
silently run other settings than the file, undo a switch or a Settings change
the user was told was saved, or keep a change the user was told had failed.

Three invariants, each one sentence:

- `FileAlwaysWhole`: `desktop.json` always names a fully written config
  (`Store::save`: "replaces the file in one step").
- `RunningMatchesFile`: once every save has returned, `AppState::config`, the
  engine's last `Control::Apply` and the two files agree, also after a save whose
  `desktop.json` the disk refused or whose removed API key stayed in the keyring.
- `EachFieldKeepsItsLastSave`: once every save has returned, each form setting
  is that of the last form save that set it and returned Ok (a save that sets
  one setting never undoes another's) or, for the lists, of the last merge, and the switch is that of the last
  switch save that returned Ok. A Save never writes the
  switch, and a switch never writes the form (decisions/app.md, "Packaged desktop
  with an OS-held login entry": the preference is "written by the switch alone,
  never by Save").

**Current result: PASS.** `SyncedConfig` in `app.rs` holds one lock from
reading the config through `Store::save` and `AppState::apply` (for a switch,
through setting the running config), so the writers cannot interleave and
share the one temporary name safely. An agent change reads the config, merges
its patch over it and validates it inside that lock (`settings_set` hands
`plan_over` to `SyncedConfig::save_form`), so it rebases on a Settings save
that finished first. A merge from the sync folder takes the same lock
(`SyncedConfig::merge_words`) and does not touch `desktop.json`.

Each overlap needs two saves within the few file-system calls of
`write_atomically`, a window of microseconds to milliseconds. An agent that
sends two settings requests at once reaches it without the user, because
`channel.rs` and `pipe.rs` answer each request on its own thread.

## Covers

[source.json](source.json) lists the mapped items. A PR that changes one runs
this check; whether the model still describes the changed item is for its
author to judge.

Covers: crates/thalvi-app/src/settings.rs crates/thalvi-app/src/settings/keys.rs crates/thalvi-app/src/settings/words.rs crates/thalvi-desktop/src/private.rs crates/thalvi-app/src/commands.rs crates/thalvi-app/src/app.rs crates/thalvi-app/src/agent.rs crates/thalvi-desktop/src/host/channel.rs crates/thalvi-desktop/src/host/windows/pipe.rs '.agents/skills/formal-config-save/**'
| Code | Model action and boundary |
| --- | --- |
| `crates/thalvi-app/src/commands.rs`: `save` (from `save_settings`, the Settings window), `settings_patch` | Writer `S` on the main thread, one at a time with other main-thread writers. Via `AppState::save_form` into `SyncedConfig::save_form`: `Lock` before `Snap`, `Unlock` after `Send`. `Snap`: `settings_patch` merges the window's patch (only what the user changed) over the config read under the lock, with `settings::merged`, which `plan_over` uses too; the Settings save sets its field (the look) and carries the others over. This abstracts any one Settings form field, including `update_channel`; that setting has no separate writer. `Store::write` runs through `AppState::take_effect`'s `write`, after any changed hold keys and the Control shortcut are registered; a desktop that refuses them ends the save before `Create`, like any refused save. |
| `crates/thalvi-app/src/agent.rs`: `settings_set`, `plan_over`, via `Live::save` in `app.rs` | Writer `A` on a request thread; the same `commands::save` path. `Snap` is `plan_over` on the config `SyncedConfig::save_form` read under the lock: the patch merged over the whole form, so it sets its own field (the microphone) and carries the others over. `settings check` (`plan`) writes nothing and is not modeled. |
| `crates/thalvi-app/src/app.rs`: `SyncedConfig::remember` (from `AppState::remember`, reached by `remember_login`, `remember_menu_entry` and `Live::set_switch`) | Writer `L` on a request thread. Test builds refuse switches before reaching this writer. `Lock` before `Snap`: reads the whole config and sets the switch under the lock; `Store::save_switches` writes it; the running config is set before `Unlock`. |
| `crates/thalvi-app/src/app.rs`: `SyncedConfig::merge_words` (from `sync::drive`, through `Local::merge` in `app.rs`), `crates/thalvi-app/src/settings/words.rs`: `Store::merge_words` | Writer `M` on a thread of its own. `Lock` before `Snap`: reads the config, merges the copies read from the folder before the lock (only this computer's own after a local edit) into the records held, `Words`, then `AppState::apply` before `Unlock`. The lists it sets are one abstract value; how records merge is tested in `crates/thalvi-desktop/src/config/words/tests.rs`. A merge that changes nothing writes and applies nothing. |
| `crates/thalvi-app/src/app.rs`: `SyncedConfig::words_for` (from `sync::drive`, through `Local::copy` in `app.rs`) | Not a writer, so not modeled: it reads the records and the folder they go to under the save lock, so it sees no save halfway or one that fails. The file in the sync folder is written after the lock is released. |
| `crates/thalvi-app/src/settings/words.rs`: `Store::edit_words`, `Store::write_with`, `Store::write_words` | `Words`: a form save replaces `words.json` before `desktop.json`, in one step here because only a holder of the save lock takes it. The code skips it when no entry changed. After a start that could not move the lists, saves write them with `desktop.json`, until one that changes a list moves them with these same steps; the model starts with the lists moved. `Refuse` (and any failed `Create` or `Rename`): `write_with` puts the old `words.json` back when `desktop.json` could not be written. |
| `crates/thalvi-app/src/settings.rs`: `Store::check` (form saves), `Store::save` (switches), `prepare` | The content each writer validates: a form save keeps `current`'s switches; a switch keeps the form it read. |
| `crates/thalvi-desktop/src/private.rs`: `write_new` (from `write_atomically`, which `settings.rs`'s `write_atomically` calls after creating the folder) | `RmTmp` (`remove_file` of the shared name), `Create` (`create_new`; fails if the name exists), `Write` (`write_all` into the opened file). Under the save lock these steps cannot interleave with another writer's. |
| Same file: `write_atomically` | `Rename` (moves whatever `desktop.json.tmp` names now; fails if it names nothing). On any error it removes the shared name and returns Err. |
| `crates/thalvi-app/src/settings/keys.rs`: `Store::replace` (form saves and switches) | Under the save lock, between `Snap` and `RmTmp`, it stores new API keys in the OS keyring, and undoes that when a later step fails. After `Rename` its `write` deletes the items of removed keys; when that fails it writes the lists and the config in use back through `Store::write_with` and the save fails: `PutBack`. The keyring itself is not modeled. |
| `crates/thalvi-app/src/app.rs`: `AppState::apply` | `Apply`: `SyncedConfig::set` updates `current` under its mutex while the separate save lock remains held. `Send`: `Control::Apply` to the runner, which takes them in order. |
| `crates/thalvi-app/src/app.rs`: `SyncedConfig::wake_head_downloaded` (from `AppState::wake_head_downloaded`, which `commands::download_wake` calls after a wake download, #616) | The model omits this redundant send. The save lock spans the read of `current` and the conditional `Control::Apply` send. Neither the file nor `current` changes. If the lock stops covering both steps, model this path explicitly because an older config could be enqueued after a newer save. |
| `crates/thalvi-app/src/settings.rs`: `Store::start` (from `AppState::start` in `app.rs`'s `setup`) | A first start writes the defaults through `Store::write`, and a start moves plaintext API keys to the keyring and rewrites the file (`Store::move_keys` in `settings/keys.rs`). A file with an unreadable setting is copied to `desktop.json.ignored` without rewriting the config. `Store::open_words` moves the lists into `words.json`. All of these are outside the model because they happen before `setup` registers the state, serves requests or opens Settings. |
| `crates/thalvi-app/src/update.rs`: `Marker::write` and update-channel reads | Not a config writer: the updater's atomic write targets the separate `update.json` marker. The channel is read from `AppState::config`; changing it is covered by the Settings form writer above. |
| `crates/thalvi-desktop/src/host/channel.rs`: `accept`, `Serving::drop`; `windows/pipe.rs`: `accept`, `answer` | `A` and `L` run on independent request threads. On Linux, shutting down the listening socket stops acceptance and lets existing request threads finish independently. |

## Run

TLA+ with TLC explores all interleavings in the stated finite model; it fits
this ordering property but does not execute the production implementation.

From the repository root, with Python 3.12+:

```sh
.agents/skills/formal-config-save/scripts/check.py
```

The command installs TLC's stable `v1.7.4` release artifact (TLC2 Version 2.19
of 08 August 2024) into `${XDG_CACHE_HOME:-~/.cache}/thalvi-formal/` and verifies
SHA-256 `936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`, the
same pin as `formal-capture-cancel` ([upstream](https://github.com/tlaplus/tlaplus)).
It uses an existing `java` (11+); on Linux x86-64 without one it installs Temurin
JRE `21.0.9+10` in the same cache, verifying SHA-256
`aeab55d064a1a27a3744b0880b9b414077b4ed2b1790817eea3df60aec946431`. Nothing is
installed system-wide, and the network is needed on the first run only.

It checks each invariant in its own TLC run, so every broken one gets its own
shortest counterexample. That takes about 10 s warm, and each run has a 120 s
limit and a 512 MB heap. It prints `EVIDENCE=/var/tmp/thalvi-formal-config-...`
and keeps TLC's output there, outside the checkout. Each counterexample prints
as numbered steps naming the writer (Settings save, agent settings change, login
switch, merge from the sync folder) and the action from the table. Exit 0 prints `PASS`; exit 1 prints
`COUNTEREXAMPLE <invariant>` for each broken one, then `FAIL`; exit 2 prints
`BLOCKED` for a tool error or a timeout. The current result is
exit 0. Never turn a failure into a pass.

After changing the verification, check that the invariants can pass and fail:

```sh
.agents/skills/formal-config-save/scripts/check.py --self-test
```

It first runs `Serialized = TRUE`, one lock held from before `Snap` until
after `Send`, which must pass every invariant (2098 distinct states). This is the current implementation, not a proposed fix. Then
seven mutations of that design each must break their own invariant:

| Mutation constant | What it breaks in the serialized design | Must break |
| --- | --- | --- |
| `SnapshotOutsideLock` | the config is read before taking the lock | `EachFieldKeepsItsLastSave` |
| `ApplyOutsideLock` | the lock is released before `AppState::apply` | `RunningMatchesFile` |
| `AgentMergeOutsideLock` | the agent reads and merges its patch before taking the lock, as `plan` did before the repair | `EachFieldKeepsItsLastSave` |
| `SettingsMergeOutsideLock` | the Settings save builds its form before taking the lock, as the window did when it sent the whole form it had last read | `EachFieldKeepsItsLastSave` |
| `RenameBeforeWrite` | the temporary file is renamed before it is written | `FileAlwaysWhole` |
| `MergeOutsideLock` | the merge reads the config before taking the lock | `RunningMatchesFile` |
| `KeepsWordsOnFailure` | a save whose `desktop.json` is refused leaves its new `words.json` | `RunningMatchesFile` |

`SELF-TEST PASS` verifies detection only; it is not a pass of the code as it is.

### Chart

A review aid, separate from the check:

```sh
.agents/skills/formal-config-save/scripts/check.py chart
```

It runs the same pinned TLC on the faithful model under `TypeOK` alone, in `/var/tmp`, and
redraws [chart.mmd](chart.mmd) from [view.py](view.py) with `scripts/chart.py` (about 1 s;
it prints `CHART written states=<n> arrows=<n>`). A `CHART skipped` line or a chart error never
changes the check's result. When the model changes, update `view.py` with it (every action
must be in `ACTIONS`), then rerun `chart`.

Compare the chart with what the product should do before reading TLA+.

```mermaid
stateDiagram-v2
  state "Settings save has its files in place" as s1
  state "Settings save has the config to itself" as s2
  state "Settings save replacing desktop.json" as s3
  state "Settings save replacing words.json" as s4
  state "Settings save updated the running app" as s5
  state "agent settings change has its files in place" as s6
  state "agent settings change has the config to itself" as s7
  state "agent settings change replacing desktop.json" as s8
  state "agent settings change replacing words.json" as s9
  state "agent settings change updated the running app" as s10
  state "every save returned [both files, app and runner agree]" as s11
  state "login switch has its files in place" as s12
  state "login switch has the config to itself" as s13
  state "login switch replacing desktop.json" as s14
  state "login switch updated the running app" as s15
  state "merge from the sync folder has its files in place" as s16
  state "merge from the sync folder has the config to itself" as s17
  state "merge from the sync folder replacing words.json" as s18
  state "merge from the sync folder updated the running app" as s19
  state "no save in progress" as s20
  [*] --> s20
  s1 --> s11: puts both old files back, because a removed key stayed in the keyring
  s1 --> s20: puts both old files back, because a removed key stayed in the keyring
  s1 --> s5: sets the running config
  s2 --> s4: merges its change over the config
  s3 --> s11: puts words.json back and returns an error
  s3 --> s20: puts words.json back and returns an error
  s3 --> s1: renames the new file over desktop.json
  s4 --> s3: renames the new file over words.json
  s5 --> s11: unlocks
  s5 --> s20: unlocks
  s6 --> s11: puts both old files back, because a removed key stayed in the keyring
  s6 --> s20: puts both old files back, because a removed key stayed in the keyring
  s6 --> s10: sets the running config
  s7 --> s9: merges its change over the config
  s8 --> s11: puts words.json back and returns an error
  s8 --> s20: puts words.json back and returns an error
  s8 --> s6: renames the new file over desktop.json
  s9 --> s8: renames the new file over words.json
  s10 --> s11: unlocks
  s10 --> s20: unlocks
  s12 --> s15: sets the running config
  s13 --> s14: merges its change over the config
  s14 --> s12: renames the new file over desktop.json
  s15 --> s11: unlocks
  s15 --> s20: unlocks
  s16 --> s19: sets the running config
  s17 --> s18: merges its change over the config
  s18 --> s16: renames the new file over words.json
  s19 --> s11: unlocks
  s19 --> s20: unlocks
  s20 --> s2: locks the config
  s20 --> s7: locks the config
  s20 --> s13: locks the config
  s20 --> s17: locks the config
```

## Read a result

A pass holds only for the bounds and assumptions under Scope. For a failure,
replay each numbered step against the function the table maps its action to.
A step the code cannot take is a modeling error: fix the model from the code
and say what was wrong. If every step is possible, it is a bug: report the
steps in the code's words, with the harm.

## When the covered code changes

1. Commit, then run `EVENT=pull_request BASE=origin/main HEAD=HEAD python3 .github/scripts/formal-checks.py --plan`;
   it names each listed item that changed, as the job summary of the PR's `formal` job does.
   Read those items and their diff. The command fails on a renamed or deleted item until
   `source.json` follows. Follow new writers of the config file or of `AppState::config`, and any
   lock or queue added around them; map a new one by adding its name to `source.json`. A shared atomic-write helper does not make a
   writer of another file a config writer; check the target path.
2. Update the model from the code **before** running TLC. A fix that serializes
   the writers changes the faithful configuration, for example by setting
   `Serialized = TRUE` if one lock spans the read, the file write and the apply.
   Model it as the code does it, not as the `Serialized` flag happens to.
   Keep each file-system call and each lock its own step.
3. Change an invariant only if the promise changed on purpose, with evidence (a
   doc comment, test, `decisions/` entry or commit message), and record the old
   wording, the new wording and that evidence here.
4. Run the check and `--self-test`. After a fix, the faithful run must pass and
   a regression mutation must reproduce the broken invariant.

To prove the recipe in a throwaway worktree, in `SyncedConfig::remember`
(`crates/thalvi-app/src/app.rs`) move `let mut config = self.config();` before
acquiring `self.lock` and commit. The command in step 1 must name `SyncedConfig::remember`.
Read the diff: only writer `L` now snapshots before locking, so add
`\/ (o = "L")` to `ReadsBeforeLock(o)` in the scratch `ConfigSave.tla`.
The check must fail `EachFieldKeepsItsLastSave`.
Restore the scratch files and confirm the faithful check passes. Removing the
temporary-file cleanup alone is not a failing recipe with serialized writers.

## Scope

Four writers that each save once: a Settings save on the main thread, an
agent settings change and a switch flip on request threads, and a merge from the
sync folder on its own thread. Every interleaving
of their file-system calls and locks. Content is abstract: a form of three fields, the look
and the lists that the Settings save sets and the microphone that the agent sets, each save
carrying the other fields over from the config it read, and one switch. The merge sets the lists.

Assumed: each file-system call is atomic, and `write_all` of a config this size
lands in one step, so a half-written file is not modeled; validation in `load`
never fails; the runner applies `Control::Apply` messages in send order;
`rename` replaces the target atomically; putting the old files back after a failed key deletion succeeds.

The Settings window and agent send patches merged over `current` under the
save lock. The model checks two distinct scalar fields, the lists as one value and one switch; arrays
such as `stt.entries` are replaced whole, and patch construction in the UI is
outside the proof. `engine` is the last configuration **enqueued** by
`Control::Apply`, not an observation that the engine has already rebuilt or
switched microphones. `d6385653` explicitly distinguishes changes that apply
now from those deferred until the next capture. The in-memory configuration
is `SyncedConfig::current`; device adoption is not this invariant's claim.

Not verified: two writers on the main thread at once (they cannot overlap); a
tray switch on the main thread racing an agent save (the same steps as `L`,
with `MainThread = {"S", "L"}`); more than four writers; a crash between the two files, or a disk that also refuses to put
`words.json` back, after which the next start shows the new lists with the old other settings; partial writes, disk
full and crashes beyond the empty-file state; what the OS keyring holds; the Settings form's own stale
state beyond the patch it sends (`settings.ts`); a list such as `stt.entries` is replaced whole by a patch that changes it; the OS login entry that
`startup::set` changes before `remember`; Windows file-sharing errors on
`rename`.
