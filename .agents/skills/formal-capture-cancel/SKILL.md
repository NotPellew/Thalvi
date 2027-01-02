---
name: formal-capture-cancel
description: Check that desktop cancellation, pause, quit and a screen lock prevent a capture from entering delivery. Use on changes to the files listed in source.json next to this skill. Update the source-mapped TLA+ model before rerunning when covered code changes.
---

# Formal capture cancellation

Run `.agents/skills/formal-capture-cancel/scripts/check.py` from the repository root.
See [Run](#run) for prerequisites and negative controls.

TLC checks one capture with up to three queued controls. A pass covers
cancellation and a screen lock through the final delivery decision. Check the [Submit preview
and destination](../verify-thalvi/features/submit.md) separately on the desktop.

## Property

An ending control queued before the capture's final control drain empties must
prevent that capture's accepted result from entering delivery, even if a later
control resumes listening. The CPU replay separately checks that the result's text is kept once, as cancelled.
A screen lock before that same drain empties prevents delivery too, also when the
screen is unlocked again meanwhile. Breaking this promise can type text, press Enter, execute a configured task
or copy a recording after the user cancels, pauses or locks the screen.

## Covers

The mapped items are listed in `source.json`.

Covers: crates/thalvi-app/src/runner.rs crates/thalvi-app/src/runner/command.rs crates/thalvi-desktop/src/engine/listen.rs crates/thalvi-app/src/runner/requests.rs crates/thalvi-app/src/runner/settle.rs crates/thalvi-app/src/runner/apply.rs crates/thalvi-app/src/runner/run.rs crates/thalvi-desktop/src/engine.rs crates/thalvi-desktop/src/engine/conclude.rs crates/thalvi-desktop/src/engine/drive.rs crates/thalvi-desktop/src/engine/finish.rs crates/thalvi-desktop/src/engine/frames.rs crates/thalvi-desktop/src/engine/interrupt.rs crates/thalvi-desktop/src/engine/release.rs crates/thalvi-desktop/src/engine/start.rs crates/thalvi-desktop/src/engine/write.rs crates/thalvi-desktop/src/recognizer.rs crates/thalvi-desktop/src/delivery.rs crates/thalvi-desktop/src/realtime.rs crates/thalvi-desktop/src/openai_live.rs crates/thalvi-desktop/src/local.rs crates/thalvi-desktop/src/engine/submit_preview.rs crates/thalvi-desktop/src/audio.rs crates/thalvi-desktop/src/capture.rs crates/thalvi-desktop/src/feed.rs crates/thalvi-desktop/src/engine/audio_hold.rs crates/thalvi-desktop/src/engine/screen.rs crates/thalvi-app/src/runner/lock.rs '.agents/skills/formal-capture-cancel/**'

They include buffered live recognition,
deferred reload after download, and waiting for an on-device load. Their mapped actions remain below. Microphone
switching, and closing one that went silent, happen after capture; notices, metrics and endpoint payload changes
add no delivery path. `Control::Overlay` and `Control::OfferFailed` only keep a failure to show
later: they return false from `Requests::ends` and leave `ended` alone, so the model omits them.
`Control::ModelsUsed`, which only puts off freeing idle models' memory between captures, is omitted for the same reason.
`Control::ListKey`, a key of the open list of recent dictations, also leaves `ended` unchanged during a capture.
That list and its paste (`runner/pick.rs`) belong to no capture, so they are outside this model;
`runner/tests/pick.rs` checks that Cancel, pause and a screen lock close it without a paste.
A queued `Control::Command` during another capture is received as `command`,
which also leaves `ended` unchanged. The overlay still sends `Cancel` after
revoking any command. The Control route has its own settlement and never
enters dictation delivery. Its atomic stop checks across blocking host calls
are outside this model and covered by the barrier test in `engine/control.rs`.

The three checked invariants have these exact meanings:

- `NoDeliveryAfterStop`: a control ending this capture before the final empty
  receive prevents admission to delivery.
- `NoDeliveryAfterLock`: a screen lock during this capture prevents admission to
  delivery. Its words are only kept, and a recording is copied after the unlock.
- `AcceptedOnlyAfterLoad`: a capture cannot enter its cleanup, accepted ending,
  preview, confirmation or writing stage while its recognizer is still loading.

All paths below are repository-relative. [source.json](source.json) lists
the mapped items. A PR that changes one runs this check; whether the model still
describes the changed item is for its author to judge.

| Code | Model actions and boundary |
| --- | --- |
| `crates/thalvi-app/src/runner.rs`: `Control`; `crates/thalvi-app/src/runner/requests.rs`: `Requests::take`, `Requests::read_queued` | `Send`, `DrainOne`, `NextOff`, `Ends`; one channel send or one receive plus runner-local state update. Every receive and drain accumulates ending decisions with OR into `Requests::ended`. `Apply` has no cancellation effect. |
| Same file: `drive` | `PreEmpty`, `Receive`, `FinishEmpty`; pre-start drain, cancellation callback while capture is Pending, and completion drain. Biased polling starts the capture before a later control branch can run. `ended` is never reset inside the call, so a control consumed by `Receive` still counts at `FinishEmpty`. |
| `crates/thalvi-app/src/runner/settle.rs`: `Runner::capture`, `Settling::settle` | One `drive` call follows `Engine::capture` and then, for a Paste or Write, `Finishing::finish`, so the model keeps them as stages of one capture; its cancel callback cancels both. `FinishEmpty` admits an Accepted result only if `ended` is clear. This is delivery admission at the last empty receive, not an atomic physical host effect. An ended capture skips `Delivery::finish` and is kept as cancelled. |
| `runner/settle.rs` (`Runner::audio_hold`) and `engine/audio_hold.rs` (`Engine::record_audio`, `Engine::collect_audio`) | `BeginAudio` takes the same pre-start drain into a recording. Local preview events and the concurrent window lookup neither read controls nor change the result, so they leave the model state unchanged. `Receive` can interrupt it. `AudioReturns` sends release, cancellation, or failure to the final drain; a failure may carry a kept clip (`"kept"`). `FinishEmpty` admits an accepted result or a failed result with a kept clip only if `ended` is clear; a failed result without a clip delivers nothing. Only an accepted result can also request a paste. |
| `crates/thalvi-desktop/src/engine.rs`: `EngineHandle::cancel`; `engine/start.rs`: `Engine::capture`; `engine/drive.rs`: `Engine::drive`, `Engine::on_event`, `Engine::on_quiet`; `engine/frames.rs`: `Engine::on_frame` | `cancelPending` represents the watch version change. Capture entry consumes the old version. `Accept` and `ActiveCancelled` abstract capture work and pauses for routes other than Submit. The upload final leaves the pending review inside the cancel-first capture loop. |
| `engine/conclude.rs`: `Engine::conclude`, `Engine::end_cue`, `Engine::end_with` | `CueReturns`, `CloseReturns`; an accepted cue runs independently and changes feedback state only. Recognizer release polls cancellation first and advances without waiting for the cue. Non-accepted endings still join cue and release, except a capture that heard nothing, whose cue also runs independently (`Engine::play_ending_cue`); none of them admits delivery. |
| `engine/start.rs`: `Engine::start`, `download_started`; `recognizer.rs`: `Recognizer::loading`; `local.rs`: `LocalRecognizer::connect`, `loading` | `starting`, `Loaded`, `LoadFailed`; the wait for an on-device model is unbounded and polls cancellation first. `Accept` is enabled only after `Loaded`. A download or load failure is `LoadFailed`, a failed capture that delivers nothing. Frames read during that wait, including after a hold is released or a Stop or Toggle press, are not a delivery or cancellation step. |
| `engine/start.rs`: `Engine::start`; `engine/drive.rs`: `Engine::drive`; `engine/release.rs`: `Engine::on_release`; `engine/conclude.rs`: `Engine::prepare_submit`; `engine/interrupt.rs`: `Engine::drain_interrupted`; `engine/frames.rs`: `Engine::end_input` | `AudioFault` leaves the live ending path, including any Submit preview or pause. `FaultConnected` waits under the startup deadline. `FaultAudioSent` and `FaultInputEnded` represent distinct cancellation-first waits; repeated frame sends stutter in the former. An already released capture starts in the final wait. `FaultReturns` keeps an interruption as failed or cancelled. The final timeout and behind ceiling are abstracted as ways that the wait can complete. |
| `engine/screen.rs`: `UntilLocked`; `engine/interrupt.rs`: `Engine::conclude_unlocked`; `engine/finish.rs`: `Finishing::finish`; `runner/lock.rs`: `withheld`, `Runner::tell_stopped`; `runner/settle.rs`: `Runner::capture`, `Runner::audio_hold` | `ScreenLocks` is the desktop's report, at any step. Before acceptance the locked frame source fails, which is one cause of `AudioFault`. `LockStops` cuts the recognizer release or the write after acceptance as a cancel does; the engine reports a failure instead of a cancel, and neither is admitted. `FinishEmpty` reads the lock with `ended` after the last empty receive. `tell_stopped` copies a stopped recording in a later flow. |
| `engine/finish.rs`: `Finishing::finish`, `FinishCancel::cancel`; `engine/write.rs`: `Writer::write`, `Writer::clean`, `bounded`; `engine/conclude.rs`: `Engine::prepare_submit` | `writing`, `cleaning`, `Prepare`, `WritingReturns`, `CleanupReturns`. Awaited stages poll cancellation first. Cleanup is opt-in for Paste and Submit. Submit cleanup runs in the engine and finishes before the preview. Paste cleanup and writing follow the recognizer's release, in a `Finishing` with a cancel of its own; `cancelPending` stands for that one too. `Engine::end_capture` only opens the microphone and refuses presses. |
| `engine/drive.rs`: `Engine::arm_pending`, `Engine::on_preview`, `Engine::on_quiet` and `engine/submit_preview.rs`: `SubmitPreview::shown`, `SubmitPreview::failed` | `ShowSubmit` publishes the confirmation. `PreviewReturns` waits for the full text to be shown and `ConfirmReturns` waits for the quiet pause before acceptance. Only a shown preview turns its text into the accepted submit. A failed preview ends the capture. Local speech, and speech the recognizer has not decoded yet, extend the modeled wait without admitting delivery. |
| `crates/thalvi-desktop/src/recognizer.rs`: `RecognizerSession`; `crates/thalvi-desktop/src/realtime.rs`: `RealtimeSession::close`; `crates/thalvi-desktop/src/openai_live.rs`: `OpenAiSession::cancel`, `OpenAiSession::close` | `CloseReturns` may occur before or after the independent accepted cue. Network close is awaited under a timeout, so it can remain Pending; `OpenAiSession::close` aborts its upload task and returns at once. |
| `crates/thalvi-desktop/src/delivery.rs`: `Delivery::finish`, `paste_in`, `call` | `delivered` abstracts admission to a valid configured host action. Actual host execution is outside the proof; once admitted it can run via `spawn_blocking`. A screen lock after admission is outside the model too: `deliver_piece` stops before the next piece or Enter. Other changes to this file are not covered by the model. |

## Run

TLA+ with TLC explores all interleavings in the stated finite model; it fits
this ordering property but does not execute the production implementation.

From the repository root, with Python 3.12+:

```sh
.agents/skills/formal-capture-cancel/scripts/check.py
```

The command installs TLC's stable `v1.7.4` release artifact (TLC2 Version 2.19 of 08 August 2024) into
`${XDG_CACHE_HOME:-~/.cache}/thalvi-formal/` and verifies SHA-256
`936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`.
It is a published release whose file does not change. The `v1.8.0` pre-release
is re-uploaded upstream, which broke the old checksum on 2026-11-06.
[Upstream tool and download instructions](https://github.com/tlaplus/tlaplus).

Use an existing `java` (11+). On Linux x86-64 without Java, the command installs
Temurin JRE `21.0.9+10` in the same user cache, verifying archive SHA-256
`aeab55d064a1a27a3744b0880b9b414077b4ed2b1790817eea3df60aec946431`.
Other platforms need a user-installed Java on PATH. No system package install
is performed. Downloads require network access only on the first run.

A faithful run here explores 199,272 distinct states (770,990 generated) with no
error; a warm full check takes about 2 s, and the self-test about 5 s. The model includes
submit cleanup, preview, confirmation and the separate audio hold. Each TLC invocation has a 120 s limit and 512 MB heap limit.
State counts are receipts for this model, not acceptance criteria for a changed model.

A passing run deletes its `/var/tmp/thalvi-formal-...` folder. A counterexample, a
run blocked once the folder exists, and `--self-test` keep it and print `EVIDENCE=/var/tmp/thalvi-formal-...`
(TLC output, trace, copied model/config and generated states). Exit 0 prints `PASS`;
exit 1 prints `COUNTEREXAMPLE` and `FAIL`; exit 2 prints `BLOCKED` for a tool
error or timeout. The current faithful result is exit 0.
Never turn a failure into a success verdict.

Check the negative controls after changing the verification:

```sh
.agents/skills/formal-capture-cancel/scripts/check.py --self-test
```

This runs the full faithful model, then each control with its named invariant
alone, so another violation cannot hide a missing detector:

| Control | Broken code behavior represented | Must fail |
| --- | --- | --- |
| `DropCompletionGuard` | `Settling::settle` admits an ended capture | `NoDeliveryAfterStop` |
| `ForgetEarlierStop` | `Requests::take` overwrites `self.ended` instead of OR-ing | `NoDeliveryAfterStop` |
| `DropLockGuard` | `Runner::capture` settles a locked capture as the engine returned it | `NoDeliveryAfterLock` |
| `accept-before-load` | `Engine::start` permits an accepted ending before connect completes | `AcceptedOnlyAfterLoad` |

The last control edits a copy of the model and requires an exact match;
no working-tree source is changed. `SELF-TEST PASS` means the faithful model
passed and all four controls broke exactly their named invariant. It is not
physical desktop verification. The production config remains `Scenario = "all"`,
all mutation constants FALSE, `MaxControls = 3`.

For a deterministic CPU replay against the real engine and delivery, plus
`Control`, `Requests`, and `drive` extracted from the current runner files
with only their restricted visibilities dropped:

```sh
.agents/skills/formal-capture-cancel/scripts/repro.py
```

The formal gate runs this replay whenever it selects this skill, after the
check, self-test, chart and `test_check.py`.

This copies tracked Rust sources to a new `/var/tmp/thalvi-cancel-repro-...`
directory, runs the workspace's pinned Rust toolchain, Cargo config and locked Cargo
dependencies offline, and builds only the desktop library test in a dedicated
user-cache target directory. It needs cached Cargo dependencies and native
build prerequisites listed in `.github/scripts/gates`; a cold build of `ort-sys` still downloads
ONNX Runtime unless ort's user cache holds it. It uses immediate fake cues, an event-gated
fake recognizer close and a recording host; no audio, native host, model, or
service is used. The runner's `Control`, `Settling`, `while_delivering`,
`Requests` and `drive` are extracted unchanged except that restricted visibilities
(`pub(super)`) are dropped, so the replay settles the
real engine's outcome through the real admission code.
A finding prints `FINDING` and exits 1; a resolved replay exits 0; a compile or
setup failure, a build over 900 s or a replay over 300 s exits 2 and prints the log's last lines. Raw evidence stays outside Git.
The replay observes a cancelled outcome carrying the
dictated text with `ended=true`, no host call, and one cancelled history entry
and draft carrying the text.
The second replay gates the same shutdown without Cancel, presses and releases
the hold key while close is pending, and checks one refusal and successful delivery.
The settings replay extracts `Runner::apply_engine` and `refuse_unheard` the same way,
gates a fake rebuild, and checks one refusal for a tap or held press just before
Apply or during the rebuild, through both
success and failure. It also replays identical and retune-only Apply handoffs with the real engine,
accepting a held press or reporting a completed tap with a too-quick notice. It checks engine retune/rebuild handoffs, not the outer `Runner::apply` microphone
switch, model loading or native input. A warm replay takes about 5 s.
The replay respects an existing `TMPDIR` and `CARGO_TARGET_DIR` for managed jobs.

### Chart

A review aid, separate from the check:

```sh
.agents/skills/formal-capture-cancel/scripts/check.py chart
```

It runs the same pinned TLC on the faithful model under `TypeOK` alone, in `/var/tmp`, and
redraws [chart.mmd](chart.mmd) from [view.py](view.py) with `scripts/chart.py` (about 6 s;
it prints `CHART written states=<n> arrows=<n>`). A `CHART skipped` line or a chart error never
changes the check's result. When the model changes, update `view.py` with it (every action
must be in `ACTIONS`), then rerun `chart`.

Compare the chart with what the product should do before reading TLA+.

```mermaid
stateDiagram-v2
  state "delivery admitted" as s1
  state "dictation cleanup before Enter" as s2
  state "ending cue plays, recognizer releases" as s3
  state "ending interrupted audio input" as s4
  state "explicit write request" as s5
  state "listening [a stop was seen]" as s6
  state "microphone failed, waiting for the recognizer" as s7
  state "nothing goes out" as s8
  state "reading controls queued before the capture" as s9
  state "recognizer connecting or loading" as s10
  state "recording [a stop was seen]" as s11
  state "recording audio" as s12
  state "sending queued microphone audio" as s13
  state "settling [a screen lock was seen]" as s14
  state "settling [a stop was seen]" as s15
  state "showing the text for approval" as s16
  state "waiting for the full text on screen" as s17
  state "waiting for the last words" as s18
  [*] --> s9
  s2 --> listening: cleanup returns
  s2 --> s15: cleanup returns
  s2 --> s13: the microphone failed
  s2 --> s18: the microphone failed
  s3 --> s5: recognizer released
  s3 --> settling: recognizer released
  s3 --> s14: recognizer released
  s3 --> s15: recognizer released
  s4 --> s18: finishes recognizer input
  s4 --> settling: recovery finishes
  s4 --> s14: recovery finishes
  s4 --> s15: recovery finishes
  s5 --> settling: write request returns
  s5 --> s14: write request returns
  s5 --> s15: write request returns
  listening --> s2: Enter ending needs cleanup
  listening --> s17: full text is ready to preview
  listening --> s6: reads a control
  listening --> s13: the microphone failed
  listening --> s18: the microphone failed
  listening --> s3: user ends the dictation
  s6 --> s15: capture cancelled
  s7 --> s13: recognizer is ready
  s7 --> settling: recovery finishes
  s7 --> s14: recovery finishes
  s7 --> s15: recovery finishes
  s9 --> listening: no controls left
  s9 --> s8: no controls left
  s9 --> s10: no controls left
  s9 --> s12: start recording
  s10 --> s15: capture cancelled
  s10 --> settling: load fails
  s10 --> s14: load fails
  s10 --> listening: model ready
  s10 --> s7: the microphone failed
  s11 --> s15: release, cancel, or error (± kept clip)
  s12 --> s11: reads a control
  s12 --> settling: release, cancel, or error (± kept clip)
  s12 --> s14: release, cancel, or error (± kept clip)
  s13 --> s4: queued audio reached the recognizer
  s13 --> settling: recovery finishes
  s13 --> s14: recovery finishes
  s13 --> s15: recovery finishes
  settling --> s1: no controls left
  settling --> s8: no controls left
  settling --> s15: reads a queued control
  settling --> s14: the screen locks
  s14 --> s8: no controls left
  s14 --> s15: reads a queued control
  s15 --> s8: no controls left
  s16 --> s3: confirmation ends
  s16 --> settling: confirmation ends
  s16 --> s14: confirmation ends
  s16 --> s15: confirmation ends
  s16 --> s13: the microphone failed
  s16 --> s18: the microphone failed
  s17 --> settling: preview is shown or unavailable
  s17 --> s14: preview is shown or unavailable
  s17 --> s15: preview is shown or unavailable
  s17 --> s16: preview is shown or unavailable
  s17 --> s13: the microphone failed
  s17 --> s18: the microphone failed
  s18 --> settling: recovery finishes
  s18 --> s14: recovery finishes
  s18 --> s15: recovery finishes
```

## Read a result

A pass holds only for the bounds and assumptions below. For a failure, open
the printed `tlc.txt`; replay each named action against the mapped function.
An impossible step is a modeling error: correct it from the code and explain
what was wrong. If every step is possible, report the bug and its harm.

## When the covered code changes

1. Commit, then run `EVENT=pull_request BASE=origin/main HEAD=HEAD python3 .github/scripts/formal-checks.py --plan`;
   it names each listed item that changed, as the job summary of the PR's `formal` job does.
   Read those items and their diff, following moved functions and new writes to cancellation
   or delivery state; map a new function that reads or writes that state by adding its name to
   `source.json`. The command fails on a renamed or deleted item until `source.json` follows. Read the
   items even if a change looks cosmetic.
2. Update actions from the code **before** running TLC. Preserve separate await
   boundaries and queue iterations. Do not model `end_with` as one indivisible
   operation. Do not assume that invoking the cancellation callback guarantees
   a cancelled outcome.
3. Change the property only if the product promise deliberately changed, with
   evidence from a decision, contract, test or commit. Preserve bounds; report
   any necessary reduction. Never tune the model to hide a counterexample.
4. Run the full check and negative controls. Replay any new counterexample;
   preserve a real failure. The known failure may be resolved only with code
   evidence and a faithful full-model pass, plus the real-code replay.

To prove the recipe in a throwaway worktree, change `Requests::take` in
`crates/thalvi-app/src/runner/requests.rs` from `self.ended |= ends;` to
`self.ended = ends;` and commit. The command in step 1 must name `Requests::take`. Read that
diff and set `ForgetEarlierStop = TRUE` in the scratch config; the full check
must report `COUNTEREXAMPLE NoDeliveryAfterStop`.
The local `read_queued` accumulator still ORs its decisions; mutating only that
local accumulator no longer reproduces the fixed delivery bug. Remove the
scratch worktree and rerun the faithful check. Product files in the working
checkout must be unchanged.

## Scope

One capture, initially listening, one recognizer for dictation or none for Record audio, one logical FIFO producer (representing
channel send order), and zero to three controls from Cancel, pause, resume,
toggle, Apply, an update's restart request (never ending a capture: the engine answers busy) and Quit. Every combination of enabled and disabled writing,
dictation cleanup and submit is explored. Each queue send, each receive, and each modeled awaited
completion is a separate transition; repeated cleanup awaits are abstracted as stuttering; synchronous runner-local updates are
combined where no other actor reads them. The final empty receive is the
admission fence. Sends after that fence belong to the next flow and are not
covered; native delivery need not already have occurred at the fence.
The same holds for a screen lock after the fence. Delivery reads the lock again before
each piece it pastes and before Enter, which the runner test
`a_lock_between_two_pieces_stops_the_paste_and_tells_how_it_ended_after_the_unlock` covers.

The ordinary pre-accept capture pipeline is abstracted as an accepted result or
an observed cancellation. Microphone fault recovery has separate connection,
frame send, input-end and recognizer wait stages before its non-accepted end.
The chart's delivery states represent admission of an accepted action. The
clipboard-only recovery of failed text is exercised by the runner tests.
The replay runs with dictation cleanup off. Recognition and silence correctness, watch wraparound,
channel disconnection, thread/process failure, repeated captures, more than
three controls, liveness/fair scheduling, config application, history writes,
real sockets/audio/cue devices, OS focus, clipboard, key injection and native
platform behavior are not verified. `Apply` stands for any settings payload
because payload content does not change `Requests::take`'s ending decision.
The Rust replay covers two concrete shutdown orderings, not these exclusions.
