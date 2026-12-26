# App and settings

Looks, settings, history, recordings, controls, errors and login.

- **Four fixed looks for the desktop UI.** `look` is Plain (default), Gunmetal, Holo or Neon. Plain and Neon use `color_scheme` (system by default, light or dark) in Settings and the overlay. The overlay is 460 × 200 at the top of usable space. A saved `themes` key is refused.
  Why: plain is a neutral first impression; overrides were mostly colour knobs.
  Rejected: per-property overrides (#470), dropping the neon pill, y = 0, a size per look.
- **The overlay shows on the monitor under the pointer.** One kept surface per monitor; each show asks Hyprland for the focused monitor and draws at the top of its usable area at its scale, else on a surface Hyprland places.
  Why: the user looks where they point, and destroying a layer surface moves Hyprland's keyboard focus (#814). GNOME keeps the primary monitor: `XWayland` does not know the pointer outside X11 windows, and a Mutter-placed X11 window ignored it.
  Rejected: destroying and remaking the surface on each show, putting focus back after hiding, changing `float_switch_override_focus` at runtime, following the overlay while it shows, a GNOME Shell extension.
- **A bad setting starts at its default.** An unreadable value gets a calm dialog and a backup. Unknown top-level keys stay quiet and appear only in the tray's Copy details, and the next save leaves them out.
  Why: a bad value must leave the rest usable; a dialog about a retired key looked like a user error (#988).
  Rejected: keeping raw values in memory and restoring them on save (#761).
- **API keys live in the OS credential store.** Secret Service or Windows Credential Manager, service `thalvi`, account = entry id or `writing`; the file says `"key": "keyring"`. A key leaves the file only after the store read it back. A start moves plaintext keys, before any backup is made; one failure moves none and says why.
  Without a store, keys stay in the file as `api_key` with a warning in Settings until a start finds a store.
  Why: backups and agents read the file. Rejected: an encrypted file, refusing keys without a store, moving keys on other saves (unlock prompts), rewriting old backups.
- **Opt-in recordings.** Metrics, dictation text and mic audio (with ~2 s before each wake) are each
  written locally by settings switches, applied between captures. Why: to judge changes on real use. Off by default: personal data.
- **Dictation history is on by default.** `history` keeps the text, time, target and outcome of the last 200
  captures (1 to 1000) in one file in the per-user data directory; switching it off stops writes and deletes nothing.
  Why: the user can recover what they dictated; the text stays on the computer. Rejected: opt-in, deleting entries when switched off.
- **The last dictation is an in-memory draft.** Settings → History & privacy holds the latest capture, even a failed or cancelled one, to
  edit and Copy; a newer capture waits while the draft is edited. Why: fix a dictation without dictating it again;
  Windows refuses to bring the bound window to the front from Settings.
  Rejected: persisting drafts, replacing edits, Paste from Settings (a key pastes into the window in front), a self-retrying partial delivery.
- **Desktop recordings by wake.** `recordings/` holds only recordings: `metrics.jsonl` and a
  `<date>/<time>/` folder per wake (`wake.wav`, `speech.wav`, `text.txt`). Wake metrics: near misses
  and quiet refusals, empty captures and a summary each minute.
  Why: one dictation in one place. Rejected: day files linked by timestamp, a line per frame.
- **Resident controls and private request socket.** Commands reach the running app over a request/reply
  socket in the private runtime folder (a user-only pipe on Windows): one bounded JSON line each way. An agent can feed a WAV file for the microphone and set the app up (models, servers, word list, quit). Why: controls must not start a microphone; agents and tests need answers without computer use.
  Rejected: single-instance relaunch, a keyboard listener, TCP, transcript-bearing replies.
- **Packaged desktop with an OS-held login entry.** AppImage on Linux, per-user NSIS on Windows, from `desktop-vX.Y.Z` tags matching the Cargo version (`-dev.N` for dev builds); login startup is the user's OS entry (`--login`; Windows uses `auto-launch` in current-user mode and removes its own old machine-wide entry when elevated), and the config keeps the preference (`start_at_login`, written by the switch alone) so a start restores a removed entry. Hyprland runs XDG autostart only once `xdg-desktop-autostart.target` is up (uwsm), so the row offers `exec-once`. The AppImage's menu entry is its own; without a terminal, a startup failure shows a GTK or `MessageBoxW` box.
  Updates (#137): `tauri-plugin-updater` follows `update_channel` (Stable or Development; signed, never older); a download installs once the engine thread finds Thalvi idle; one-shot `update.json` keeps pause across the restart. Test builds (`THALVI_BUILD=pr:N:sha7`, #1022) never self-update or rewrite the menu/login entry; App page, tray, `copy-error` name it.
  Why: Tauri's plugin writes Windows' machine `Run` key; the switch reads the OS back; the NSIS hook cannot tell upgrade from uninstall.
  Rejected: deb, MSI, a hand-written login `.desktop` and `Run` key writer, restoring over an entry the user turned off in Windows, idle read from a status snapshot.
- **Microphone changes apply like every setting.** The new device opens beside the open one and replaces it once it works, or after the running capture; one that can't open leaves the old one running and the audio status says why. Why: a choice needs no pause, and a failure leaves a microphone. Rejected: pausing first, closing the old device first.
- **Learn only the cleaned-up pasted span, behind an opt-in switch.** With **Learn from my corrections** on, a paste into a readable field is watched for five minutes; only the text between the anchors around the paste is kept, in History if enabled and in the draft. Corrected names are suggested and join the word list only on **Add**.
  Where the paste touched a field edge, text added beyond it is not a correction while the pasted part stays byte-equal after trimming. Why: nothing outside that span is remembered, and field text never reaches metrics, logs or recordings.
  Windows keeps the UI Automation element focused for the whole watch. Hyprland uses AT-SPI `object:text-changed` events; Chromium and Electron on Hyprland need `ACCESSIBILITY_ENABLED=1` and `--force-renderer-accessibility`.
  Rejected: recording whole fields, keeping text typed outside the paste, adding words without a click, reading fields on GNOME until it exposes them.
- **Live words show only in the overlay.** Pasting starts when the capture ends.
  Why: Electron kept the preview as text on blur (#950), and Wayland could not find the original field again (#961).
  Rejected: a text-field preview through `zwp_input_method_v2`.
- **Errors stay in the tray and Settings, not on the overlay.** Each says what failed, why and which setting to fix; its short headline shows on the
  overlay for 5 s, and again when it refuses a hold key press. Copy (settings, tray, `copy-error`) puts a report (causes, version, system, no secrets)
  on the clipboard. Why: on Hyprland the overlay takes no clicks, so a headline that stayed could not be closed. Rejected: errors staying on the overlay, a focusable overlay, a duration per error, the WebView clipboard.
- **Windows announces through UI Automation notifications.** A zero-size, shown, non-activating window that answers `WM_GETOBJECT` raises each announcement, only while `UiaClientsAreListening`.
  Why: UI Automation drops notifications from a hidden window, and .NET's client hears them only from a window that hands out its provider.
  Rejected: AccessKit on Windows, the overlay's window (hidden between captures and with `overlay.show` off).
