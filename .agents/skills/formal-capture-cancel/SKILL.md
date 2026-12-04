---
name: formal-capture-cancel
description: Check that desktop cancellation, pause, and quit prevent a capture from entering delivery. Use on changes to the files listed in source.json next to this skill. Update the source-mapped TLA+ model before rerunning when covered code changes.
---

# Formal capture cancellation

## Property

An ending control queued before the capture's final control drain empties must
prevent that capture's accepted result from entering delivery, even if a later
control resumes listening. The CPU replay separately checks that the result's text is kept once, as cancelled.
Breaking this promise can type text, press Enter, or execute a configured task
after the user cancels or pauses.

## Covers

The sync commit and source hashes are recorded in `source.json`. The notes below map covered changes to the model.

Dictation style (#770) synchronously shapes accepted Paste in
`Engine::finish_transcript`, and Submit in `Engine::on_armed` or
`Engine::prepare_submit` before the preview. It runs after formatting and any
cleanup, adds no await or control read, and leaves delivery admission and the
model's actions and bounds unchanged.

Spoken formatting and symbols (#769) add a synchronous pass inside
`Engine::format_final_text`, between replacements and numbers. Submit preview
uses the rewritten text through its existing admission and cancellation steps.
A new line reaches the unchanged terminal rule like any other line break.
Delivery changes only in its test, so model actions and bounds are unchanged.

Phrase replacements (#768) run synchronously in `Engine::format_final_text`.
`Engine::on_armed` formats Submit before cleanup and preview, and
`Engine::finish_transcript` formats accepted Paste and Write before their existing
awaits. The formatter changes only the text and the number count metric. It adds
no await, control read, cancellation write or delivery admission, so model actions
and bounds are unchanged.

Microphone interruption recovery (#760) keeps queued speech under the hold cutoff. `Engine::start`
can wait for a session under its readiness deadline after a fault. `Engine::drive` and
`Engine::on_release` switch from recognizing endings to keeping finalized words before sending the
rest of the queue. Recovery polls cancellation first when sending frames, ending input and waiting
for finals. `Engine::end_input` may await a streaming flush. The current buffered finish methods
only mark the input complete. A capture whose input already
ended keeps its existing deadline and skips the input-end call. The same cancellation-first
`Engine::end_input` serves ordinary releases, which remain in the active phase. A streaming release
can keep its remaining partial when the recognizer finishes or the bound expires. During recovery
this adds plain words without an ending or another await. The failed capture goes through cue and
session release and the runner's existing completion drain, which still fences clipboard recovery.

Buffered Submit and Task (#880) stay in `Engine::drive` after the upload final. `Engine::on_event`
ends the upload wait, and `Engine::on_frame` keeps running local voice detection during the ending
pause. The existing cancellation branch still wins over `Engine::on_quiet`. The model now places
`ShowSubmit`, `PreviewReturns` and `ConfirmReturns` before the accepted cue and recognizer close.
The Task pause stays within the abstract active phase. The final control drain is unchanged.

Restoring the clipboard after a Windows paste (#763) makes `Delivery::paste_in` spawn one task after the host's
`deliver` reports a paste that reached the window: it waits 500 ms and calls the host's `restore_clipboard` through `call_host`, which
`Delivery::call` now delegates to unchanged. The task runs after delivery was admitted and finished, writes no
cancellation state and delivers no text; `runner.rs` changes only its test host. Model actions and bounds are unchanged.

Hyprland clipboard recovery (#762) serializes `Delivery::paste_in` and the delayed restore. The new
lock is taken after the runner admits delivery. A later paste aborts any earlier restore still
waiting for the lock before it starts a host call. The lock neither reads nor writes ending controls,
so it adds no step before delivery admission. The model's actions and bounds remain unchanged.

The fed-hold runner test (#771) now makes its clip voice the first three frames and steps the paused clock so they all reach the engine before release. Only the test fixture changed: `Requests`, `drive`, `Runner::capture` and `Settling::settle` are untouched.

The whole-clip silence gate (#771) counts voice frames with a fresh non-strict detector in `engine.rs` and withholds frames from a buffering recognizer until three are heard, keeping only the last 2 s of leading silence before voice. `on_frame`, `start_drive`, `on_release`, `hold_done`, `finish_hold` and `on_tail` can end a capture as `NothingHeard` before any upload, through the same non-accepted failure paths; `hold_done` still accepts only words that reached the capture. A skipped call and a filtered result add a metrics line with the rule, never text. `OpenAiSession::next_event` filters a transcript before emitting `Final`; the session's `cancel` and `close` are unchanged. These are synchronous pre-accept reads and local frame storage: no await, control read, cancellation write or delivery path is added, so the model actions and bounds are unchanged.

The shell-paste fix (#765) adds two `Delivered` variants that carry a shell class name, maps the copied one to its notice and records one `desktop_host_call` metric for either outcome in `Delivery::paste_in`. All three happen after the host call returns, inside the already-modeled `delivered` action: no new await, queue step, cancellation write or delivery admission, so the model actions and bounds are unchanged.

Classifying a silent recognizer's handshake timeout (#841) adds `RecognizerError::TimedOut` and maps
`thalvi_asr::Error::Timeout` to it in `realtime.rs`'s failure classifier. That changes only the words
and headline of a connection that failed before a session existed; no await, queue step, cancellation
write or delivery path changed, so the model actions and bounds are unchanged.

Endings from partials: a partial that stays quiet for 240 ms arms an ending, or "never mind", through `Engine::on_quiet_frame`
inside `Engine::on_frame`, which now returns an optional `Done` that `drive` handles like any other, including `Prepare` for a
submit's cleanup. `Engine::on_armed` is the body `on_final`'s armed branch had. Frames reach the recognizer while a partial-armed
ending waits. These are synchronous reads and local state: no await, control read, cancellation write or delivery path is added,
and a cancel still wins the same biased select, so the model actions and bounds are unchanged.

Dropping the conversation wake head (#804) changes only `runner.rs` tests: two wake configs lose
their `conversation` key and one case its name. No production code in the covered files changed.

A Task ending whose text is no task (#913) is delivered as a Paste of the whole capture. `CaptureSession::on_final` arms
endings as before and also keeps the capture as said, privately beside the armed ending; `CaptureSession::poll_ready`
picks the route when the pause ends, inside the engine's existing `on_quiet` acceptance. `keep_finals` still clears the
armed ending. Neither Task nor Paste is Submit, so both stay in the abstract `Accept`: no await, control read,
cancellation write or delivery path is added, and the model actions and bounds are unchanged.

Removing the Discord action (#804) deletes one `Task` variant and its always-refused host call from
`delivery.rs`. `Delivery::run_task` still decides a task and calls `tasks::execute` through the same
`call` beneath `Delivery::finish`; no await, queue step, cancellation write or delivery admission
changed, so the model actions and bounds are unchanged.

Dropping unused code (#805) removes `EngineState::ConfirmingSubmit` and the write-only `Live::capture_end`. A submit's cleanup still runs inside the capture under the same cancellation-first `bounded` call before its ending; `prepare_submit` and `cleans_before_confirm` keep their await boundaries and the final empty receive still fences delivery. Dropping `Finished.text_delivery` removes a field written at delivery but never read; `Delivery::paste_in` keeps the same terminal hold-back, `keep` and `deliver` calls. `OpenAiSession::next_event` drops a match arm that returned a `Final` unchanged; the receive and every error path stay. Model actions and bounds are unchanged.

Removing the ending spotter (#803) deletes `load_spotter` and the spotter fields from `Parts`, `Loaded` and `Engine`, along with the per-frame spotter work, the disputed-ending notice and its cue, and the `CaptureSession` clone those claims used. The removed timer was a display branch below the cancellation branch of the capture select; it never wrote cancellation state or admitted delivery. `Requests::take`, `Requests::read_queued`, `drive`, `Runner::capture`, `Settling::settle` and the engine's ending and release paths keep their await boundaries and the final empty receive, so the model actions and bounds are unchanged.

The listener repair for #776 calls a `LearnFields` callback from `Runner::run` at start and from
`Runner::set_learning` when the switch changes. The callback only tells the desktop to open or close
its a11y connection; it adds no await, control receive, queue step or write to `Requests::ended`
before the final empty receive, so the mapped actions and both bounds are unchanged.

Covers: crates/thalvi-app/src/runner.rs crates/thalvi-desktop/src/engine.rs crates/thalvi-desktop/src/engine/submit_preview.rs crates/thalvi-desktop/src/recognizer.rs crates/thalvi-desktop/src/delivery.rs crates/thalvi-desktop/src/realtime.rs crates/thalvi-desktop/src/openai_live.rs crates/thalvi-desktop/src/local.rs crates/thalvi-desktop/src/audio.rs crates/thalvi-desktop/src/capture.rs crates/thalvi-desktop/src/feed.rs '.agents/skills/formal-capture-cancel/**'
They include buffered live recognition,
deferred reload after download, and waiting for an on-device load. Their mapped actions remain below. Microphone
switching happens after capture; notices, metrics and endpoint payload changes
add no delivery path. `Control::Overlay` (8df760f) returns false from `Requests::ends`, so it never sets `ended` and neither admits nor blocks delivery, the same as `Apply` for this property; it is not one of the modeled controls. No product promise or bound changed in this maintenance.

Learning from corrections (#776) adds a synchronous `Host::watch_field` call in
`Delivery::paste_in`, only after the terminal hold-back and before `deliver`. It returns at once and
does no I/O, so no field read holds back the paste. `Finished.field` carries the unresolved probe,
and the watch task `Runner::capture` spawns after settling resolves it in `spawn_blocking` before
`learn::watch` starts its 250 ms reads. A newer paste, the switch going off or quit stops that watch;
no await, queue step or write to `Requests::ended` is added before the final empty receive. Both
awaits (probe resolution, then field reads) live in a task spawned after delivery and cannot retract
a paste. Model actions, cancellation writes and bounds are unchanged.

The kept fix (#776) is now written to History, and that write awaited, before `Learning::offer`
tells Settings to reread it. That await is a third one in the same watch task spawned after
delivery, so it cannot hold back or retract a paste; actions, writes and bounds are unchanged.

Status announcements (#394) publish engine states and streaming hold releases
in order. Display reads the same states and the screen reader can also hear
Finishing when a released hold is waiting for its last words. These synchronous
notifications add no control receive, cancellation write or delivery path.

The one-recognizer change (#727) removes the extra recognizers, the chat-model
merge of their texts and the final pass. `Engine::conclude` returns the live
text once the recognizer is released, so the `extras`, `extra`, `merged`,
`secondary`, `finalMode` and `settled` variables and their actions
(`SecondaryReturns`, `FinalReturns`, `FinalCleanupReturns`) are gone, and so are
`Engine::drop_streams`, `Engine::merge`, `Engine::ask_merge`,
`Engine::start_final_pass`, `Engine::wait_final_pass` and
`Engine::confirm_final_submit`, with `engine/streaming.rs` and
`engine/final_pass.rs`. What remains is one capture: the load wait, a submit's
cleanup before its confirmation, the ending cue and recognizer release, the
explicit write, the preview and the confirmation. The two remaining invariants
keep their meaning, and the final empty receive is still the admission fence.

`Runner::capture` now also tells a capture that failed in the recognizer from one
that failed in delivery (`undelivered`) when it sets the status's failure kind,
after `Settling::settle` has already decided what reaches the host. That is a
label on the status, not a delivery path, so the mapped actions are unchanged.

The keybinds change (#654) lets a Toggle or Stop key end a key capture while it runs
(`Engine::on_stop`), and a Hold row's release still ends its own capture. It adds no control,
cancel, pause, quit or delivery path: the ending is a key press the capture already watched,
and `Engine::capture`'s cancel branch and `Runner::capture`'s ending requests are unchanged, as
are the bounds and the model's actions.

`Engine::capture` now also records the delivery route on a delivered capture's
metrics line, after `set_state(Listening)` and after the outcome has already
been decided. That write is not a delivery path and adds no cancellation or
queue step, so the mapped actions are unchanged.

The certificate diagnostics change only failure classification in
`recognizer.rs`, `realtime.rs` and `openai_live.rs`. The inspected close, cancel
and loading methods are unchanged: failed connections still deliver nothing,
with no new await or queue step. Model actions remain unchanged.

The experimental Whisper entry (#481) only retypes `Control::ReloadSpeechModel`'s payload, which `Requests::take` still does not count as
an ending, and passes the helper folder into `Chosen::new`; `drive`, `Runner::capture` and `Settling::settle`
are unchanged. Its `WhisperSession` (`crates/thalvi-desktop/src/whisper.rs`) buffers like `OpenAiSession`:
`cancel` and `close` return at once, and dropping a session with its request in flight aborts the request
task and kills the helper, so a late reply has no receiver. Model actions are unchanged. `Live::tail` now waits `RecognizerSession::final_wait()`
after the release of a buffered capture (11 s by default, the helper's request timeout plus a second for
Whisper) instead of a fixed 11 s; running out is the same non-accepted failure, polled after cancellation,
so the model actions are unchanged. Its Vulkan previews (#482) are `RecognizerEvent::Partial`s that
`WhisperSession` returns only before `finish_audio`; the engine's `on_partial` publishes them for display and
never admits one to delivery, the same path the model abstracts for every live recognizer. The model does not
cover preview ordering inside the session; `whisper.rs` tests do.

The download-size notice (#485) changes only `runner.rs`'s tests module, for
`Step`'s new `Download` payload. No mapped function
changed, and `engine.rs`, `recognizer.rs` and `local.rs` are untouched, so the model actions are unchanged.

The scripted-feed wait fix (#612) changes only `pump_until` in `runner.rs`'s tests module. No mapped
function changed, so the model actions are unchanged.

The learning switch tests (#796, bounded for #799) change only `runner.rs`'s tests module, with a gated fake field. No
mapped function changed, so the model actions are unchanged.

Retrying a wake model after its download (#616) changes only `runner.rs`'s tests module, for a rig whose
wake head loads once cached. No mapped function changed, so the model actions are unchanged.

Holding unconfirmed lines back from a terminal adds a branch to `Delivery::paste_in` after admission: when the
route is not Submit, the text has a line break and `Host::is_terminal` (a synchronous read of the bound target) says
the window is a terminal, it keeps the text on the clipboard through `keep` instead of calling `deliver`. Both are
host actions after `FinishEmpty`, with no new await, queue step or write to cancellation state, so `delivered`
still abstracts the admission and model actions are unchanged. `runner.rs` changes only in its tests module, for
the new host method.

The app styles change (#464) passes the bound window's app and title into
`Engine::capture` and keeps a local copy for Settings before capture begins.
`Delivery::writing_target` reads the retained target without a platform call.
Prompt selection and its metric are synchronous local values; the writing
request still runs under the same cancellation-biased `bounded` call.
`Requests`, `drive`, `Settling::settle`, the close/cue joins and
loading waits are unchanged. No model action, await boundary or bound changes.

A hold released while an on-device model is still loading keeps `Engine::start` reading microphone frames.
Frames after the release cutoff are discarded and are not delivered. The read stays in the same
cancellation-first select: the wait is still unbounded, `Accept` is still enabled only after `Loaded`,
and a cancel still wins. Model actions are unchanged.

The runner-control property (#525) moves desktop loading and
microphone blocking work behind `Rig` and `Input`, with the same awaits and FIFO controls.
`Requests::take`, `Requests::read_queued`, `drive`, `Runner::capture` and `Settling::settle`
keep their bodies unchanged. `follow` now publishes a new engine's initial status; it adds
no cancellation write, await or delivery path. The model actions and bounds are unchanged.

Opt-in dictation cleanup (#465) adds `Engine::clean`, the same cancellation-first `bounded` shape
as `Engine::write`. A submit is cleaned before its confirmation is shown (`Prepare`, then
`CleanupReturns`, then the ending). A paste is cleaned after recognizer release, alongside the ending cue; one `cleaning` stage
stands for both orders, and it is never on together with `writing`. `CleanupReturns` is its own
await: a cancel there yields a cancelled result, so the runner admits nothing. A cleanup that
finishes or falls back returns to the capture, and delivery still meets `FinishEmpty`. The 3 s
bound, including the endpoint becoming ready, is not a cancellation step.

A hold's start cue no longer mutes the microphone: `Engine::begin_hold` leaves the gate open, and
`Engine::start` passes `Mic::Open` to the same wake cue future for a hold (`Mic::Muted` for a wake
word and every other cue), and reopens the gate after the cue only when it was muted. The select in
`Engine::start` is otherwise unchanged: frames are still read only after the cue, from the queue that
kept them, and cancellation still wins. No await, queue step, cancellation write or delivery path is
added, so model actions are unchanged. The replay's `ImmediateCues` takes the new argument.

Accepted ending cues (#574) run in an engine-owned local task while `end_with` awaits
recognizer release under a cancellation-first select. `CueReturns` now changes only
feedback state; `CloseReturns` advances without waiting for it, cancelling the outcome
when a stop was observed before release. The runner's final drain still fences delivery.
A stop after admission may cut the cue short but cannot retract a paste. Cancelled and
error endings retain their joined cue/release path, abstracted as non-accepted outcomes.
The CPU replay runs its capture within a `LocalSet`, as the desktop runner does.

Before returning the next trigger, `Engine::listen` signals cancellation of the
previous ending cue and drains its task. The next `Engine::capture` consumes
that watch version at entry, as before; a hold resumes input after the old
cue has stopped. This await belongs to listening between captures, outside
this single-capture model. It adds no cancellation or delivery boundary to
the mapped capture, so the actions and bounds remain unchanged. Cue-player
construction also warms the paused output in a blocking task; it neither
reads capture controls nor admits delivery.

Interrupted cues retain their first-sample timing for feedback metrics. Reading
that timing neither awaits nor changes capture state. The playback future is
still dropped before input is restored, inside the same ending-cue task; no
model action, delivery guard or bound changes. The replay's immediate player
returns no timing because it produces no audio.

Hold-key recovery (#566) adds `Control::HoldKeyWorks`, which `Requests::take` answers false, like
`Overlay`: it never sets `ended` and neither admits nor blocks delivery. The runner now hands its
pending hold notice into `Requests` before a capture's drains and takes it back after, so a
recovery queued during the capture clears it; that notice is shown only after settling and is not a
delivery path. `drive`, `Runner::capture` and `Settling::settle` are unchanged, so the model actions
are unchanged.

When a finished clip is the only input (#604), `Runner::step` closes the source, restores the
microphone failure and proceeds to the existing wait in the same iteration. This path runs between
captures, outside the single-capture model. `Requests::take`, `Requests::read_queued`, `drive`,
`Runner::capture` and `Settling::settle` keep the same cancellation writes, delivery paths and await
boundaries, so the model actions are unchanged.

The word list on every upload (#624) only adds request data: `OpenAiSession` clones the list's hint
into its existing request task, and `Engine::ask_all` passes the list to `secondary::transcribe` under
the same `bounded` call. No await, queue step, cancellation write or delivery path is added, so the
model actions are unchanged.

The numbers-as-digits formatter (#588) rewrites text synchronously and adds no
await, control read, queue step or write to cancellation state; a task is never
formatted. A submit's pending text is formatted before the existing `Prepare`,
cleanup and ending pause, and delivery sends it as shown. Delivery formats a
paste and a write; it never formats a submit again. The model checks delivery
admission, not whether the formatted text is right.

The Parakeet ending advice (#450) changes only the text of `CaptureError::NoEnding`: `Engine::new`
reads once whether the live entry is Parakeet, and `idle_error` passes that to the error. The idle
steps in `Engine::drive` and `Engine::feed` still fail the capture with no new await, queue step or
delivery path, so the model actions are unchanged.

A hold that reaches the idle limit (#669) fails with `CaptureError::HeldSilence` instead of
`NoEnding`: `idle_error` takes `Live::is_hold()`, which reads `release`. The idle steps in
`Engine::drive` and `Engine::feed` still fail the capture with no new await, queue step or
delivery path, so the model actions are unchanged.

Keeping recognition running on a base-look change (#659) adds `look` to `retunes_only` in
`runner.rs` beside `themes`. `Requests::take`, `drive`, `Runner::capture`, and `Settling::settle`
are unchanged and `Apply` still has no cancellation effect, so the model actions are unchanged.

Showing Loading through a live recognizer rebuild (#617) shares `Publisher` via `Arc<Mutex<_>>`
between `EngineLink` and `Runner`, tracks rebuild sequence numbers in `Runner::apply`, and sets
`Mode::Starting` at `Runner::rebuild` entry. `Requests::take`, `Requests::read_queued`, `drive`,
`Runner::capture`, `Settling::settle`, and `Runner::apply_engine` keep the same cancellation
writes, await boundaries, and delivery admission fence, so the model actions are unchanged.

Publishing a queued rebuild to the UI and `state` (#677) makes `Publisher::mutate` also update a
separate `rebuilding` watch. No mapped function changed, so the model actions are unchanged.

Cancelling engine builds on quit (#671) adds `Runner::build_interruptible` and `build_session` in
`runner.rs`: `Runner::start` and `Runner::rebuild` select the build against a quit watch that
`EngineLink::quit` sets before it sends `Control::Quit`, and drop the in-flight load. That runs
strictly between captures and leaves the control queue untouched; `Requests::take`,
`Requests::read_queued`, `drive`, `Runner::capture`, and `Settling::settle` are unchanged, so the model actions are unchanged.

Live-recognizer Submit preview confirmation (#675) attaches a `SubmitPreview` to
`EngineState::PendingEnding` for live Submit endings and gates `Step::Quiet` in `Engine::drive`
on `Presentation::Shown` (with a 1 s timeout or failure returning `Done::Failed`). Both new
branches sit below `self.cancel.changed()` in the biased select and can only wait or fail without
admitting delivery, and `Engine::on_quiet` rechecks `Presentation::Shown` before accepting;
`Requests::take`, `drive`, `Runner::capture`, `Settling::settle` and
`Delivery` keep the same cancellation writes and delivery fence, so the model actions
are unchanged.

A release wait the session reports (#449 repair): `RELEASE_LIMIT` is 250 ms again, and
`RecognizerSession::release_limit` gives 400 ms only to a session whose final re-hears the end of
the stretch (Parakeet's TDT decoder, carried from `SpeechModel::release_limit`); `Live::tail`
returns `at + self.session.release_limit()` for a recognizer that does not buffer audio. The tail deadline is not a modeled action, await
boundary or delivery guard, and a control queued before the final empty receive still prevents
admission, so the model actions are unchanged.

Finishing a hold whose recognizer is behind (#678): after the release wait, `Step::Tail` in
`Engine::drive` keeps a hold waiting for its final when `RecognizerSession::behind` says audio
from before the release is unanswered, and `Live::tail` then bounds the wait at `FINISH_LIMIT`,
15 s, before the existing non-accepted or accepted end. This is one more awaited poll in the same
cancellation-first select, below `self.cancel.changed()`, so a control seen there ends the capture
with no accepted result, exactly as a cancel before the ending does; `Accept` and
`ActiveCancelled` still abstract the capture's work before the ending, and a control queued before
the final empty receive still prevents admission. Suspending the microphone watchdog during that
wait and the on-device session's backlog count in `local.rs` are neither a cancellation write nor a
delivery path. The model actions are unchanged.

Finishing a lagging hold with all its audio (#678 repair): `Engine::on_release` and the
pre-release start call `RecognizerSession::hold_released`, which the on-device `Backlog` uses to
record how many frames were sent before the release; its `behind` is then true only while one of
those has no result, so the 800 ms flush that triggers the final is not owed one and a session
with nothing left to hear never waits. A `RecognizerEvent::Final` in `Release::Behind` returns
without ending the hold while `RecognizerSession::behind` still says so, so a final for one
stretch of a longer hold cannot paste a cut-off sentence; the 15 s bound and the warning are
unchanged. `Live::waiting` now shows `EngineState::Finishing` only for `Release::Behind`, so the
ordinary release shows no Finishing flash; that overlay choice is display state, read while the
same tail select runs. These are synchronous session reads and a display state, with no new
await, control read, cancellation write or delivery path: a control seen during the wait still
ends the capture before admission, through the same cancellation-first select, so the model
actions and bounds are unchanged.

Finishing a hold until its stream answers the end of its audio (#678 repair 2):
`Engine::on_release` and the pre-release start call `RecognizerSession::input_ended` after the
release flush. For the on-device session that queues an `Order::End` after the flush frames; the
worker answers with `SpeechStream::end_input`'s text and `RecognizerEvent::Ended`, and
`LocalSession::next_event` records the answer. `Backlog::behind` still counts frames sent before
the release, and only for a stream whose `holds_text_for_end` is true (the whole-stretch
`Revising` layout and the buffered encoder, which otherwise paste a partial) the end answer.
`Engine::on_event` ends the hold on `Ended`, or on a `Final` once `behind` clears, through the
same tail select. These are
synchronous session reads, one queued worker order and a display state: a control seen during the
wait still ends the capture before admission, and no new await, cancellation write or delivery
path is added, so the model actions and bounds are unchanged.

Stopping an on-device recognition that fell 3 s behind the microphone (#455) makes
`LocalSession::send_frame` return `RecognizerError::Behind`, which `Engine::feed` turns into the
same `Stop::Failed` a failed frame send already produced, under the same cancellation-biased
select. The session drops its queued frames and the capture delivers nothing; metrics record
`cant_keep_up` and the lag when the worker ends. The owned `headline` in `UserError`, `Finished`
and `Status` is display text only. No await, queue step or write to cancellation state is added,
so the model actions and bounds are unchanged.

The lighter-model offer (#705) reads a failed capture's `RecognizerError::Behind` after
`Settling::settle` has decided the outcome and attaches a display-only offer to the failure
status, or appends a hint to the notice when the active model has no lighter catalog model.
The new `Control::DismissError` and `Control::OfferFailed` return false from `Requests::take`,
like `Overlay`, so they neither set nor clear `ended`; the tray switch and the Settings save
run on their own tasks and end no capture. No await, queue step or write to cancellation
state is added, so the model actions and bounds are unchanged.

For the revising VAD (#635), `LocalRecognizer::connect` hands the loaded model to the
worker, which builds the stream before reading any frames. The model layout supplies
`holds_text_for_end` when the session is created. Connect still awaits the same load
and reports a spawn failure the same way. Worker initialization adds no await, ending
control, or path to delivery, so `Loaded` and `LoadFailed` keep their meaning.

`Engine::begin_capture` copies six listening-ring frames on immediate Hold, Toggle and Start
presses. The copy is synchronous and leaves the cancellation and delivery boundaries as modeled.

The two checked invariants have these exact meanings:

- `NoDeliveryAfterStop`: a control ending this capture before the final empty
  receive prevents admission to delivery.
- `AcceptedOnlyAfterLoad`: a capture cannot enter its cleanup, accepted ending,
  preview, confirmation or writing stage while its recognizer is still loading.

All paths below are repository-relative. [source.json](source.json) records
whole-file hashes so a changed implementation cannot silently reuse this model.
Matching hashes establish synchronization only, not correctness of the model.

| Code | Model actions and boundary |
| --- | --- |
| `crates/thalvi-app/src/runner.rs`: `Control`, `Requests::take`, `Requests::read_queued` | `Send`, `DrainOne`, `NextOff`, `Ends`; one channel send or one receive plus runner-local state update. Every receive and drain accumulates ending decisions with OR into `Requests::ended`. `Apply` has no cancellation effect. |
| Same file: `drive` | `PreEmpty`, `Receive`, `FinishEmpty`; pre-start drain, cancellation callback while capture is Pending, and completion drain. Biased polling starts the capture before a later control branch can run. `ended` is never reset inside the call, so a control consumed by `Receive` still counts at `FinishEmpty`. |
| Same file: `Runner::capture`, `Settling::settle` | `FinishEmpty` admits an Accepted result only if `ended` is clear. This is delivery admission at the last empty receive, not an atomic physical host effect. An ended capture skips `Delivery::finish` and is kept as cancelled. |
| `crates/thalvi-desktop/src/engine.rs`: `EngineHandle::cancel`, `Engine::capture`, `Engine::drive`, `Engine::on_event`, `Engine::on_frame`, `Engine::on_quiet` | `cancelPending` represents the watch version change. Capture entry consumes the old version. `Accept` and `ActiveCancelled` abstract capture work and pauses for routes other than Submit. The upload final leaves the pending review inside the cancel-first capture loop. |
| Same file: `Engine::conclude`, `Engine::end_cue`, `Engine::end_with` | `CueReturns`, `CloseReturns`; an accepted cue runs independently and changes feedback state only. Recognizer release polls cancellation first and advances without waiting for the cue. Non-accepted endings still join cue and release and never admit delivery. |
| Same file: `Engine::start`, `download_started`; `recognizer.rs`: `Recognizer::loading`; `local.rs`: `LocalRecognizer::connect`, `loading` | `starting`, `Loaded`, `LoadFailed`; the wait for an on-device model is unbounded and polls cancellation first. `Accept` is enabled only after `Loaded`. A download or load failure is `LoadFailed`, a failed capture that delivers nothing. Frames read during that wait, including after a hold is released, are not a delivery or cancellation step. |
| Same file: `Engine::start`, `Engine::drive`, `Engine::on_release`, `Engine::prepare_submit`, `Engine::drain_interrupted`, `Engine::end_input` | `AudioFault` leaves the live ending path, including any Submit preview or pause. `FaultConnected` waits under the startup deadline. `FaultAudioSent` and `FaultInputEnded` represent distinct cancellation-first waits; repeated frame sends stutter in the former. An already released capture starts in the final wait. `FaultReturns` keeps an interruption as failed or cancelled. The final timeout and behind ceiling are abstracted as ways that the wait can complete. |
| Same file: `Engine::write`, `Engine::clean`, `Engine::prepare_submit`, `bounded` | `writing`, `cleaning`, `Prepare`, `WritingReturns`, `CleanupReturns`. Awaited stages poll cancellation first. Cleanup is opt-in for Paste and Submit. Submit cleanup finishes before the preview. Paste cleanup follows acceptance. |
| Same file: `Engine::arm_pending`, `Engine::on_preview`, `Engine::on_quiet` and `engine/submit_preview.rs`: `SubmitPreview::shown`, `SubmitPreview::failed` | `ShowSubmit` publishes the confirmation. `PreviewReturns` waits for the full text to be shown and `ConfirmReturns` waits for the quiet pause before acceptance. A failed preview ends the capture. Local speech extends the modeled wait without admitting delivery. |
| `crates/thalvi-desktop/src/recognizer.rs`: `RecognizerSession`; `crates/thalvi-desktop/src/realtime.rs`: `RealtimeSession::close`; `crates/thalvi-desktop/src/openai_live.rs`: `OpenAiSession::cancel`, `OpenAiSession::close` | `CloseReturns` may occur before or after the independent accepted cue. Network close is awaited under a timeout, so it can remain Pending; `OpenAiSession::close` aborts its upload task and returns at once. |
| `crates/thalvi-desktop/src/delivery.rs`: `Delivery::finish`, `paste_in`, `call` | `delivered` abstracts admission to a valid configured host action. Actual host execution is outside the proof; once admitted it can run via `spawn_blocking`. Other changes to this file are not covered by the model. |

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

A faithful run here explores 63,688 distinct states (215,111 generated) with no
error; a warm full check takes about 2 s, and the self-test about 5 s. The extra
states are the submit's cleanup, preview and confirmation stages. Each TLC invocation has a 120 s limit and 512 MB heap limit.
State counts are receipts for this model, not acceptance criteria for a changed model.

A passing run deletes its `/var/tmp/thalvi-formal-...` folder. A counterexample, a
run blocked once the folder exists (not source drift), and `--self-test` keep it and print `EVIDENCE=/var/tmp/thalvi-formal-...`
(TLC output, trace, copied model/config and generated states). Exit 0 prints `PASS`;
exit 1 prints `COUNTEREXAMPLE` and `FAIL`; exit 2 prints `BLOCKED` for source
drift, a tool error, or timeout. The current faithful result is exit 0.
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
| `accept-before-load` | `Engine::start` permits an accepted ending before connect completes | `AcceptedOnlyAfterLoad` |

The last control edits a copy of the model and requires an exact match;
no working-tree source is changed. `SELF-TEST PASS` means the faithful model
passed and all three controls broke exactly their named invariant. It is not
physical desktop verification. The production config remains `Scenario = "all"`,
all mutation constants FALSE, `MaxControls = 3`.

For a deterministic CPU replay against the real engine and delivery, plus
byte-for-byte extracted `Control`, `Requests`, and `drive` from the current
runner:

```sh
.agents/skills/formal-capture-cancel/scripts/repro.py
```

This copies tracked Rust sources to a new `/var/tmp/thalvi-cancel-repro-...`
directory, runs the workspace's pinned Rust toolchain and locked Cargo
dependencies offline, and builds only the desktop library test in a dedicated
user-cache target directory. It needs cached Cargo dependencies and native
build prerequisites listed in `.github/scripts/gates`. It uses immediate fake cues, an event-gated
fake recognizer close and a recording host; no audio, native host, model, or
service is used. The runner's `Control`, `Settling`, `while_delivering`,
`Requests` and `drive` are extracted byte for byte, so the replay settles the
real engine's outcome through the real admission code.
A finding prints `FINDING` and exits 1; a resolved replay exits 0; a compile,
setup, or 300 s timeout failure exits 2. Raw evidence stays outside Git.
Before the fix the replay failed with `CANCEL_REACHED_DELIVERY`, Accepted
output and `delivered=true`. Now it observes a cancelled outcome carrying the
dictated text with `ended=true`, no host call, and one cancelled history entry
and draft carrying the text.
The second replay gates the same shutdown without Cancel, presses and releases
the hold key while close is pending, and checks one refusal and successful delivery.
The settings replay extracts `Runner::apply_engine` and `refuse_unheard` byte for byte,
gates a fake rebuild, and checks one refusal for a tap or held press just before
Apply or during the rebuild, through both
success and failure. It also replays identical and retune-only Apply handoffs with the real engine,
accepting a held press or reporting a completed tap. It checks engine retune/rebuild handoffs, not the outer `Runner::apply` microphone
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
  state "dictation cleanup before Enter" as s1
  state "ending cue plays, recognizer releases" as s2
  state "ending interrupted audio input" as s3
  state "explicit write request" as s4
  state "listening [a stop was seen]" as s5
  state "microphone failed, waiting for the recognizer" as s6
  state "nothing goes out" as s7
  state "reading controls queued before the capture" as s8
  state "recognizer connecting or loading" as s9
  state "sending queued microphone audio" as s10
  state "settling [a stop was seen]" as s11
  state "showing the text for approval" as s12
  state "text goes out" as s13
  state "waiting for the full text on screen" as s14
  state "waiting for the last words" as s15
  [*] --> s8
  s1 --> listening: cleanup returns
  s1 --> s11: cleanup returns
  s1 --> s10: the microphone failed
  s1 --> s15: the microphone failed
  s2 --> s4: recognizer released
  s2 --> settling: recognizer released
  s2 --> s11: recognizer released
  s3 --> s15: finishes recognizer input
  s3 --> settling: recovery finishes
  s3 --> s11: recovery finishes
  s4 --> settling: write request returns
  s4 --> s11: write request returns
  listening --> s1: Enter ending needs cleanup
  listening --> s14: full text is ready to preview
  listening --> s5: reads a control
  listening --> s10: the microphone failed
  listening --> s15: the microphone failed
  listening --> s2: user ends the dictation
  s5 --> s11: capture cancelled
  s6 --> s10: recognizer is ready
  s6 --> settling: recovery finishes
  s6 --> s11: recovery finishes
  s8 --> listening: no controls left
  s8 --> s7: no controls left
  s8 --> s9: no controls left
  s9 --> s11: capture cancelled
  s9 --> settling: load fails
  s9 --> listening: model ready
  s9 --> s6: the microphone failed
  s10 --> s3: queued audio reached the recognizer
  s10 --> settling: recovery finishes
  s10 --> s11: recovery finishes
  settling --> s7: no controls left
  settling --> s13: no controls left
  settling --> s11: reads a queued control
  s11 --> s7: no controls left
  s12 --> s2: confirmation ends
  s12 --> settling: confirmation ends
  s12 --> s11: confirmation ends
  s12 --> s10: the microphone failed
  s12 --> s15: the microphone failed
  s14 --> settling: preview is shown or unavailable
  s14 --> s11: preview is shown or unavailable
  s14 --> s12: preview is shown or unavailable
  s14 --> s10: the microphone failed
  s14 --> s15: the microphone failed
  s15 --> settling: recovery finishes
  s15 --> s11: recovery finishes
```

## Read a result

A pass holds only for the bounds and assumptions below. For a failure, open
the printed `tlc.txt`; replay each named action against the mapped function.
An impossible step is a modeling error: correct it from the code and explain
what was wrong. If every step is possible, report the bug and its harm.

Shortest trace of the fixed bug, kept to read the model:

1. `runner.rs::drive` finishes its empty pre-start drain (`PreEmpty`).
2. `EngineLink::send` queues Cancel (`Send`); capture polling can win before the runner receives it.
3. `engine.rs::conclude` reaches Accepted and starts `end_with` (`Accept`).
4. `engine.rs::end_cue` finishes successfully while recognizer close remains Pending (`CueReturns`).
5. `runner.rs::drive` receives Cancel, `Requests::take` returns true, and `EngineHandle::cancel` changes the watch version (`Receive`).
6. `realtime.rs::RealtimeSession::close` completes or times out; `engine.rs::end_with` returns Accepted without waiting for the cue (`CloseReturns`).
7. `runner.rs::drive` finds an empty completion queue because it consumed Cancel already; `Runner::capture` admits Accepted to `Delivery::finish` (`FinishEmpty`).

Cancel enqueued after step 4 reached the same bug; the CPU replay uses that
order. Step 7 now finds `ended` set by step 5 and admits nothing.

Live words in the text field (#777) gives `Bound` an optional draft handle that
`Delivery::bind` opens when the setting says `field`. `Runner::capture` hands the handle
to the publisher at bind and drops it when the capture ends, and `Publisher::status_sink`
sends each published capture's words to it; these are synchronous runner-local updates
with no control receive and no write to `Requests::ended`. In `Delivery::finish` a
cancelled capture still returns before any draft work, and `Delivery::paste_in` commits
through the draft or clears it only after admission, as host actions beside `deliver`, so
the draft adds no await, queue step or cancellation write before the final empty receive.
Model actions and bounds are unchanged.

The field-draft flash fix (#947) routes the overlay using the draft's
opening, showing or unavailable state. This adds no await or control read.
The host can commit only a showing draft after the existing delivery
admission. The model's actions and bounds stay the same.

The pending-ending field preview (#949) sends the pending text through the
same `FieldDraft::show` path as live words. It adds no await, control read,
or delivery admission. The model's actions and bounds stay the same.

When a field may have kept a nonempty preview (#950), the publisher shows words
in the overlay. Delivery can copy the result after clearing the draft, past the
runner's existing admission boundary. This adds no pre-admission await or
cancellation transition.

## When the covered code changes

1. Read the diff and commit messages since the sync commit for every covered
   file, following moved functions and new writes to cancellation or delivery
   state. Read the functions even if a hash change looks cosmetic.
2. Update actions from the code **before** running TLC. Preserve separate await
   boundaries and queue iterations. Do not model `end_with` as one indivisible
   operation. Do not assume that invoking the cancellation callback guarantees
   a cancelled outcome.
3. Change the property only if the product promise deliberately changed, with
   evidence from a decision, contract, test or commit. Preserve bounds; report
   any necessary reduction. Never tune the model to hide a counterexample.
4. Update each affected SHA-256 in `source.json` from the inspected working
   file (`sha256sum <path>`), and move `sync_commit` to the inspected commit
   only after confirming the model describes it. During an uncommitted change,
   keep the prior commit; the next maintenance pass reads from it. Do not write which commit a hash describes; `source.json` is that record. If the sync
   commit is missing from history (a rebase), read from the last commit that changed `source.json`.
   Hash updates are not a substitute for step 2.
5. Run the full check and negative controls. Replay any new counterexample;
   preserve a real failure. The known failure may be resolved only with code
   evidence and a faithful full-model pass, plus the real-code replay.

To prove the recipe in a throwaway worktree, change `Requests::take` in
`crates/thalvi-app/src/runner.rs` from `self.ended |= ends;` to
`self.ended = ends;`. The check must first report `SOURCE DRIFT`. Read that
diff, set `ForgetEarlierStop = TRUE` in the scratch config and refresh the
source hash; the full check must report `COUNTEREXAMPLE NoDeliveryAfterStop`.
The local `read_queued` accumulator still ORs its decisions; mutating only that
local accumulator no longer reproduces the fixed delivery bug. Remove the
scratch worktree and rerun the faithful check. Product files in the working
checkout must be unchanged.

## Scope

One capture, initially listening, exactly one recognizer, one logical FIFO producer (representing
channel send order), and zero to three controls from Cancel, pause, resume,
toggle, Apply, an update's restart request (never ending a capture: the engine answers busy) and Quit. Every combination of enabled and disabled writing,
dictation cleanup and submit is explored. Each queue send, each receive, and each modeled awaited
completion is a separate transition; repeated cleanup awaits are abstracted as stuttering; synchronous runner-local updates are
combined where no other actor reads them. The final empty receive is the
admission fence. Sends after that fence belong to the next flow and are not
covered; native delivery need not already have occurred at the fence.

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
