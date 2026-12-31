# Settings

The Settings window has nine pages in a sidebar or a narrow page picker.
A switch, drop-down or text field saves itself when changed and says
**Applied.** beside it. The saved value survives a restart.

Spec: none — the packaged smoke checks open Settings but do not change Wake sound and verify it after restart. The UI tests use a fake backend.

## Sub-features

- `settings-open` opens on first start, from the tray or `ctl show [page]`; closing it hides it.
- `settings-pages` lists **Listening & keys**, **Speech & spelling**, **Paste & actions**, **Providers**, **Writing & formatting**, **Spoken formatting**, **Overlay & sounds**, **History & privacy**, and **App updates** in that order. The narrow page picker keeps the same order.
- `settings-autosave` a change saves at once and shows **Applied.**, or **Applied. From the next dictation.** during a capture.
- `settings-persist` the saved value is in `desktop.json` (word list and replacements: `words.json` beside it, `X.words.json` for another `X.json`, `X.words` for any other name) and returns after a restart.
- `settings-sync-folder` two profiles with the same `stt.words_folder` get each other's words, replacements and deletions at a start and when Settings opens.
- `settings-keys` a start moves plain API keys from `desktop.json` to the keyring and says so; without a keyring they stay and **Providers** warns beside each.

## How to get to it (user POV)

- Tray **Settings…**; tray **Last dictation…** opens History & privacy.
- Starting Thalvi again while it runs opens the window.
- `thalvi-desktop show overlay` (any page: `listening`, `recognition`, `commands`, `providers`, `chat`, `formatting`, `overlay`, `history`, `app`).

## Driving it with the rig

Preconditions:

- Baseline from [README.md](README.md); a fresh config (Wake sound on).

- **Open a page.** `$H ctl $R show overlay`. Reply `{"ok":true,"took_effect":true}`; the screenshot shows the **Overlay & sounds** heading, with **Show the overlay** and **Show the draft** as the two rows in the Overlay group.
- **Reach a switch.** Focus Settings, then `$H sh $R wtype -k Tab` through Search settings, the sidebar (the page picker at 400 px), **Show the overlay**, **Show the draft**, and the **Appearance** group (Look and Theme in Plain). Confirm the focus ring on **Wake sound** before pressing Space.
- **Change it.** `$H sh $R wtype -k space`. The switch turns off and **Applied.** appears under it within a frame.
- **Read it back.** `$H ctl $R settings get` shows `settings.cues.wake: false`, and `$R/home/.config/thalvi/desktop.json` has `cues.wake: false`. Read only that key.
- **Restart.** `$H ctl $R quit` (log ends `Stopped.`), `$H app-stop $R`, then `app-start` the same binary **without** `--config`, which would overwrite the file. Wait for `ctl status` to leave `unavailable`/`loading`.
- **Proof.** `$H ctl $R show overlay`; the screenshot shows Wake sound off, and `settings get` still says `false`.

### Sync folder

Two config folders and one shared folder in the run's home; the profiles run one after another, each on its own `--config`.

- **Write on the first.** Start on profile one, `settings set` a word and `stt.words_folder`. Its `thalvi-words-<device>.json` appears in the shared folder.
- **Read on the second.** Start on profile two with the same folder. `settings get` shows the word, and `words.json` beside its config has it.
- **Read without a restart.** Copy profile one's file, edited by a second start of profile one, into place while profile two runs; `show recognition` brings the entry in, **Speech & spelling** shows it, and a deleted one is gone.
- **Unreachable.** Rename the shared folder and `show recognition`: the **Sync folder** row names it, and a dictation still pastes.
**API keys** (`settings-keys`) need `gnome-keyring-daemon` and `secret-tool` (package `libsecret-tools`) on the host, and a made-up key in the `--config` file. The run has its own bus and home, so your own keyring is not touched.

- **Start a keyring.** `$H sh $R bash -c 'printf rig | gnome-keyring-daemon --foreground --unlock --components=secrets' &`, before `app-start`.
- **Proof.** The **API keys moved** dialog; the entry in `desktop.json` has `"key": "keyring"` and no `api_key`; `$H sh $R secret-tool lookup service thalvi account ID >/dev/null` exits 0 (`writing` is the writing model's account).
- **Without one.** Stop that daemon and restart the app: **Providers** warns beside every key. A key saved now goes to the file, and the next start with a keyring moves it.

## Layout and timing

Window sizes 400×680, 780×680 and 1280×900, with `settings-boxes` (README,
Layout checks) and a real-window screenshot at 400×680.

| Screen (checked when it first appears) | Layout: elements checked | Wait: action → awaited element, normal, limit | Fallback signal |
|---|---|---|---|
| Overlay & sounds (Open a page) | `searchbox=Search settings`, `switch=Show the overlay`, `switch=Show the draft`, `radio=Gunmetal`, `radio=Neon`, `switch=Wake sound`, `switch=Error sound`. At 400 px check `combobox=Settings page` showing Overlay & sounds. At wider sizes check the Overlay & sounds heading. | `ctl show overlay` on a hidden window after a restart → the settled page (the last burst frame), 0.19 s, 0.75 s | the error bar (`role=alert`) at the window's foot; `Thalvi did not answer: timed out.` from `ctl` |
| Wake sound row after the change (Change it) | none beyond the page | `space` → switch flipped and **Applied.**, 0.18 s (first burst frame in each run), 0.75 s | a reason in the row's alert instead of **Applied.**, and the switch flips back |

Measured 2026-11-20 on the developer's PC (Radeon render node, 1920×1080 rig):
open 0.185, 0.129, 0.130 s; toggle visible in the first frame each time
(≤0.18 s, ≤0.05 s, ≤0.05 s). All three sizes pass.

## Gotchas

- The window opens by itself on a first start, so the first `show` is not a cold open; time opens after a restart.
- A drop-down or switch saves on change; a text field saves when it loses focus. Fields in a speech-entry editor are drafts until its **Save** (see [recognition.md](recognition.md)).
- **Writing model setup** on **Writing & formatting** opens **Providers** and focuses the writing address. With a local model selected, it focuses **Local or server** instead. Enter the endpoint address and model in either order. The first field's warning clears when both save.
- **Active speech server** on **Providers** switches to a saved server, and **Speech & spelling** shows the same choice.
- **Spoken formatting setup** on **Writing & formatting** opens **Spoken formatting** and focuses its line-break switch.
- **Opening phrase setup** on **Paste & actions** opens **Writing & formatting** and focuses the new phrase field.
- **Edit writing prompt** opens the saved prompt and its restore action. Searching for **Writing prompt** also reveals it.
- Hyprland tiles Settings beside other windows; float and resize it for a size check (desktop.md, Drive), and crop by the window's `at`/`size` from `hypr clients`.
- `ctl settings set` returns before the page re-renders; take the screenshot after the change appears.
