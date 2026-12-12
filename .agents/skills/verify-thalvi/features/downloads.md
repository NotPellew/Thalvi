# Model downloads

Choosing a wake or speech model that is not on the computer downloads it; the
user sees that a download is running, then **Ready**, or the reason it failed
in plain words, and can try again with **Download**.

Spec: none — the package checks do not drive the failed wake download and retry in Settings.

## Sub-features

- `downloads-start` a start fetches only the selected wake head, the mel and embedding models, the active on-device speech model.
- `downloads-wake` under **Wake model (dictation)**, choosing a model starts a download and the row shows **Downloading…**. **Download** retries.
- `downloads-speech` under **Speech & spelling**, speech model cards show size, **Download**, **Checking files…**, **Downloading… N%** and **Copy report** on failure. A model the drop-down marks **likely too slow here** first shows a warning with **Use anyway** and **Keep current**. **Keep current** restores the drop-down. **Use anyway** downloads and switches as usual. See [Recognition](recognition.md) for the CPU-only run.
- `downloads-failure` a failure names the host and says **Check the internet connection and try again.**, beside the row and in the error bar.

## How to get to it (user POV)

- Settings → **Listening & keys** → **Wake phrase & activation** → **Wake model (dictation)**.
- Settings → **Speech & spelling** → **On this computer**; Settings → **Providers** → **Download chat model**.
- `thalvi-desktop models` and `thalvi-desktop model-download <wake|speech|chat> NAME`, which show nothing on screen.

## Driving it with the rig

Preconditions:

- A run started **without** `--offline`, with only the files `downloads-start` names copied in, so `hey_mycroft` and `hey_jarvis` are absent (`ctl models` shows `downloaded: false`).
- Start `.agents/skills/verify-thalvi/scripts/throttle-proxy.py 18081 0` on a free port in a separate managed command. Wait for `ready` and verify the listener belongs to this run with `ss -ltnp`. Stop only that process. Start the app with `--env HTTPS_PROXY=http://127.0.0.1:18081`.

- **Start clean.** The app reaches `listening` with recognizer `ready` and its log has no `Downloading` line.
- **Choose a model, and fail.** `$H ctl $R show listening`, focus Settings, Tab until **Wake model (dictation)** has the focus ring, `Down`. The row shows **Hey Mycroft — Downloading…**, **Downloading…** and **Applied.**, with no **Download**; the overlay shows **LOADING / Downloading the wake word model.** 2 s later the row returns to **Not downloaded** with **Download** and `Could not download the wake model hey_mycroft_v0.1.onnx: could not connect to github.com. Check the internet connection and try again.` under it and in the error bar; focus moves from the drop-down to **Download**, with its focus ring. `$MET` has `desktop_wake_load` `model: hey_mycroft`, `source: settings_download`, `outcome: error`.
- **Download, and fail.** `Return` on **Download**: **Downloading…** with focus on the drop-down, then the same failure with focus back on **Download**.
- **Download again.** Stop the proxy by its PID, start `throttle-proxy.py 18081 250000` on the same port, `Return`. **Downloading…** with no message under the row, then **Hey Mycroft — Ready** and **Ready** (3.7 s at that rate). The error bar goes, `ctl state` returns to `listening`, and Hey Mycroft wakes Thalvi while Hey Thalvi no longer does.
- **Choose a model, and succeed.** With the proxy still at `250000`, `Down` to **Hey Jarvis**. **Hey Jarvis — Downloading…** and **Downloading…** with no **Download**; the models folder holds a single `hey_jarvis*.part`, one download for the app and Settings together. Then **Hey Jarvis — Ready** and **Ready** (about 4 s).
- **Proof.** `ctl models` shows both `downloaded: true`; `$MET` has `desktop_wake_load` `outcome: ok`, `source: settings_download`.

## Layout and timing

Window sizes 400×680, 780×680 and 1280×900, with `settings-boxes` (README,
Layout checks).

| Screen (checked when it first appears) | Layout: elements checked | Wait: action → awaited element, normal, limit | Fallback signal |
|---|---|---|---|
| Listening & keys (Choose a model) | `switch=Listening`, `combobox=Microphone`, `switch=Start dictation by voice`, `combobox=Wake model (dictation)`, `heading=Keys` | none: loaded with Settings | none |
| Wake model row (all steps) | none beyond the page | `Down` on the drop-down or `Return` on **Download** → **Downloading…** in the row, 0.1–0.23 s, 1 s | the row stays on **Not downloaded** with no message |
| Download overlay (Choose a model) | the overlay lies wholly inside the screen at top centre, by screenshot | `Down` on the drop-down → **Downloading the wake word model.** in the overlay, 0.22 s (one run), 1 s | none |

A transfer's length depends on size and network, so it has no time limit
here; the app's own limit (10 s to connect, then 120 s plus one second per
500 kB) ends with **the download timed out. Check the internet connection
and try again.**

Measured 2026-11-20: **Downloading…** 0.02, 0.23, 0.04 s after `Return`; 2026-11-23: 0.10–0.13 s after `Down`.
All three sizes pass for the Listening page.

## Gotchas

- `ctl model-download` downloads and replies but shows no notice; use the Settings path to see what the user sees.
- At 400×680 the error bar can cover the focused retry button. Capture the failure before scrolling or resizing to inspect the button. A successful Return alone does not prove the focus ring was visible.
- Cached files are accepted by their pinned size, not rehashed; a damaged file of the right size passes the check.
- A refused tunnel (rate `0`) fails after 2 s, long enough to see **Downloading…**.
- The proxy setting is fixed when the app starts; change what listens on the port, not the app's environment.
