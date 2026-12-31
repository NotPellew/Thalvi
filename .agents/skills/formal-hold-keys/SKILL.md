---
name: formal-hold-keys
description: Check press accounting, Hold release, AltGr chord and screen lock handling on the real HoldInput and Presses for bounded two-row event sequences. Use when changing crates/thalvi-desktop/src/hold.rs, hold/lock.rs or the event assumptions in the harness.
---

# Formal hold keys

Run `.agents/skills/formal-hold-keys/scripts/check.py` from the repository root.
See [Run](#run) for prerequisites and negative controls.

The harness runs the real Rust key logic for two rows and up to eight
events. A pass covers press accounting, release and chord handling within
those bounds. Native hooks and the final audio sample need separate checks.

## Property

A press of a keybind row is a press in every mode: a Hold row starts a capture that lasts
exactly while its key is physically down, a Toggle, Start or Stop row acts on the press even
when its key is already up again, a paste-last press also knows when its own key came up, and
every press is either taken or refused once. Breaking
this leaves the microphone open after the key is up, cuts a dictation short, answers a key the
user is holding with "pressed and released too quickly", loses a click of a Toggle, Start or
Stop key, or pastes a dictation while the user still picks one.

Six properties, each checked on the real code:

- `EachPressCountedOnce`: whenever the engine looks, the presses `Presses::take` returned plus
  those `Presses::take_lost` refused equal `KeyState::presses`, however late it looks.
- `HoldFollowsItsKey`: `take` returns a Hold press only while its own key is physically down,
  never during another Hold, and `Presses::is_over` turns true exactly at that key's own release.
- `FreeKeyStartsCapture`: a key that goes down in order is a press of that row: a Hold press
  starts its hold when no other Hold is open and the other key is up, and a Toggle, Start or Stop
  press is taken even during another key's hold, because a press of it ends or is refused by the
  engine. For AltGr alone, which waits to be told from a chord (#387), a Hold starts when its wait
  runs out with the key still alone, and any other mode reports its press then.
- `ChordNeverHolds`: a press of AltGr that another key joined, that was released, or whose wait
  belonged to an earlier press, never opens a hold. Breaking this opens the microphone, with a
  cue and the overlay, while the user types `@`.
- `PasteFollowsItsKey`: the `Cutoff` of a taken paste-last press passes exactly when that press's
  own release arrived, whether it was looked at in time, refused, or overtaken by its release.
- `LockStopsKeys`: no press made while the screen is locked is taken or counted, and the unlock
  ends a hold that is still open, whether or not its release was heard (#1215). Breaking this
  records behind the lock screen, or leaves the first press after the unlock without effect.

**Current result: PASS.** All six properties hold on the real code.

## Covers

[source.json](source.json) lists the mapped items in `hold.rs` and `hold/lock.rs`. A PR that changes
one runs this check; whether the event model still fits is for its author to judge.

Covers: crates/thalvi-desktop/src/hold.rs crates/thalvi-desktop/src/hold/lock.rs '.agents/skills/formal-hold-keys/**'

| Code | In the harness |
| --- | --- |
| `hold.rs`: `HoldInput::key`, `HoldInput::set`, `HoldInput::set_write`, `HoldInput::set_action`, `HoldInput::change`, `HoldInput::step`, `KeyState`, `KeyState::push`, `FORGOTTEN`, `KeyPhase`, `OVERTAKEN_PRESS` | Called for each arriving key event, in arrival order, through `key` with the row's `KeyBind`. The legacy virtual keys delegate to `set_action` and share the same state transitions. Every scenario runs within microseconds, so every early release is inside the 1 s window: the worst case for overtake credit. |
| `hold.rs`: `Presses::take`, `Presses::take_lost`, `Presses::is_over`, `Cutoff`, `Cutoff::passed` | A "look" calls `is_over` on the open Hold, then `take` until it returns none and `take_lost`, as `Engine::scan` and `Engine::on_key` do after each change of the watch: a press still waiting makes the cursor ready at once, so the engine's next look takes it without waiting for another event. The runner's `pick.rs` waits in `Presses::released` until `Cutoff::passed`; the harness reads `passed` at each look. |
| `hold.rs`: `HoldInput::apply`, `press_alone`, `confirm_alone`, `chord`, `release`, `AltGrWait` | A second family of sequences, `Step` in `harness.rs`: the dictate row is AltGr alone and the second row is a plain Hold for Write or Record audio. AltGr goes down alone (`press_alone`, as `apply(Maybe)` does before it starts its timer), another key joins it (`apply(Chord)`), the wait of the latest or of an earlier press runs out (`confirm_alone`, which the timer calls), it comes up (`apply(Up)`); the other row goes down and up (`key`). Every legal order of up to 8 steps, looked at after every step, and of up to 7 steps, looked at after any subset of them; only `EachPressCountedOnce` is judged there. The 200 ms of `ALONE_AFTER` is not modelled: a wait runs out at any point after its press. |
| The four modes | Every family runs once per mode of the dictate row: Hold, Toggle, Start and Stop. The second row runs once each with Write and Record audio, always in Hold mode, so its own promise and "one Hold at a time" are checked beside each mode. |
| The paste-last key | A fifth first row, Paste last dictation in Start mode, through the first family. It has no AltGr family: `validate_keys` refuses AltGr for it. |
| `hold/lock.rs`: `HoldInput::set_locked`; `hold.rs`: `KeyState::end_hold` | A third family, `play_locked`: every in-order history of up to 7 key changes, the screen locked before and unlocked before any of them, with the keys between either all heard or all lost, and the first row a plain key, or AltGr whose wait runs out at once unless it is paste-last. Looked at after every arrival; every property but `ChordNeverHolds` is judged. |
| Hyprland binds (one process per press and release outside the picker) | In the picker, Hyprland sends navigation then release on one socket. Release reaches `HoldInput::apply(Up)` as on Windows. Outside it, every `key <row> down` and `key <row> up` request reaches `HoldInput::key` through `Running::key` (`agent.rs`), refused or not, as the Windows hook delivers every key event, so one arrival sequence covers both. An arrival order may swap a quick tap's press and release (`arrivals` in `harness.rs`). Any other Toggle, Start or Stop row gets only its press from Hyprland. |
| `Engine::scan`'s biased `self.key.changed()` branch | Eager mode: a look after every arrival, up to 8 events. |
| A watch whose changes are seen late (coalesced, or a cursor not polled) | Late mode: a look after any subset of arrivals, up to 7 events; only `EachPressCountedOnce` is judged there. |

Not covered: `ListHook` (the open list's keys on Windows, which the test in `hold/list.rs` covers), `HoldHook` and `HoldHooks` (the Windows hook, whose events the
`any_key_order_leaves_one_hold_at_a_time…` property test and the AltGr tests in `hold.rs` and `hold/altgr.rs` cover), the 200 ms timer thread in `apply`, the engine's pre-roll of the frames heard since the press (`engine/listen.rs` `begin_capture`; `tests/engine/hold.rs` covers it),
`Presses::skip` and the hand-offs between the engine's and the runner's cursors
in `crates/thalvi-app/src/runner.rs` (`pressed`) and its `runner/run.rs`, `runner/apply.rs`,
`runner/microphone.rs` and `runner/settle.rs` (`formal-capture-cancel`'s `repro.py` replays
the shutdown, reload and hand-off cases), `Cutoff::precedes` against queued
frames, the Stop or Toggle press boundary in `engine/release.rs` (`Engine::on_release`), and `Refusal`'s wording.
`tests/engine/keys.rs`'s `a_stop_key_ends_a_capture_started_by_another_rows_action_and_delivers_that_action`
queues audio on both sides of a Stop press and checks the cut.

## Run

This is bounded exhaustive enumeration against real Rust code, not a theorem
about all inputs or a native key-hook proof. It avoids a second implementation
of `HoldInput`; the harness models only legal events and observations.

From the repository root, with Python 3.12+ and the workspace's Rust toolchain:

```sh
.agents/skills/formal-hold-keys/scripts/check.py
```

It copies the tracked `crates/` and the workspace manifests into a new
`/var/tmp/thalvi-formal-hold-...` directory, adds `harness.rs` there as
`crates/thalvi-desktop/tests/formal_hold_keys.rs`, and runs
`cargo test --offline --locked -p thalvi-desktop --test formal_hold_keys`.
The pinned toolchain (`rust-toolchain.toml`) and `Cargo.lock` pin every version.
Build output uses an existing `CARGO_TARGET_DIR`, otherwise
`${XDG_CACHE_HOME:-~/.cache}/thalvi-formal/hold-keys-target`,
never into the checkout. It needs the Cargo dependencies already fetched and the
Linux build prerequisites listed in `.github/scripts/gates`. Nothing is installed.

It runs 3,252,204 bounded scenarios, every family once per first row and second action. Each run has a 600 s limit and
prints `EVIDENCE=...`; `harness.txt` there holds the full output. Exit 0 prints
`PASS`; exit 1 prints each broken property's shortest counterexample as numbered
steps, then `FAIL`; exit 2 prints `BLOCKED` for a build failure or
a timeout. A PASS also requires Cargo exit 0 and a positive scenario count;
contradictory output or a failed process is BLOCKED. The current result is exit 0
with `PASS`. Never turn a failure into a pass.

The checker's failure handling has a standard-library regression check:
`python3 .agents/skills/formal-hold-keys/scripts/test_check.py`.

After changing the harness, check that each property can still fail:

```sh
.agents/skills/formal-hold-keys/scripts/check.py --self-test
```

It applies one mutation at a time to the snapshot's `hold.rs` and each must
break its property:

| Mutation | What it puts back | Must break |
| --- | --- | --- |
| `NoOvertakeCredit` | no credit for a release while the key is up: the code before 3ad1240, where a tap whose release arrived first left a hold open | `HoldFollowsItsKey` |
| `NoOtherKeyGuard` | no "one hold at a time" check: the other key's release ends the hold | `HoldFollowsItsKey` |
| `UncountedLoss` | `Presses::take` stops counting presses it passes over | `EachPressCountedOnce` |
| `ForgetIgnoredKey` | the other key's press and release leave no phase behind while a hold ignores them: the #326 bug | `FreeKeyStartsCapture` |
| `ChordIgnored` | a key joining AltGr does not cancel its wait | `ChordNeverHolds` |
| `StaleWaitConfirms` | the wait of an earlier press starts the hold of a later one | `ChordNeverHolds` |
| `PressBehindLock` | a press counts while the screen is locked | `LockStopsKeys` |
| `ReleaseCreditsWaiting` | the release of a press that never became a hold leaves an early-release credit, as a release of a key that is up does | `FreeKeyStartsCapture` |
| `PasteReleaseIgnored` | the release of a paste-last key reaches no press | `PasteFollowsItsKey` |
| `PasteOvertakeForgotten` | a paste-last press whose release came first is not released | `PasteFollowsItsKey` |

`ForgetIgnoredKey` reverses the fixed bug, so the self-test keeps showing
that `FreeKeyStartsCapture` can fail. A mutation whose text no longer matches
`hold.rs` stops the self-test with `BLOCKED`; update it from the code.

## Read a result

A pass holds only for the bounds and assumptions under Scope. For a
counterexample, replay the numbered steps against `HoldInput::step` and
`Presses` in `hold.rs`, using the snapshot under `EVIDENCE` if the checkout has
moved. A step the app cannot receive (for example, a release overtaking a press
that is not part of a quick tap) is a modeling error: fix `arrivals` or `play` in
`harness.rs` and say what was wrong. If every step can happen, it is a bug:
report the steps and the harm. Never narrow the sequences or skip a property
to make a run pass.

## When the covered code changes

1. Commit, then run `EVENT=pull_request BASE=origin/main HEAD=HEAD python3 .github/scripts/formal-checks.py --plan`;
   it names each listed item that changed, as the job summary of the PR's `formal` job does.
   Read those items and their diff. A new function that reads or writes the key state is mapped
   by adding its name to `source.json`. The command fails on a renamed or deleted item until
   `source.json` follows. Check whether the change alters what the harness assumes: the two rows and their
   `key`/`set`/`set_write` entry points, a look being `is_over` then `take` then
   `take_lost`, the 1 s overtake window (real wall time, not a fake clock), which
   arrivals Hyprland or the hook can produce per mode, and which presses the
   engine refuses. Read the engine's and runner's callers in
   `crates/thalvi-desktop/src/engine/listen.rs` (`scan`), `engine/release.rs` (`on_key`, `on_release`), `engine/start.rs` (`capture`) and
   `crates/thalvi-app/src/runner.rs` with `runner/run.rs`, `runner/apply.rs`, `runner/microphone.rs`
   and `runner/settle.rs` if the way presses are looked at changed.
2. Update `harness.rs` from the code **before** rerunning: a new key, a new mode,
   a new window, or a new way of looking at presses. Keep the bounds; report any
   reduction. Update each `MUTATIONS` entry whose text moved.
3. Change a property only for a promise that changed on purpose, with evidence
   (a doc comment, test, `decisions/` entry or commit message), and record the
   old wording, the new wording and that evidence here.
4. Run the check and `--self-test`. After a fix, every property must report
   `HOLDS`. Add a `MUTATIONS` entry that reproduces the original failure.

To prove this recipe, in a throwaway worktree make a release while the key is
up leave the phase `Up` instead of `Overtaken(Instant::now())` in
`HoldInput::step` (the `NoOvertakeCredit` mutation) and commit. The command in step 1 must
name `HoldInput::step`. The diff changes no assumption of the harness, so
the check must report
`COUNTEREXAMPLE HoldFollowsItsKey` with a tap whose release overtook its press.
Remove the worktree and confirm the checkout is unchanged.

## Scope

Two rows, both up at the start, the first row a dictate row in each of the four modes or the paste-last key, and the second row a Write or Record audio Hold
row; physical histories of up to 8 key changes, looked at after every arrival, and up to 7 looked
at after any subset of arrivals; every quick tap may arrive release first; every event within 1 s
of the others. One `Presses` cursor that is never skipped. For AltGr alone beside a plain Hold
row: every legal order of up to 8 steps looked at after every step, and of up to 7 looked at after
any subset; a wait may run out at any point after its press (the 200 ms is not modelled), and only
the wait of the latest press or the oldest earlier one runs out at a time. A Stop row's cut of the
capture's audio at its press (`Cutoff::at`) is not part of these properties; that engine test
covers it.

The 32-entry press log cannot overflow within eight events. The bounded
check does not verify eviction.

Not verified: a lock while AltGr still waits to be told from a chord, a key pressed behind the
lock screen unheard and released after the unlock (a press
within 1 s of that release reads as overtaken, as after a late start), histories longer than the bounds, events more than a second apart
(an expired early release), a key already down when the app starts or when
Hyprland binds the keys late (`hold_binds.rs`: after a refused start, or when it
replaces binds whose program is gone), which can deliver a release without its
press, other
cursors and `skip`, the Windows hook's own event handling, the engine's
reaction to a press beyond `take` (cues, capture, delivery, refusals), and real input
devices. The harness drives the real `HoldInput` and `Presses` on one thread;
real producers and the engine run on different threads, and the watch channel
makes each `change` atomic.
