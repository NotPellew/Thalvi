# Recognition

The **Speech & spelling** page lists every recognizer once, On this computer first, with
a radio for the one in use; when the chosen server cannot be reached, a capture
fails at once and says so in plain words with where to fix it.

Spec: none — the packaged checks cover successful recognition. The refused connection, server-reported stream error, provider editor and idle unload below remain manual.

## Sub-features

- `recognition-live` the **Recognizer** radio group picks the entry in use at once; **Next dictation:** states the choice and its status.
- `recognition-entries` one row per entry: On this computer rows first with a **Model for NAME** drop-down, then servers with when their text arrives.
- `recognition-model` a model picked on the On this computer row downloads first (**Getting MODEL ready: downloading N%. OLD stays in use until then.**, with **Cancel**), then is saved; **Your own model folder…** checks a folder the same way.
- `recognition-slow-warning` the model drop-down appends **likely too slow here** to each model that will likely not keep up on this computer, and the line under the row reads **Keeps up on this CPU** / **Keeps up on this GPU** or **Likely too slow on this CPU** before " · audio stays here"; picking a marked model shows an inline warning with **Use anyway** and **Keep current** before anything downloads — **Keep current** restores the drop-down and starts nothing, **Use anyway** starts the switch as in `recognition-model`.
- `recognition-editor` On **Providers**, each server shows its host and model. **Add a speech server** starts with **Kind**; **Edit** opens **Editing “NAME”** with **Name**, **Address**, **API key**, **Model**, **Cancel** and **Save**; fields are drafts until **Save**.
- `recognition-unreachable` a capture through an unreachable server fails with **FAILED — Can't reach speech server — Settings**.
- `recognition-stream-error` a server that reports an error inside a successful streaming answer fails the capture with **FAILED — Speech server error — Settings** and pastes nothing.
- `recognition-idle-memory` **Free memory when idle** (Off, 5, 15, 30 or 60 minutes) unloads the speech model and stops the local chat server when no dictation, command, Settings check or download used them for that long. The row then says **Speech model: unloaded to free memory — loads on your next dictation (about N s)**, which is no failure. The next dictation shows the loading overlay and keeps its first words.

## How to get to it (user POV)

- Tray **Settings…** → **Speech & spelling** (the page Settings opens on).
- `thalvi-desktop show recognition`.

## Driving it with the rig

Preconditions:

- Baseline from [README.md](README.md). Nothing listens on `127.0.0.1:1`.

- **Check an entry.** `$H ctl $R speech-check '{"kind":"realtime","id":"rig","name":"Rig","active":true,"address":"ws://127.0.0.1:1","model":"test","api_key":""}'` replies `{"ok":true,"ready":true}`: the fields are valid. It does not connect.
- **Apply it.** `$H ctl $R settings set '{"stt":{"entries":[<that entry>,{"kind":"on_device","id":"dev","name":"On this computer","active":false,"model":"nemotron_160ms"}]}}'` replies `applies: now`. `ctl state` names `Rig` with status `ready`, which is not a connection either.
- **See the page.** `$H ctl $R show recognition`; the first row is **On this computer** with its model drop-down, and the checked radio is on **Rig**. Open `ctl show providers` to see its address and model.
- **Capture.** `$H ctl $R hold-start`, `$H burst $R rt 15 0.03`, `$H ctl $R hold-end` (replies `No capture is being taken.`: it already failed).
- **Proof.** The overlay shows **FAILED** / **Can't reach speech server — Settings**; the log says `Thalvi could not reach the speech server "Rig" at ws://127.0.0.1:1 (connection refused). Check that it is running, or fix its address under Settings → Providers.`; the error bar shows the same; `$MET` has `desktop_transcription_ready` `outcome: error` and `desktop_capture_flow` `outcome: failed`, `reason: recognizer`; `ctl state` overlay `{"headline":"Can't reach speech server — Settings","state":"error"}`.
- **Jump to setup.** On **Speech & spelling**, activate **Add a recognizer**. It opens **Providers** with focus in **Kind** in the add-server form. **Cancel** returns focus to **Add a speech server**. **Choose a recognizer** returns to the active radio without saving.
- **Editor.** Open Providers, then Tab to **Edit** for Rig (on a 400×680 window; check the ring). `Return` opens **Editing “Rig”** with focus in **Name** within a frame. Its **Cancel** closes it without saving.
- **Restore.** `ctl settings set` with the on-device entry active; `ctl state` shows it `loading`, then `ready`.

### Server-reported stream error

Start [the fixture](../scripts/stream-error-fixture.py) via Hyprland so it shares the sandbox's loopback, and set the active OpenAI-compatible entry to `http://127.0.0.1:18083/v1`:

```sh
cp .agents/skills/verify-thalvi/scripts/stream-error-fixture.py "$R/home/"
$H hypr "$R" dispatch exec 'python3 /home/rig/stream-error-fixture.py > /tmp/out/fake.log 2>&1'
$H ctl "$R" settings set '{"stt":{"entries":[{"kind":"open_ai","id":"u","name":"Upload","active":true,"address":"http://127.0.0.1:18083/v1","model":"first"}]}}'
```

Wait for `ready` in `$R/out/fake.log`. After each `settings set` that changes `model`, wait for a new `desktop_microphone_open` in `$MET`. Hold, wait for `desktop_transcription_ready`, feed [the dictation clip](dictation.md) (`$H say "$R" "$WAV"`), wait for `played NAME` in `$R/out/mic.log`, then release and wait for a new `desktop_capture_flow`.

