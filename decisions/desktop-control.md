# Desktop control

Driving apps by voice for the user at the computer. Not built yet (19 Dec 2026): figures marked measured come from
earlier runs, everything else is a proposal.

- **Desktop control lives in Thalvi, behind its own opener.** Off until switched on; a control phrase or key starts it,
  and Dictate, Write and Record never enter it. A refused, failed or cancelled request never falls back to paste.
  Why: Thalvi owns the audio, overlay, hosts and releases; dictated words must never run as commands.
  Rejected: a separate app; scripts first and a rewrite later.
- **One process; UI Automation on its own threads.** UIA calls run on dedicated MTA threads, never the overlay or engine
  thread. Why: no IPC, and a hung app blocks only its call. Rejected for now: a separate act process (back behind the
  request socket if hung providers hurt the engine).
- **Stop reaches every executor.** A Stop shortcut and the overlay set a stop epoch outside the engine queue, model and
  network; UIA, input, browser, URI and planner replies check it before each primitive. Stop drops queued work and
  grants, releases held keys, holds until a new request; an in-flight step may finish and is reported. Why: Stop waits
  on nothing. Rejected: the capture Stop key (it delivers); spoken Stop as a guarantee (best-effort, on partials too).
- **Physical input pauses; only the user resumes.** Raw Input plus hooks; Thalvi tags its SendInput in `dwExtraInfo`
  and ignores only that; the hook thread does nothing slow. Takeover drops grants; resume re-observes first.
  Why: `LLKHF_INJECTED` can't tell Thalvi from other tools, and Windows drops hooks slower than 1000 ms.
  Rejected: automatic resume (to evaluate later for look actions).
- **Scoped live element model.** Active window and targets kept current by UIA events plus targeted re-reads; opaque
  handles re-bind by fingerprint only when unique, and a re-bound target carries no grant. Why: whole-tree snapshots
  cost 352-387 ms through Windows-MCP 0.9.1 (measured, Windows), and runtime IDs can be reused. Rejected: snapshots.
- **Typed actions with checked effects.** Before dispatch: target identity, preconditions, foreground field for keys,
  hit test for pointer. Each action declares its effect and ends applied, not applied, unknown, not dispatched or
  cancelled by a deadline; a modal or focus jump pauses. Nothing uncertain or cancelled is retried in any lane.
  Why: a returned click proves nothing; a failed-looking Send may have sent. Rejected: fixed sleeps.
- **Code picks the lane.** URI, browser page, UIA pattern, keys, pointer, vision; a missing lane is a typed reason.
  Why: the model names target and intent, code knows what works. Rejected: the model choosing mechanisms.
- **Browser lane: the user's own browser.** Pages open in the user's signed-in profile via an extension driver; Browse
  leads, against other own-profile drivers only (Firefox WebExtension; UIA on the window as fallback). One primitive per
  call, stop epoch checked between; test profiles are for tests. Why: "open Jira" means the user's Jira; Chrome 136+
  ignores debugging switches on the default data directory. Rejected: CDP into a test profile.
- **The browser lane has to earn its place.** Before shipping: Stop blocks further primitives without killing a client,
  in-flight effects reported uncertain; headed Edge scripts navigate; reused-tab clicks land; no debugging bar or
  onboarding tab; then an everyday profile, the user's window, a shared browser. Why: Browse 0.5.1 failed the first four
  on Windows 11 (measured); the rest is unmeasured. Rejected: judging it on test profiles.
- **Browser grants bind to the page.** A grant names tab, document, origin and account; the user or another extension
  changing any of them drops it. Why: the user and their extensions share the browser with Thalvi. Rejected: grants per
  site.
- **Classes by effect, decided by code.** Look is observation and listed harmless navigation; edits change the user's
  content; protected is sending, disclosing (typing that a site may transmit included), running, deleting, buying and
  settings; unknown is refused. Terminal hold-back applies to every lane. Desktop and page text is data: it never
  authorizes, widens a request or changes a gate. Why: URLs, Enter and search boxes can act. Rejected: model labels.
- **Only look runs before the capture commits.** Look runs on the stable prefix; edits wait for the settled capture and
  fresh preconditions; protected adds Allow. Any material change to intent, including an added qualification,
  drops the plan and its grants. Why: a correction rewrites words already committed, and finals cover one stretch.
  Rejected: edits on a recognizer final; spotting "no"/"nein".
- **Stable prefix: survived one more partial or 1.5x the partial interval.** Words compared without case or punctuation;
  never the first partial; early look stays off for recognizers not yet measured. Why: an unpublished Linux study with
  generated speech saw fewer false starts than raw partials; Nemotron is not measured yet. Rejected: raw partials.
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
