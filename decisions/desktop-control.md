# Desktop control

Driving apps by voice while the user is at the computer: what may run while they speak, how actions are chosen,
checked and stopped. Nothing here is built yet; figures marked measured come from runs before this file (19 Dec 2026),
everything else is a proposal.

- **Desktop control lives in Thalvi.** The engine gains an action loop next to dictation; same overlay, wake words,
  recognizer, hosts, packaging and updater. Off until the user turns it on in Settings.
  Why: Thalvi already owns everything around the action except the actions. Rejected: a separate app duplicating
  audio, overlay, hosts and releases; scripts first and a rewrite later.
- **One process; UI Automation on its own threads.** UIA calls run on dedicated non-window MTA threads in the Windows
  host, never on the overlay or engine thread. Why: Thalvi's no-IPC rule holds, and a hung app blocks only its call.
  Rejected (for now): a separate act process; it returns, behind the request-socket line protocol, if hung providers
  or COM faults hurt the engine.
- **Stop is a latch in the engine, checked before every input primitive.** Sources: overlay, Esc twice in 1 s, the stop
  key, the spoken stop phrase (matched on partials too: a final can drop a word the partials had). Physical input (Raw Input plus hooks) pauses; the user resumes explicitly.
  Why: Stop must work without the model or network, and the user outranks the agent. Rejected: cancelling through the
  model loop; automatic resume (kept as an evaluated setting for look-only work).
- **Scoped live element model with opaque handles.** The host keeps the active window and targets current from UIA
  events, with targeted re-reads; handles are backed by runtime IDs and re-bound by fingerprint only when unique.
  Why: whole-tree snapshots cost 352-387 ms each through Windows-MCP 0.9.1 (measured, Windows). Rejected: snapshot per
  action, a whole-desktop mirror.
- **Typed actions declare preconditions and expected effects.** An action ends verified-applied, verified-not-applied,
  outcome-unknown, not-dispatched or cancelled; nothing that may have acted is retried by another lane.
  Why: a click that returned proves nothing, and a failed-looking Send may have sent. Rejected: fixed sleeps.
- **Code picks the lane.** URI, browser page, UIA pattern, keys, pointer, vision, in that order; each host returns a
  typed reason when it lacks one. Why: the model names the target and intent, code knows what works.
  Rejected: the model choosing mechanisms.
- **A stable prefix is a word prefix that survived one more partial,** or stayed unchanged for 1.5x the recognizer's
  partial interval (0.5 s for Qwen live), compared without case or punctuation; never the first partial; tuned per
  recognizer. Why: the first actionable step committed a median 1.30 s before the recognizer final with 0 false
  triggers in 260-280 runs, against 5 on raw partials; 265 of 305 first partials began with a fragment (M4, Linux,
  generated speech, Qwen3-ASR live and Vosk). Rejected: raw partials, a 0.2-0.3 s quiet timer. Nemotron, Thalvi's
  local default, is not measured yet.
- **Commit classes by code, each tied to a named ending.** Look runs on the stable prefix; reversible edits wait for
  the recognizer's final; protected actions (send, delete, buy, settings, run) wait for Thalvi's capture ending plus
  Allow; unknown effects are refused. The model may raise a class, never lower it. Why: for wake-word tasks the
  capture ending comes 2.5 s of silence after speech, so look actions gain about 3 s; a correction can rewrite a
  committed word about 1.8 s later, so edits wait for the final. Rejected: final-only; edits on the stable prefix;
  speculative edits before compensation is proven.
- **Transcript revisions and plan generations are separate.** The generation bumps when a committed word the intent
  rests on changes, the recognizer's final included, which re-decodes the whole utterance. Why: corrections arrive as
  rewrites, not keywords: English finals kept the spoken "no" in 0 of 40 runs, and every early rule had already
  committed the retracted object in 70-80 of 80 runs (M4). Rejected: one counter per partial; spotting "no"/"nein".
- **One streamed plan per request on Chat Completions.** Fast local rules first; planning starts on a stable prefix;
  the plan streams and its first action can run before the reply ends. The local Qwen3 4B child is the candidate warm
  controller, a hosted endpoint the escalation. Why: one hosted step already costs p50 1.33 s (measured, Linux).
  Rejected: a step-per-click loop, OpenCode as host, MCP.
- **Approvals are grants bound to the exact action.** Recipient, full payload, target and expiry; re-checked right
  before dispatch; the grant records its source. Why: an earlier prototype compared 80-character summaries,
  so a change after the 80th character went unnoticed.
  Rejected: approving a rendered string.
- **Vardli integration through an executor seam.** Actions, gates and Stop need no keys and no model; a Vardli worker
  can hand in typed actions over the request socket's line protocol with Vardli-issued grants, and a Vardli Stop
  reaches the latch. Why: Vardli owns what acts while the user is away. Rejected: Thalvi as Vardli's front end.
- **Medium integrity, no UIAccess, no service.** Elevated windows and UAC go to the user with a plain reason, checked
  before dispatch. Why: per-user install; UIAccess needs a trusted signature and a Program Files install, and even then a
  standard user only reaches medium+; SendInput into a higher-integrity window fails silently (documented).
  Rejected: UIAccess, a service (session 0 saw no windows, no input desktop, no hotkey; measured, Windows 11 25H2, standard account).
- **No input desktop, no action.** Before dispatch the engine checks the session is on the console and the input
  desktop opens; a disconnected session, locked screen or minimized or disconnected RDP window refuses with a typed
  reason. Why: in a signed-in but disconnected session, apps made no window and SendInput reached nothing, without
  any error (measured, Windows 11 25H2, single run). Rejected: acting and relying on verification alone.
- **Thalvi marks its own input.** SendInput carries a per-process marker in `dwExtraInfo`; the takeover listener ignores
  only marked input and pauses on everything else, other tools' injections included. The hook thread does nothing
  slow. Why: `LLKHF_INJECTED` alone can't tell Thalvi from another tool, and Windows silently removes a hook that
  takes over 1000 ms. Rejected: ignoring all injected input.
