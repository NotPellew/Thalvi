# Delivery and actions

Getting the words into the window, and the actions a capture can run.

- **Pasting a WAV can upload it before Send, and that is accepted.** Paste by default; one warning beside the Paste recordings switch names the upload to the app's environment, including a remote T3 one. `audio.paste` off or an app in `audio.skip` (Hyprland class or Windows executable) only copies.
  Why: the upload goes to the user's own app or environment, not to other people, and Send stays the user's ([T3 uploads when attachments change](https://github.com/pingdotgg/t3code/blob/v0.1.16/apps/web/src/components/chat/ChatComposer.tsx#L1103-L1136)).
  Rejected: manual paste by default, T3 paste as a per-key action, a per-row warning.
- **Audio paste targets the window bound at hold start.** Any app but a known terminal. Recheck window, process and clipboard on release. Request Ctrl+V once, without refocusing or submitting. Copy only when the target is unknown or changed.
  Why: Thalvi cannot see if the app accepted the file. A terminal would get a temporary path as text. Rejected: T3 only, title matching, retrying uncertain input.

- **Delivery is a paste, held back from terminals.** Dictation and writing go on the clipboard and the bound window gets Ctrl+V (Ctrl+Shift+V in a known Linux terminal class); text may hold line breaks and tabs, no other control character. Opt-in exception on GNOME (`gnome_paste`): the clipboard is set and Ctrl+V goes through the RemoteDesktop portal (keycodes 29/47, Enter 28 after the 250 ms wait on submit) to the focused window, with no terminal hold-back since no window is read, and the portal session closes 15 s after the last paste. Unconfirmed text with a line break stays on the clipboard when the window is a terminal Thalvi pastes into: the Hyprland terminal classes, the Windows console and Windows Terminal. Submit pastes it after its confirmation shows the text. Hyprland sends the keys with `sendshortcut` and the keycode of V from the first layout (libxkbcommon). On Windows the dictation is marked out of clipboard history and cloud sync, and 500 ms after a paste's last key the clipboard gets back every format it held, unless something newer was copied or a format could not be copied; copy-only outcomes keep the dictation there.
  Why: a paste inserts line breaks without Enter, but a shell with bracketed paste off runs each pasted line, and recognized or written text arrives unread; GTK 3 ignores wtype's Ctrl keys, and `sendshortcut` keeps a key name's first keycode across layout changes; dictating must not cost the user what they copied, and Last dictation and History hold every dictation.
  Rejected: typing with Shift+Enter for line breaks, typing single lines and pasting multi-line text (two paths), wtype keys, holding back all multi-line text (breaks emails in every app), holding back tabs (they run nothing), trusting bracketed paste, leaving a pasted dictation on the clipboard for a wrong-window paste, deciding by the bytes whether a newer copy is the dictation.
- **Hyprland clipboard recovery is best effort.** Thalvi uses `ext-data-control-v1`, then `wlr-data-control-unstable-v1`, and falls back to `wl-copy` without recovery. The snapshot reads formats under a 1 s transfer deadline and a 32 MiB limit. Recovery skips a newer copy the compositor has reported, but loses one made in the milliseconds between that check and the replacement.
  Why: serving the snapshot takes a multi-format clipboard owner; retaining what fit keeps a large format from costing the user the rest; neither protocol can replace only if unchanged, and Windows has a similar window.
  Rejected: comparing the bytes to the dictation (misses a newer copy of the same text), waiting for a compositor-side conditional replace (dictations would keep replacing the clipboard for good).
- **A key pastes the last dictation again.** The `paste_last` action (Start mode and a key without a modifier only, no default key; agent `paste-last`) pastes the newest dictation, as Copy gives it, into the window in front through the dictation's paste path, without cleanup or a corrections watch; cancelled or blank ones say there is none, and a press is refused while capturing, delivering or paused.
  Why: a dictation that went to the wrong field is one click and one key from the right one; the paste goes out while the key is down, so a held modifier would join Ctrl+V.
  Rejected: releasing held modifiers before the paste, a mode of its own (Start already acts on the press alone), the edited draft over a newer dictation waiting behind it, reading History.
- **Check, then paste.** Delivery re-verifies the bound window just before pressing keys,
  which go to whatever window is focused, except Hyprland's paste keys, which are addressed to it. Why: Enter and Windows
  input cannot be addressed to one window, so a switch in those milliseconds can misdirect them.
  Rejected: per-desktop accessibility or input protocols (much code for a rare race).
- **Enter waits 250 ms.** On Hyprland, submit waits 250 ms between the paste and Enter.
  Why: Muse Code 1.4.14 read a faster Enter as a new line while the overlay said sent;
  0 of 15 sent at up to 100 ms, 15 of 15 from 150 ms.
  Rejected: two wtype calls, a delay per application.
- **A pull request reference is picked from the app's menu.** In an app with `references: t3-pull-request`, delivery pastes up to each `PR #<n>` (or `pull request #<n>`), waits up to 3 s for the menu to select exactly that pull request (UI Automation on Windows, AT-SPI on Hyprland), presses Tab, then pastes the rest. No match means no key, the number stays as text, a notice says so, and Enter is not pressed; GNOME, which cannot name the app, and an app whose menu cannot be read keep the text and say why. No field watch runs on a linked paste.
  Why: T3 Code attaches a pull request only when its menu entry is picked; Enter would send the message when no entry is selected. An app's menu name and entry format live on its `References` kind. Rejected: pasting T3's reference text (attaches nothing), pressing Tab without reading the menu, a model call to decide.
- **Scripted decisions, typed actions.** The demo matches configured phrases to
  browser and app actions; execution receives a typed action. Why: a later model
  can choose the same actions. Rejected for now: a plugin runtime and speculative
  interfaces. Model-chosen actions follow [desktop-control.md](desktop-control.md).
- **A clipboard recording is a file.** Offer a private WAV as a file URI on Hyprland or a file drop on Windows. Remove it after five minutes or on quit. Retry expired files at startup and on the next copy.
  Why: the receiving app needs a readable file when the user pastes. Rejected: copying a path as text, deleting the file on the first clipboard read, keeping recordings indefinitely, leaving a separate clipboard process offering a file after exit.
