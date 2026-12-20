# Thalvi

Speak instead of typing, in any window. Say **"Hey Thalvi"** (or hold a key), say what you mean, and let Thalvi paste, format, or send it.

Typing everything out is slow and breaks flow—whether you are writing messages, emails, notes, or prompts for coding agents. Speaking lets you get the whole thought out naturally, correct yourself as you go, and look at something else while you talk; your words still land in the window you started from.

Thalvi is a local-first desktop app for **Hyprland**, **Windows**, and **GNOME Wayland** (clipboard-only on GNOME unless you turn on the opt-in paste switch). Speech recognition runs on your computer by default with no account or cloud required, and every part—wake words, speech recognition, and optional AI writing—can also be swapped or extended in Settings.

> Spoken conversation (with a separate server and web client) lived here up to [`conversation-final`](https://github.com/NotPellew/Thalvi/tree/conversation-final).

## How it works

Start a capture by saying **"Hey Thalvi"** or holding a key (**F9** on Hyprland, **Alt+Z** on Windows). A small non-focus-stealing overlay at the top of the screen shows live progress; the tray icon lets you pause, cancel, recover the **Last dictation…**, copy the last error, or open Settings.

### Spoken endings (wake-word mode)

| Say | What Thalvi does |
| --- | --- |
| `"paste that"` or `"finish dictation"` | Pastes the text into the window you started from |
| `"write that out"` | Rewrites the text via the chat model, then pastes it |
| `"submit"` | Pastes the text and presses **Enter** (after a pause to review) |
| `"do that"` | Runs a configured action (open a URL or focus an app) |
| `"scratch that"` | Drops the last piece |
| `"never mind"` | Cancels the whole capture |

### Hold keys (push-to-talk)

Hold **F9** (Hyprland) or **Alt+Z** (Windows) to dictate and release to paste immediately; hold **F10** / **Alt+X** to record audio. Writing has no default key: add one with **Add keybind** and the **Write** action. All keys are customizable in **Settings → Listening & keys** (including **AltGr** alone on Windows). Wake words can also be switched off for hold-key-only use.

Hold the **Record audio** key and release it to paste a WAV file into the app you were in, such as a chat that accepts attachments. Thalvi presses **Ctrl+V** only if that same window is still focused when you let go; otherwise the WAV stays on the clipboard for you to paste. Thalvi never presses Enter for audio. **Some apps upload a pasted file right away, before you press Send. T3 uploads it to the thread's environment, which can be a remote computer.** Check the attachment and remove it if needed.

Terminals never get a pasted recording. Under **Recorded audio**, turn off **Paste recordings** to only copy the WAV everywhere, or add apps to **Don't paste in** to only copy it there.

Moving jade ribbons show that you’re recording audio. With live drafts enabled and a local preview model available, **Audio only · Preview** appears above the words, even when you use a server for dictation. Only the WAV goes on the clipboard. If preview is unavailable or falls behind, **Recording audio** stays on screen and recording continues. Cancel discards both the recording and the preview.

Recorded audio skips Last dictation, History and recording logs. Thalvi deletes its temporary WAV after five minutes or on normal exit. After a crash or file lock, Thalvi retries expired files at startup and when you copy another recording. The receiving app and clipboard history may keep their own copies.

### Terminal safety & platform support

Thalvi pastes via the clipboard (**Ctrl+V**, or **Ctrl+Shift+V** in known Linux terminals), keeping line breaks intact. On Windows and on Hyprland sessions with data control, Thalvi tries to restore the previous clipboard half a second after the paste. Windows dictations stay out of clipboard history. In terminals, unconfirmed multi-line text stays on the clipboard so nothing executes unread. `"submit"` pastes after its confirmation pause, with a 250 ms delay before Enter on Hyprland.

| Desktop | Support |
| --- | --- |
| Hyprland | Full (auto-binds hold keys; targets window by PID) |
| Windows | Full (global hook for hold keys; `AltGr` supported) |
| GNOME Wayland | Clipboard only by default; the opt-in "Paste into the focused window" switch pastes via the desktop portal (wake word works; no hold keys or app styles; requires XWayland) |

## Install

Download the latest release from [Releases](https://github.com/NotPellew/Thalvi/releases/latest) (no Git, Rust, or Node needed):

- **Windows:** run `Thalvi_<version>_x64-setup.exe` (installs per-user into `%LOCALAPPDATA%\Programs\Thalvi` and handles WebView2).
- **Linux:** install `wtype` and `wl-copy`, make `Thalvi_<version>_amd64.AppImage` executable (`chmod +x`), and run it from a path without spaces.

On first launch, Thalvi writes default settings, opens Settings, and downloads the wake model and default speech model once. Built-in auto-updates follow **Stable** or **Development** builds (**Settings → App & updates → Updates**).

## Features

### Speech recognition (**Settings → Speech & spelling**)

- **On this computer (default):** runs offline via ONNX Runtime (`Nemotron Streaming` English default; `Nemotron Unified` 25 European languages with optional WebGPU on Linux; `Parakeet TDT` 25 European languages) or an app-managed `whisper.cpp` helper (`Whisper Turbo` CPU or Vulkan GPU, experimental), or your own ONNX model folder.
- **Streaming & after-you-stop servers:** connect a WebSocket streaming server (such as the self-hosted recognizer below) or any OpenAI-compatible `/v1/audio/transcriptions` or audio chat endpoint.
- **Word list:** the word list sends names and terms as a hint to on-device models that support it, Whisper Turbo, realtime servers that support it, and OpenAI-compatible and Meta servers. Settings tells you when the active recognizer can't use it.

### Writing & cleanup (**Settings → Writing server, prompts, spoken format & cleanup**)

- **On this computer:** download **Qwen3 4B** (`Q4_K_M`, ~2.5 GB, Apache-2.0) and a pinned `llama.cpp` runtime (Vulkan GPU or CPU) directly from Settings—no server to manage.
- **Manual endpoint:** point at any OpenAI-compatible chat completions API (`llama.cpp`, Ollama, vLLM, etc.).
- **Prompts & cleanup:** customize the **Writing prompt**, **Opening phrases** (e.g., `"write me an email"`), **App styles** (per-app/window-title prompts on Hyprland and Windows), and opt-in **Clean up dictation** (removes filler words and fixes punctuation on normal pastes).
- **Write numbers as digits.** Thalvi puts spoken English and German numbers in digits by default in final dictation. “I have fifteen open issues” becomes “I have 15 open issues” and “zwei Komma fünf” becomes “2,5”. Expressions like “the other one” keep their words. The rules work offline and independently of cleanup. The switch is under **Settings → Writing server, prompts, spoken format & cleanup → Write numbers as digits**.

### Wake words, looks, history & privacy

- **Wake words** (**Settings → Mic, wake, keys & limits**): choose **Hey Thalvi**, **Hey Mycroft**, **Hey Jarvis**, or a custom `.onnx` model, tune thresholds and capture limits, or turn wake words off.
- **Overlay, theme & sounds** (**Settings → Overlay, theme & sounds**): toggle the overlay pill, live draft preview, five audio cues, and pick between the fixed **Plain** (default), **Gunmetal**, **Holo**, and **Neon** looks.
- **Last dictation, history & privacy** (**Settings → Last dictation, history & privacy**): **Last dictation** keeps the latest dictation in memory (even if cancelled or failed) to edit and copy. Local **History** is on by default (last 200 entries, configurable 1–1000). Metrics, text, and audio recordings are all **off by default** and stay strictly on your computer (`~/.local/share/thalvi` on Linux, `%LOCALAPPDATA%\thalvi` on Windows).
- **Config:** stored in `desktop.json` under `~/.config/thalvi/` (Linux) or `%APPDATA%\thalvi\` (Windows).

## Self-hosted GPU recognizer (optional)

`speech/nemotron-asr.sh` installs a WebSocket streaming recognizer running NVIDIA's [Nemotron unified ASR 0.6B](https://huggingface.co/nvidia/nemotron-labs-unified-asr-0.6b) (25 European languages, punctuation, ~3 GB VRAM) on a Linux machine with an NVIDIA GPU and `uv`:

```sh
speech/nemotron-asr.sh
systemctl --user enable --now thalvi-asr
```

Add it under **Settings → Providers → Add a speech server**, kind **Streaming server**, with address `ws://127.0.0.1:8012` (or your machine's tailnet IP; keep `HOST` private as it has no auth) and any model name.

## CLI, Hyprland & agent control

`thalvi-desktop` talks to the running app over a private local socket/pipe (commands never start the app or return dictated text) and exits `0` on `"ok": true`:

- **Listening & capture:** `toggle`, `pause`, `resume`, `cancel`, `hold-start`, `hold-end`, `write-start`, `write-end`, `paste-last`, `copy-error`
- **Status & UI:** `status` (Waybar JSON), `state` (JSON phase/overlay/recognizer), `watch [--json]`, `show [page]` (for example `show providers` for model setup or `show chat` for Writing), `quit`
- **Setup & testing:** `models`, `model-download <wake|speech|chat> <name>`, `speech-check '<json>'`, `settings get`, `settings check '<json>'`, `settings set '<json>'`, `metrics summary`, `feed <wav-file>`

**Windows Control preview** is off by default. In Paste & actions, enable Desktop control.
Press the configured Control key once, name a running app by its process name, and pause.
Thalvi can bring one matching window forward. If the on-device writing model is installed,
it can suggest a step count from that window’s accessible buttons and numeric text.
The preview never presses those buttons. Control keeps listening until you toggle it off.
Your selected speech provider still handles spoken requests. Window data stays on this computer.

On Windows, run `thalvi-desktop.exe control-check` from the installed app folder for a guided
check of Alt+C release, mouse and keyboard takeover, and locking. It runs separately from
dictation, uses a counter in its own window, and never controls another app. Each step updates
`%LOCALAPPDATA%\thalvi\control-check.txt` with the latest run's progress, even if interrupted.
Press Esc in the panel to stop. Use the physical PC for this check.

See [`integrations/hyprland/`](integrations/hyprland/) for Waybar and `hyprland.conf` binding examples.

## Build from source

Requires Rust (`rust-toolchain.toml`), Node (`.node-version`), plus:
- **Linux:** `libasound2-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev` to build; `wtype` and `wl-copy` to run.
- **Windows:** MSVC build tools.

```sh
npm ci --prefix crates/thalvi-app/ui && npm run build --prefix crates/thalvi-app/ui
cargo run --release -p thalvi-app
```

Releases are built on `desktop-vX.Y.Z` tags on `main` (and `X.Y.Z-dev.N` prereleases when the Desktop release workflow is run by hand on `main`), signed in the `release` environment for the Tauri updater (`plugins.updater.pubkey` in `crates/thalvi-app/tauri.conf.json`).

## Provenance & License

Thalvi began during the [Meta Global AI Developer Hackathon](https://cerebralvalley.ai/e/meta-ai-developer-hackathon) (October 26 – November 4, 2026); code up to [`hackathon-submission`](https://github.com/NotPellew/Thalvi/tree/hackathon-submission) was written during the hackathon, and spoken conversation lived here up to [`conversation-final`](https://github.com/NotPellew/Thalvi/tree/conversation-final). Later work continues in the same open history with merge commits on `main`, and commits made with coding agents carry `Co-Authored-By` trailers.

Licensed under [Apache License 2.0](LICENSE). Speech, wake, and chat models downloaded by the app keep their own licenses, shown beside each model in Settings.
