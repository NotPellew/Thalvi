# App and settings

The running app: looks, settings, history and recordings, controls, errors and login.

- **Four fixed looks for the desktop UI.** `look` is plain (default), gunmetal, holo or neon. Each look is static Settings CSS plus one overlay palette; nothing about it can be overridden, and a saved `themes` key is refused. The overlay hangs from the top of the usable area, one 460 × 200 size, and plain and neon follow the system light or dark theme.
  Why: plain gives a neutral first impression that matches the desktop; the others stay, and per-property overrides were mostly colour knobs, not the customization the developer wanted.
  Rejected: per-property overrides (#470), dropping the neon pill, y = 0 (a bar covers it), a size per look.
- **The overlay shows on the monitor under the pointer.** One kept surface per monitor; each show asks Hyprland which monitor has focus and draws at the top of that monitor's usable area at its scale, with a failed query falling back to the surface with no output that Hyprland places itself.
  Why: the user looks where they point, and destroying a layer surface makes Hyprland move keyboard focus (#814). GNOME keeps the primary monitor: `XWayland` keeps the pointer where it last left an X11 window, and a Mutter-placed X11 window ignored the pointer (headless GNOME, two monitors, measured).
  Rejected: destroying and remaking the surface on each show, putting focus back after hiding, changing `float_switch_override_focus` at runtime, following the overlay while it shows (it would jump mid-sentence), a GNOME Shell extension (a second thing to install).
- **A bad setting starts at its default.** A top-level key in `desktop.json` that cannot be read is ignored at start, named in a dialog at start and the tray's Copy details with its reason and the copy of the original; the file is not rewritten until a save. Why: one bad value must not stop dictation or lose the other settings, and the next save must not destroy the original. Rejected: keeping raw values in memory and restoring them on save (#761's first version).
- **Opt-in recordings.** Metrics, dictation text and mic audio (with ~2 s before each wake) are each
  written locally by settings switches, applied between captures. Why: to judge changes and
  misrecognitions on real use. Off by default: they are personal data.
- **Dictation history is on by default.** `history` keeps the text, time, target and outcome of the last 200
  captures (1 to 1000) in one file in the per-user data directory; switching it off stops writes and deletes nothing.
  Why: the user can recover what they dictated, and text alone never leaves the computer. Rejected: opt-in like the
  recordings (audio and metrics stay off), deleting entries when it is switched off.
- **The last dictation is an in-memory draft.** Settings → History & recordings holds the latest capture, also when it failed or was cancelled, to
  edit and Copy; a newer capture waits while the draft is edited. Why: fix a dictation without dictating it again, with nothing
  stored beyond the history; Windows refuses to bring the bound window to the front from Settings, so Paste could not work there.
  Rejected: persisting drafts, replacing edits, Paste into the bound window, retrying a partial delivery by itself.
- **Desktop recordings by wake.** `recordings/` holds only recordings: `metrics.jsonl` and a
  `<date>/<time>/` folder per wake (`wake.wav`, `speech.wav`, `text.txt`). Wake metrics: near misses
  (score from 0.15), wakes refused as too quiet, wakes that deliver nothing, one summary a minute
  (scoring latency, seconds with sound and quiet, switches between them). Why: one dictation in one place;
  95% of old lines were per frame. Rejected: day files linked by timestamp, a line per frame
  or per sound/quiet switch.
- **Resident controls and private request socket.** Commands reach the running app over a request/reply
  socket in the private runtime folder (a user-only pipe on Windows): one JSON line each way, size-bounded,
  known commands only. An agent can feed a WAV file in place of the microphone and set the app up (models, speech servers, word list, quit). Why: controls must not start a microphone, an agent needs an answer, and testing and setup must not need computer use.
  Rejected: single-instance relaunch (no answer), a keyboard listener, TCP, transcript-bearing replies (they stay rejected).
- **Packaged desktop with an OS-held login entry.** AppImage on Linux, per-user NSIS on Windows, released from `desktop-vX.Y.Z` tags that match the Cargo version (development builds use `-dev.N` at build time, on the next patch after the matching stable tag); login startup is the OS entry (`tauri-plugin-autostart`, run with `--login`), and the config keeps the preference (`start_at_login`, written by the switch alone, not with the settings form) so each start restores an entry an upgrade removed. Hyprland runs no XDG autostart unless `xdg-desktop-autostart.target` is up (uwsm starts it), so otherwise the row shows an `exec-once` line to copy and no entry is written. The AppImage's app menu entry is Thalvi's own file (`show_in_menu`, same pattern); a startup failure shows a GTK or `MessageBoxW` box when stderr is no terminal (`gtk` is Tauri's own).
  Updates (#137): `tauri-plugin-updater` follows `update_channel` (Stable or Development; signed packages only, never an older version); a download installs only when the engine thread itself finds Thalvi idle, and a one-shot `update.json` keeps the paused state across the restart and tells the next start what came of it.
  Why: both formats suit the updater, the plugin is Tauri's own, the switch reads the OS back, and the NSIS uninstall hook cannot tell an upgrade from an uninstall.
  Rejected: deb and MSI as well, a hand-written login `.desktop` and `Run` key writer, restoring over a Thalvi entry the user turned off in Windows (read from `StartupApproved` with `windows-registry`), idle read from a status snapshot.
- **Microphone changes apply like every setting.** The new device opens beside the open one and replaces it once it works, or after the running
  capture; one that can't open leaves the old one running and the audio status says why. Why: choosing a device must not need a pause, and a
  failure must not leave the user without a microphone. Rejected: pausing first, closing the old device before opening the new one.
- **Learn only the cleaned-up pasted span, behind an opt-in switch.** With **Learn from my corrections** on, a paste into a readable field is watched for five minutes; only what lies between the anchors around the pasted text is kept, beside the dictation in History when it is on and in the in-memory draft. Names the user corrected are offered as suggestions and added to the word list only on **Add**.
  Where an anchor is empty because the paste touched a field edge, text added beyond the paste on that side is not a correction when the pasted part stays byte-equal after trimming both. Why: the fix belongs where the dictation is kept, nothing outside that span is remembered, and field text never reaches metrics, logs or recordings.
  Windows keeps the UI Automation element focused after the paste for the whole watch. Hyprland uses AT-SPI `object:text-changed` events because its desktop walk and AT-SPI pids cannot identify the field. Chromium and Electron on Hyprland need `ACCESSIBILITY_ENABLED=1` and `--force-renderer-accessibility`.
  Rejected: recording whole fields, keeping a rewrite or text typed outside the paste, adding words without the user's click, reading fields on GNOME until it exposes them.
- **Live words show in the overlay by default; the text field is a Settings choice.** `live_words` is `overlay` (the default, not written to `desktop.json`) or `field`; with `field`, the choice is resolved once per capture at bind, where the bound window is known, so a per-app lookup can sit there later (#934). On Hyprland the words then show in the focused field through the input method's preedit (`zwp_input_method_v2`) and the overlay does not repeat them; when a capture's field cannot take the words (no input-method protocol, another input method holds the seat, no text field focused, focus left the field), that capture falls back to the overlay and Settings shows the sticky reason under the choice. GNOME and Windows offer no such seat, so the "In the text field" radio is disabled there with the reason.
  Why: measured on a Hyprland 0.53.3 rig — an input method created while a field is focused activates within 20 ms, `set_preedit_string` + `commit` shows underlined preedit, `commit_string` inserts it, and a second input method gets `unavailable` at once; no GNOME or Windows equivalent was found. Overlay default keeps today's behaviour everywhere else.
  Rejected: a separate on/off switch for the overlay's draft words, committing into terminals, per-app overrides here (they belong to the per-capture resolution, #934).
- **Errors stay in the tray and Settings, not on the overlay.** Each says what failed, why and which setting to fix; its short headline shows on the
  overlay for 5 s, and again when it refuses a hold key press. Copy (settings, tray, `copy-error`) puts a report (causes, version, system, no secrets)
  on the clipboard through the host. Why: on Hyprland the overlay takes no clicks, so a headline that stayed covered the screen with no way
  to close it. Rejected: keeping errors on the overlay, a focusable overlay, a duration per error, the WebView clipboard.
- **Windows announces through UI Automation notifications.** A zero-size, shown, non-activating window that answers `WM_GETOBJECT` raises each announcement (Other, ImportantMostRecent), only while `UiaClientsAreListening`.
  Why: UI Automation drops notifications from a hidden window, and .NET's client hears them only from a window that hands out its provider.
  Rejected: AccessKit on Windows (a tree adapter and window hook for what one UIA call does), the overlay's window (hidden between captures and with `overlay.show` off).
