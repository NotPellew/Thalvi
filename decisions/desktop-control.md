# Desktop control

Driving apps by voice for the user at the computer. The Control key opens a command capture. Spotify playback runs on Windows. The other execution lanes below are proposals.

- **Desktop control lives in Thalvi, behind its own opener.** Off until switched on; only its toggle key starts it,
  and Dictate, Write and Record never enter it. A refused, failed or cancelled request never falls back to paste.
  Why: Thalvi owns the audio, overlay, hosts and releases; dictated words must never run as commands.
  Rejected: a separate app; scripts first and a rewrite later.
- **The Windows Control check is opt-in.** Run it from Thalvi against its own counter and save only step outcomes.
  Why: physical takeover needs a person, and an interrupted run must leave readable progress.
  Rejected: a separate executable with console-only results.
- **One process; UI Automation on its own threads.** UIA calls run on dedicated MTA threads, never the overlay or engine
  thread. Why: no IPC, and a hung app blocks only its call. Rejected for now: a separate act process (back behind the
  request socket if hung providers hurt the engine).
- **Stop reaches every executor.** The Control key after capture and the overlay set a stop epoch outside the engine queue, model and
  network; UIA, input, browser, URI and planner replies check it before each primitive. Stop drops queued work and
  grants, releases held keys, holds until a new request; an in-flight step may finish and is reported. Why: Stop waits
  on nothing. Rejected: the capture Stop key (it delivers); spoken Stop as a guarantee (best-effort, on partials too).
- **Physical input pauses; only the user resumes.** Raw Input detects takeover; takeover drops grants and resume
  re-observes first. Only outstanding echoes of Thalvi's own keys and clicks (tag and input match) are ignored; anything
  ambiguous is takeover. Why: any tool can set `dwExtraInfo`. Rejected: tag-only filtering; automatic resume.
- **One toggle, independent of listeners.** Press to start, again to settle, then to Stop until completion. Windows
  uses RegisterHotKey on its own thread, Hyprland a compositor bind. The overlay cancels directly. Why: hooks stall or
  vanish silently. Rejected: the keyboard hook, Raw Input or a separate Stop key.
- **Scoped element model, effects confirmed.** Patterns are cached for the active window; handles re-bind only by unique
  fingerprint, without grants. An effect counts on a matching event on the bound target or, between event and action
  deadline, one read of that target showing the declared value; else unknown. Why: warm Edge/Electron call to event
  13-24 ms p50 vs 1.5 s for the Windows-MCP Edge loop (measured, Win 11). Rejected: snapshots; bare runtime IDs.
- **Typed actions with checked effects.** Before dispatch: target identity, preconditions, foreground field for keys,
  hit test for pointer. Each action declares its effect and ends applied, not applied, unknown, not dispatched or
  cancelled by a deadline; a modal or focus jump pauses. Nothing uncertain or cancelled is retried in any lane.
  Why: a returned click proves nothing; a failed-looking Send may have sent. Rejected: fixed sleeps.
- **Code picks the lane.** URI, browser page, UIA pattern, keys, pointer, vision; a missing lane is a typed reason.
  Why: the model names target and intent, code knows what works. Rejected: the model choosing mechanisms.
- **Browser lane: the user's own browser.** Pages open in the user's signed-in profile via an extension driver, one
  primitive per call; Browse leads, against other own-profile drivers only (Firefox WebExtension; UIA on the window as
  fallback). Why: "open Jira" means the user's Jira; Chrome 136+ ignores remote-debugging switches on the default data
  directory. Rejected: CDP into a test profile.
- **Browser release requirements.** Stop blocks further primitives without killing a client, in-flight effects reported
  uncertain; headed Edge scripts navigate; Firefox BiDi reused-tab clicks land; no debugging bar or onboarding tab; then
  an everyday profile, the user's window, a shared browser. Why: Browse 0.5.1 failed the first four on Windows 11
  (measured); the rest is unmeasured. Rejected: judging it on test profiles.
- **Browser grants also bind tab, document, origin and account.** Any change revokes them. Why: the user and their
  extensions share the browser. Rejected: grants per site.
- **Classes by effect, decided by code.** Look is observation; edits (opening, searching, playing, requested changes,
  their words in the named service) run without Allow; protected adds Allow: messaging, posting, sharing, hard delete,
  buying, commands, auth/security/account settings, sending or uploading unrequested data. Unknown is refused; terminal
  hold-back applies in all lanes; screen text never widens or authorizes. Why: few prompts. Rejected: Allow per search.
- **Only look runs before the capture commits.** Look runs on the stable prefix; edits wait for the settled capture and
  fresh preconditions; protected adds Allow. Any material change to intent, including an added qualification,
  drops the plan and its grants. Why: a correction rewrites words already committed, and finals cover one stretch.
  Rejected: edits on a recognizer final; spotting "no"/"nein".
- **Stable prefix: one more agreeing partial or a quiet timer.** Timer: 1.5x the median partial interval (0.3 s Nemotron
  Streaming and Unified; 0.5 s Qwen3-ASR server, cancellable looks only); no case, punctuation or spacing, never the
  first partial, no early look on unmeasured recognizers. Why: Streaming's 101 early first actions led the endpoint by
  1.4 s median, none retracted (estimate; [bench](../crates/thalvi-bench/README.md)). Rejected: raw partials.
- **One streamed plan per request on Chat Completions.** Local rules, then the local model, then a hosted endpoint,
  which is a separate opt-in: no credentials, sensitive fields or unrelated windows sent; observations and screenshots
  stay out of history, recordings and metrics. Why: one hosted step waits about 1.3 s to its first chunk (measured,
  Linux). Rejected: a step-per-click loop, OpenCode, MCP.
- **Approval is a physical Allow once.** The card shows action, recipient, payload and attachments, with Deny as easy;
  the grant binds request, generation, stop epoch, target lifetime and expiry and is used once. No lane can operate
  Thalvi's own controls. Why: a model can be talked past its defences. Rejected: spoken yes; the Submit silence
  countdown, which stays for dictated Submit only.
- **No external executor yet.** Executor and gates need no model or keys, but nothing outside Thalvi can send actions
  or grants until Vardli integration is designed. Why: no speculative interfaces. Rejected: a Vardli seam now.
- **Active local console only, medium integrity.** Act only in an unlocked console session on its input desktop; refuse
  remote, disconnected or unclear sessions and elevated targets, checked before dispatch. Why: in a disconnected
  session SendInput reached nothing silently; UIAccess needs Program Files (measured and documented, Windows 11 25H2).
  Rejected: UIAccess, a service, RDP.
- **No live messaging yet.** Sending through chat apps waits until recipient binding and delivery checks are qualified.
  Why: a key acknowledgement is no delivery receipt. Rejected: sending on a verified-looking click.
- **Spotify.** Invoke the first eligible duplicate, with a score margin over other recordings. Confirm outside UI
  Automation by title, artist, advancing media position and local Spotify audio. A paused song must restart.
  Why: releases repeat songs, Play rebuilds the grid and Connect can play elsewhere.
  Rejected: treating duplicates as rivals, retrying Play or trusting a click or playing flag.