| model | Fixture sends | Expect |
|---|---|---|
| `first` | error object, `[DONE]` | **FAILED — Speech server error — Settings**, no paste |
| `after` | delta, error object, `[DONE]` | same; the preview `The blue` never lands |
| `typed` | delta, `type: "error"` event, `[DONE]` | same |
| `unknown` | `type: "other"` event, delta, `[DONE]` | `The blue` pasted, calls `ok` |

For each failure, `$MET` has `desktop_live_stt` `outcome: error` and `desktop_capture_flow` `outcome: failed`, `reason: recognizer`; `$R/out/typed.txt` does not grow, and `$H ctl "$R" copy-error` then `$H sh "$R" wl-paste -n` shows `The speech server "Upload" at http://127.0.0.1:18083/v1 reported an error while transcribing. Nothing was delivered. Check the server's log.` The fixture's error messages contain `SECRET-WORDS`, which must appear in neither the log nor the metrics.

### Warn before a slow model downloads

Start a separate online CPU-only run with Nemotron Streaming active and no
`unified_160ms*` files in its model store. Open **Speech & spelling** and pick
**Nemotron Unified · 25 languages · 647 MB · likely too slow here**. Check
the inline warning names Parakeet TDT v3 and offers **Use anyway** and
**Keep current**. The device line still says **Keeps up on this CPU · audio
stays here**, for Streaming. Check that the run's model store contains no
`unified_160ms*` files. Press **Keep current** and check that the picker
returns to Streaming, with focus, and the same files are still absent.
Choose Unified again and press **Use anyway**. Check download progress,
then verify all four Unified files and the saved model. The row now reads
**Likely too slow on this CPU · audio stays here**.

### Free memory when idle

An `--offline` Hyprland run with the [dictation](dictation.md) target focused. Set 5 minutes, the shortest choice, in the `--config` file: `"stt":{"entries":[<the on-device entry>],"unload_after_minutes":5}`. With the local chat model, also set `"writing":{"local":true,"clean_dictation":true}`; its files come from `ctl model-download chat chat` in a run without `--offline`.

`P` is the app's process, `app-bin`, whose `/proc/P/mountinfo` names the run. Read `VmRSS` **and** `VmSwap` in `/proc/P/status`: a busy PC swaps an idle model out, and `VmRSS` alone then falls without an unload.

- **Dictate once.** Feed `.github/scripts/e2e/fixtures/dictation-feed.wav` (copied under `/var/tmp`) and wait for the text in `$R/out/typed.txt`. Note both memory numbers.
- **Wait past the time.** Poll the log for `Unloaded the idle models to free memory.` for up to 6 minutes. It comes 5 minutes after the delivery. `ctl state` must not count as a use.
- **Proof of the unload.** `ctl state` has recognizer `status: unloaded` and state `listening`. `VmRSS` and `VmSwap` together fell by about the model's size. No `llama-server` is left below `P`. `$MET` has one `desktop_model_unload` `ok` for each model, whose `memory_before_bytes` and `memory_after_bytes` agree.
- **See the row.** `ctl show recognition`: under **Memory**, the choice and the unloaded line.
- **Dictate again.** Start `$H burst $R reload 60 0.1`, then feed the same clip. A frame shows the loading overlay; `typed.txt` gets the same sentence, with its first word. `$MET` has `desktop_reload_wait` `ok`, apart from `desktop_local_stt`, and `ctl state` says `ready`.

## Layout and timing

Window sizes 400×680, 780×680 and 1280×900, with `settings-boxes` (README,
Layout checks) and a real-window screenshot at 400×680.

| Screen (checked when it first appears) | Layout: elements checked | Wait: action → awaited element, normal, limit | Fallback signal |
|---|---|---|---|
| Speech & spelling (See the page) | `radiogroup=Recognizer`, `radio=On this computer`, `combobox=Model for On this computer`, `radio=Realtime transcription (WebSocket)` (names from the fake backend). At 400 px check the page picker for the page name. At wider sizes check the heading. | none: the page is already loaded when Settings is | none |
| Memory row (See the row) | `combobox=Free memory when idle` | none: the page is already loaded when Settings is | none |
| Error overlay (Capture) | the overlay lies wholly inside the screen at top centre, by screenshot, at 1920×1080 only | `ctl hold-start` → red **FAILED** in the overlay (more than 30 pixels with red > 180, green and blue < 120 in x 760–1160, y 0–110), 0.16 s, 0.65 s | none: this is itself the failure path; a capture that stays `capturing` instead is the defect |

Measured 2026-11-20: error overlay 0.16, 0.10, 0.08 s. 2026-12-29, debug build on a
Ryzen 9800X3D: reload wait 3.3, 2.6, 2.6 s. Layout: `npm run layout`
also checks the recognizer list at 613×858 and 1000×760 in every look: radios,
and row details share one x, nothing leaves the card, nothing
scrolls sideways. At 720 px and below a row's drop-down or server details move
under its name.

## Gotchas

- `speech-check` and `state`'s `status: ready` prove only valid fields; only a capture's `desktop_transcription_ready` `ok` proves a connection.
- The rig's names differ from the fake backend's: the real page lists what the run's config holds.
- The editor's fields do not save on blur; only **Save** applies them, and **Clear saved key** clears the key only on **Save**.
- An active entry cannot be removed; one with a saved key asks before removal.
