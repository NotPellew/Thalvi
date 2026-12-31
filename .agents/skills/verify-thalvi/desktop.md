# Verify the desktop app in a sandbox

Runs the real `thalvi-desktop` (a chosen commit's debug build) on a real
Hyprland, nested in a headless compositor, inside `bwrap`. The developer's
home, desktop, microphone, audio, config, model cache and running Thalvi are out
of reach (the rest of `/` is read-only, and the network is shared unless the run
is `--offline`; see Isolation), so an agent can use it with no developer involved.

It covers what shows on screen and in stdout: the overlay, the Settings window at
any size and look, model downloads, pause and resume. It has no real tray (use
the CLI below) and no Windows, and no microphone unless it is a GNOME run or `up --mic`
(audio is a null device otherwise). Report what a run covered with those limits.

`H` is the helper, run from the repository root:

```sh
H=.agents/skills/verify-thalvi/scripts/thalvi-desktop-rig
```

Needs `bwrap`, `kwin_wayland`, `Hyprland`, `hyprctl`, `wayland-info`, `grim`, `wtype`, python3
with Pillow (for image checks), and a non-NVIDIA render node (`/dev/dri`); `try-app` also needs
`foot`, `at-spi2-core`, `python3-gi` and `gir1.2-atspi-2.0`; a VM whose GPU has no
3D works in software, and a host with no render node at all works through vgem with
`THALVI_RIG_VGEM` (see A VM without GPU acceleration). Run
`$H help` for the commands. A GNOME run (below) instead needs `gnome-shell`,
`pipewire`, `wireplumber`, `ffmpeg`, `xdpyinfo`, python3 with `gi` and GTK 3, and
`wl-clipboard` for tests.

Start with [Build](#build-the-commit), [Launch](#launch) and [Doctor](#doctor).
Then choose [Settings](#drive), [file input](#feed-a-file-instead-of-speaking),
[synthetic microphone](#speak-type-and-go-offline-hyprland) or [GNOME](#gnome).
The [feature map](features/README.md) gives the expected results.
Finish with [Evidence](#evidence) and [Teardown](#teardown).

For a quick run with test settings, `try-app` ([SKILL.md](SKILL.md)) builds the
checked-out commit, starts it, opens Settings, reads and presses its controls,
feeds a WAV and tears down. The rig commands below remain for custom runs.
`up --controls` starts one shared accessibility bus (AT-SPI) for every sandbox
of the run, which `try-app` uses to read and drive the real Settings controls.

## Build the commit

Build in the change's own worktree, never in a checkout someone else uses. Keep
the rig's runtime directory short (the default `/var/tmp/thalvi-rig` works);
Wayland sockets have a path limit.

```sh
cd <worktree>   # at the commit to verify
ui=crates/thalvi-app/ui
[ -f $ui/dist/settings.html ] && [ -z "$(find $ui/src $ui/settings.html $ui/vite.config.ts $ui/package-lock.json $ui/palette.json $ui/tsconfig.json -newer $ui/dist/settings.html)" ] ||
  (cd $ui && { [ -d node_modules ] || npm ci; } && npm run build)
T=target
.github/scripts/try --local -- cargo build -p thalvi-app --locked --target-dir target &&
mkdir -p /var/tmp/thalvi-rig/bin/<name> &&
cp $T/debug/thalvi-desktop /var/tmp/thalvi-rig/bin/<name>/ &&
cp -L $T/debug/libwebgpu_dawn.so /var/tmp/thalvi-rig/bin/<name>/
```

Without `dev-job`, run the `cargo build` after `--` directly.

The UI is rebuilt only when a source is newer than the last build: Tauri embeds
`ui/dist`, so rebuilding unchanged files would recompile the app.

The binary loads `libwebgpu_dawn.so` from its own folder (rpath `$ORIGIN`);
`app-start` and `ctl` bind every `.so` beside it into the sandbox, and without it
the app exits 127 at once. A warm target builds in about a minute. Binaries live
under `/var/tmp/thalvi-rig/bin/` (`THALVI_RIG_BASE` changes the base).

The Whisper Turbo models run a separate helper, `whisper-server`, which a debug
build does not contain. Reuse a package build's `crates/thalvi-app/helpers/whisper`
or `$T/release/whisper`, or build it (git, cmake, a C++ compiler; Vulkan also
needs the toolchain in AGENTS.md, Gates):

```sh
.github/scripts/whisper-helper /var/tmp/thalvi-rig/whisper cpu   # or: cpu vulkan; writes cpu/ and vulkan/ there
```

## Launch

```sh
R=$($H up | sed -n 's/^RUN_DIR=//p')                      # compositors; add --size 1920x1080 to change
$H proof $R                                              # isolation proof, saved as $R/out/isolation.txt
$H app-start $R /var/tmp/thalvi-rig/bin/<name>/thalvi-desktop --config cfg.json --tag case1 \
    --env HTTPS_PROXY=http://127.0.0.1:18081
```

- `up` is one run; several `app-start`/`app-stop` cycles can follow. Reset state
  between cases by deleting `$R/home/.local/share/thalvi` (that is the app's
  private data directory, models included) and rewriting
  `$R/home/.config/thalvi/desktop.json` (`--config` copies a file there).
- Without `--config`, speech uses On this computer. To verify migration of an
  old saved config, pass an active legacy Thalvi server entry with an unreachable
  address so it cannot connect to the developer's server:
  `{"stt":{"entries":[{"kind":"thalvi_server","id":"rig","name":"Rig","active":true,"address":"ws://127.0.0.1:1"}]}}`.
  An on-device entry (`{"kind":"on_device","id":"dev","name":"On this computer","active":true,"model":"nemotron_160ms"}`)
  downloads that model's files at start; add `--env HTTPS_PROXY=http://127.0.0.1:1`
  unless the download is the point. Add `"recordings":{"metrics":true,"text":true,"audio":false}`
  for the evidence below.
- Seed the read-only cache once from the developer's `~/.local/share/thalvi/models/`
  or a download: `install -D -m 444 -t $BASE/models FILE...` (`$BASE` is
  `THALVI_RIG_BASE` or `/var/tmp/thalvi-rig`). Then pass the same files to
  `up --models ...`: the default wake word needs `melspectrogram.onnx`,
  `embedding_model.onnx` and `hey_thalvi_v0.0.14.onnx`; on-device Nemotron adds
  `nemotron_160ms.*`, and another chosen wake word its own head. `up` hardlinks
  each named file or `NAME.*` into `$R/home/.local/share/thalvi/models/` and
  stops if one is missing; deleting `$R/home/.local/share/thalvi` or the app
  replacing a damaged file leaves the cache intact. The app accepts a cached file
  by its pinned size, without rehashing it.
- A Whisper Turbo entry (`"model":"whisper_turbo_cpu"` or `whisper_turbo_vulkan`) needs
  `up --models ggml-large-v3-turbo-q5_0.bin,ggml-silero-v6.2.0.bin` (plus the wake and
  ending files) and `app-start ... --whisper DIR`, where DIR holds the helper script's `cpu/`
  and `vulkan/`. The option copies DIR into the run and sets `APPDIR`, so the app finds
  `$APPDIR/usr/lib/Thalvi/whisper/<variant>/whisper-server`, with or without `--hosted`;
  without it, choosing Whisper says the build has no helper. Vulkan Whisper runs on the
  rig's non-NVIDIA render node: a weak integrated GPU can take longer than the 5 s a
  preview is given, so its previews drop.
- App output is `$R/out/app-<tag>.log`, every line stamped with its arrival time.
  The app's own state: `$H ctl $R status`.

## Doctor

Before driving, and after a failed step, run:

```sh
$H proof "$R"
kill -0 "$(cat "$R/compositor.pid")"
$H ctl "$R" status
$H ctl "$R" state
$H hypr "$R" clients
$H shot "$R" doctor
```

Confirm the binary path recorded in `$R/app.bin` is the copy from this task's
build; retain that build's HEAD, diff and binary SHA256 with the evidence.
Use `gnome windows` instead of `hypr clients` for a GNOME run. Drive only the
run this task launched. Inspect the isolation proof before sending input.

The app must answer its private request socket. Open Settings and wait under
a bounded deadline for the navigation and selected page's controls to appear
in a screenshot. On a cold start, the shell and search box render before the
settings arrive. A startup error can also open the speech-to-text page. Once
ready, issue `ctl show overlay`
(or the required page) again and inspect the requested heading before sending
keys. A successful `show`
reply alone does not prove that page was rendered.

An empty-cache run with the refused proxy in Launch can verify Settings and
the visible download failure. It cannot verify dictation: `state` reports a
failed recognizer and names the missing model. A capture recipe requires its
models or endpoint to be ready first. Report this prerequisite failure rather
than treating a responsive Settings window as a ready speech engine.

## Drive

| Need | Command |
| --- | --- |
| Listening controls | `$H ctl $R pause`, `resume`, `toggle`, `cancel` (the requests the tray's Pause/Resume listening and Cancel capture send); `status` is the tray's short state |
| Open Settings | `$H ctl $R` with no argument, or `$H ctl $R show commands` for one page |
| What Thalvi and its overlay show | `$H ctl $R state` (state, `overlay`, `recognizer`; never what was said) |
| Set up from a fresh config | `$H ctl $R models`, `$H ctl $R model-download speech nemotron_160ms` (replies when ready; shows nothing on screen, so see a notice through the Settings Download button), `$H ctl $R speech-check '<entry json>'`, `$H ctl $R settings set '<json>'` |
| Quit the app like the tray | `$H ctl $R quit`; the log ends with `Stopped.` |
| Keys into the focused window | `$H sh $R wtype -k Tab` (also `-M shift -k Tab -m shift`, `-k Return`, `-k Down`, `-k Next` for Page Down) |
| Window size | `$H hypr $R dispatch setfloating "title:^Thalvi settings\$"`, then `$H hypr $R dispatch resizewindowpixel "exact 400 680,title:^Thalvi settings\$"`; repeat until `$H hypr $R clients` shows `size: 400,680` |
| Screenshot | `$H shot $R name` (whole screen, `$R/out/name.png`); crop with Pillow, view with the image reader |
| Frame burst | `$H burst $R name 100 0.15` writes `name-001.png...` and `name-times.txt` (time of each frame, same clock as the log) |
| Download proxy | `.agents/skills/verify-thalvi/scripts/throttle-proxy.py PORT 250000` slows a real download so the notice stays on screen; with rate `0` it answers 502 after 2 s |
| Anything else inside | `$H sh $R <command>` |

- `app-start` returns before the app is ready. `$H ctl $R status` answers at once
  with class `unavailable` (not running yet), then `loading`; repeat it under a
  bounded loop until the class is neither, open Settings, then wait for its window in
  `$H hypr $R clients` before sending keys.
- The overlay is a layer surface (`$H hypr $R layers` lists `Thalvi overlay`), not
  a window, so `$H hypr $R clients` shows only Settings.
- A screenshot right after a key can show the previous frame. Wait for the change
  to appear before keeping it as evidence.
- There is no pointer, so Settings is keyboard-driven. Tab to Search settings,
  then through the sidebar in the [Settings page order](features/settings.md).
  `Return` opens the focused page. At 400 px, Tab from search to the page
  picker and use `Space`, the arrow keys, and `Return` to open a page.
  The page's fields follow. A typed field applies when it loses focus, so `Tab` out of
  it (or press `Return`) before looking for the confirmation beside it; a speech-entry
  editor's fields apply only on its **Save**. Take a
  screenshot after each step to see where the focus ring is rather than counting.
- A long page scrolls inside its own pane: focus a field in the page and press
  `Next` (Page Down) to scroll it, `Home` to return.
- The overlay hangs at the top centre of the screen, above windows. Move the
  Settings window away from it (`movewindowpixel`) or float it small, and look at
  frames, not the log: a log line and a visible notice differ by a frame or two.
  A download that fails at once (a refused connection) never shows its notice
  long enough to catch; use `throttle-proxy.py PORT 0` for a late failure.
- Change the proxy a running app uses by moving what listens on its port, since
  an app's environment is fixed when it starts.
- `Hyprland` only renders a window that is mapped; open Settings before taking
  screenshots of it.

## Settings save and effect notices

A small end-to-end Settings check needs no working speech model. After Doctor,
open `ctl show overlay` and inspect the Overlay & sounds heading. Use `wtype`
Tab keys until a named sound switch has the visible focus ring; do not rely on
an unverified tab count. Press Space to toggle it. Wait for its changed switch
and save/effect notice, then capture a screenshot. Read back that one setting
with `ctl settings get` and from the run's own
`$R/home/.config/thalvi/desktop.json`; never dump the developer's config.

Quit with `ctl quit`, stop the app, and restart the same binary **without
`--config`**, which would overwrite the saved value. Reopen the page after
Doctor and confirm the switch and stored value survived. A change that applies
on the next capture needs a ready capture flow to prove that timing; saving
and reopening alone proves persistence, not its effect during a capture.

## Feed a file instead of speaking

`$H ctl $R feed /var/tmp/thalvi-rig/wake.wav` plays a WAV file into the app in place of its
microphone, at the pace of speech and through the same wake word, recognition, endings and
delivery, so a dictation needs no `--mic`, no `say` and no GNOME run. The reply comes when the last
frame has been fed (`state` shows what the capture is doing then); `ctl cancel` stops a feed. The
file is read by the app inside its sandbox, so keep it under `/var/tmp`, not in a home folder, and
make it a 16-bit PCM WAV no longer than the capture limit. The engine drops audio while its
wake cue plays, whether it comes from the microphone or a file, so leave about half a second of
silence after the wake phrase. Captures fed from a file carry `"source": "file"` in
`metrics.jsonl`. Pair it with `victim` and `--hosted` to see the text land.

## Writing and cleanup without a model

[writing-fixture.py](scripts/writing-fixture.py) stands in for the writing model, which is also the
cleanup model, on the run's own loopback. `--echo` answers with the words as sent, `--reply TEXT` with
a fixed text, `--delay SECONDS` waits before each answer; [Offline writing](features/writing.md#offline-writing)
uses its canned replies instead. Start it in the compositor's sandbox and wait for `ready` in
`$R/out/writing.log`, which then gets one JSON line per request:

```sh
cp .agents/skills/verify-thalvi/scripts/writing-fixture.py "$R/home/"
$H hypr "$R" dispatch exec 'python3 /home/rig/writing-fixture.py --reply "Written by the stub." --delay 5 > /tmp/out/writing.log 2>&1'
$H ctl "$R" settings set '{"writing":{"url":"http://127.0.0.1:18082/v1","model":"stub","clean_dictation":true}}'
```

Writing gives up after 15 s and cleanup after 3 s, so with `--delay 5` a write arrives and a cleanup
falls back to the words as said. For a cleaned dictation use a delay under 3 s. A feed
is refused during a capture, so for the write key feed a clip of the words alone behind 2 s of
silence, run `ctl write-start` while the silence plays, and `ctl write-end` once the feed has replied.

## Paste with a held modifier (Hyprland, issue #780)

`.github/scripts/e2e/hyprland/held-modifier BIN OUT_DIR` runs the whole proof in one command: it
brings the hosted rig up offline with the on-device model, proves isolation, checks that keyboard
input reaches both test targets, then feeds the committed `dictation-feed.wav` (wake word, the
dictation, "paste that") into a focused GTK 4 text field (`e2e/hyprland/gtk-field.py`, which logs
every buffer change and clears on SIGUSR1) and into the `victim` terminal, once per row: no second
keyboard, a second virtual keyboard holding no modifier, one holding Ctrl, Alt or Shift, and one
holding Ctrl via `wtype`. OUT_DIR receives the measured table, each case's read-back and app
state, the compositor probe, the held-state samples, the isolation proof and the rig logs. Exit 0
only when every proof case arrives intact with the expected modifier observed held; the `wtype`
row documents the stub-keymap artifact and does not decide the exit code. BIN is a debug build as
in [Build the commit](#build-the-commit).

A connected keyboard is not proof a modifier is held, so each proof case also asserts the real
state with `e2e/hyprland/modwatch.c` (built at run time like vkhold): an independent client that
maps a tiny window and logs the seat's modifier mask as Wayland events. Focusing its window
samples the state at that moment; the expected mask (xkb: shift 1, ctrl 4, alt 8) must be observed
before the feed and again after delivery, before the hold is released — a hold that never holds,
or dies before the paste, is a rig error and fails the run even when the paste arrived intact.
The samples land in `held-state.txt`. The `wtype` row keeps no assertion (its artifact is the
keymap, not the modifier). `HELD_TARGETS` and `HELD_MODS` (space-separated) scope the matrix, so
a planted fault can be demonstrated against this exact script.

The hold tool is `e2e/hyprland/vkhold.c`, built at run time (needs `wayland-scanner`, a C compiler
and the wayland-client dev files): a virtual keyboard that uploads the seat's own keymap and
releases its key and zeroes the modifiers on SIGTERM, so no later window is told a key is still
down. `wtype`
cannot hold for this test — it uploads a minimal keymap built from the keys it types (measured
1509 bytes without text, 1544 with, against the seat's 34206 on Hyprland 0.53.3), and targets
then cannot decode `sendshortcut` keys against it. The key is delivered (a `WAYLAND_DEBUG` client
shows the `wl_keyboard.key` event) but decodes to nothing, and `devices -j` is invalid JSON then,
so the app cannot read the keymap and its key-name fallback fails loudly with `key not found`
instead of reporting `Delivered.` with an empty target. A `wtype` hold therefore measures
wtype's keymap, not the modifier; the script keeps one such row, labeled as the stub-keymap
artifact, and its compositor probe A/B/A tests `sendshortcut` with no keyboard, with a wtype
keyboard and with a vkhold keyboard (`compositor-probe.txt`).

Measured on Hyprland 0.53.3 with vkhold holds: every row arrives intact, in both targets —
`sendshortcut` sends its own modifiers event, so a modifier held on a second virtual keyboard
does not join the paste shortcut. Only virtual keyboards are measured; a physical held keyboard
is unproven (the issue cites a live sighting; `decisions/delivery.md` records the design concern
that a held modifier would join Ctrl+V).

## Lock the screen

Only ever inside a run; never lock the developer's session.

- Hyprland: write a `background {}` block to `$R/home/.config/hypr/hyprlock.conf` (without a
  config hyprlock exits at once), then `$H hypr $R dispatch exec hyprlock`. `$H hypr $R locked -j`
  says when it holds the screen, and `$H hypr $R dispatch exec 'pkill -USR1 hyprlock'` unlocks
  without a password. The app's binds use key codes, so `wtype` cannot press them; use the bind's
  command or a virtual keyboard with the seat's keymap, as `e2e/hyprland/vkhold.c` has.
- GNOME: `$H gnome $R lock` and `unlock` ask the run's stand-in logind, and gnome-shell locks and
  sets `LockedHint` itself. Start the app with
  `--env DBUS_SYSTEM_BUS_ADDRESS=unix:path=/run/user/$(id -u)/rig-system-bus`, or it finds no logind.

Expect: the capture ends at the lock, `hold-start` is refused, the notice appears only after the
unlock and stays about 5 s, and the next press records.

## Speak, type and go offline (Hyprland)

`$H up --mic --offline` adds what a dictation check needs. `--mic` gives the run the
private PipeWire microphone a GNOME run has (`$H say $R file.wav`, real time, once the app
captures). `--offline` puts every sandbox of the run in its own network namespace with
only loopback, so nothing leaves the machine and abstract unix sockets are the run's own.

| Need | Command |
| --- | --- |
| Where typed text goes | `$H victim $R` opens a terminal that writes every byte typed into it to `$R/out/typed.txt` |
| App that can type | `$H app-start $R BIN --hosted ...` |
| Every socket the app opens | `$H app-start ... --trace` writes `$R/out/trace-TAG.txt` (strace of socket, connect, bind and datagram sends) |

- Use `--hosted` for anything that types or pastes. Thalvi finds the window to type into
  by its PID, and a window from another sandbox has PID 0 in the compositor, so the app
  and `victim` are started by Hyprland itself (`app-stop` stops the app the same way).
- A trace shows no AF_INET `connect` when nothing tried to leave the machine; a refused
  attempt still appears there (`ENETUNREACH`). Run an app with an unreachable
  speech server first as a control that the trace sees what it should.
- Pass the model files with `up --models ...` (Launch lists them) first. With
  `recordings` on in the config (`metrics`, `text`), `$R/home/.local/share/thalvi/recordings/` holds
  what the recognizer heard and how each capture ended.
- Say the wake phrase (or `ctl hold-start`), then wait until the capture is ready before
  saying the dictation. `ctl status` reads `capturing` from the moment the wake cue starts,
  and the app records nothing until the cue (250 to 370 ms) has ended and the recognizer is
  connected; a clip started on that word lost its first 250 ms in a historical 16-trial run. With
  `metrics` on, a new `desktop_transcription_ready` line in
  `$R/home/.local/share/thalvi/recordings/metrics.jsonl` marks the moment (0.25 to 0.55 s after
  `hold-start` in that run); `say` right after it kept the whole clip in those
  16 trials. Enable metrics for this recipe and wait for the new event under
  a timeout; do not substitute a fixed delay. Sound played before readiness is lost.
- Synthesize speech with Piper's `en_US-ryan-high` voice; espeak-ng and flite voices
  score near 0 on `hey_thalvi` and don't wake it. Voice:
  `https://huggingface.co/rhasspy/piper-voices/resolve/v1.0.0/en/en_US/ryan/high/en_US-ryan-high.onnx`
  plus its `.json`. Then `printf 'Hey Thalvi.' | uvx --from piper-tts==1.8.0 piper -m
  en_US-ryan-high.onnx -f raw.wav` and `ffmpeg -i raw.wav -ar 16000 -ac 1 -sample_fmt s16 wake.wav`.
- `say` takes a host path. It prints `QUEUED=NAME`, and `$R/out/mic.log` gets `played NAME`
  once the last sample is in the microphone. Wait for that line before `ctl hold-end`:
  `timeout 20 sh -c 'until grep -q "played $1" "$0"; do sleep 0.05; done' $R/out/mic.log NAME`.
  The queue empties when a file starts, not when it ends.
- `sound-restart R SECONDS` stops the run's own PipeWire, keeps it away and starts it again. The
  app reopens the microphone within about 5 s: wait for a new `desktop_microphone_open` line.
- Pad each dictation clip with trailing silence (`ffmpeg ... -af apad=pad_dur=1s`). A hold
  released at the very last sample lost the last word (`on Tuesday` became `onto`); with
  300 ms or 1 s of silence the whole sentence arrived in 4 of 4 holds.
- Pair every `hold-start` with `hold-end`, including after `cancel` or a
  refused start. The end command releases the simulated key even when it
  reports `No capture is being taken.` An unreleased key makes another start
  look like a repeated key-down and no capture starts. Do the same for
  `write-start` and `write-end`.
- For a spoken ending use `Finish dictation.` synthesized with Piper's `--length-scale 1.25`:
  it ended and pasted 7 of 7 fed captures on Nemotron, while at normal speed it was heard as
  `Finish vacation`, and `Paste that.` as `Taste that`; both left the capture open.
  `ctl cancel` closes a capture that never ends.
- `say` holds a file while the app isn't reading the microphone, so a file can play late,
  into the next case. Wait until `$R/home/mic-queue` is empty before starting a case.
- `pw-link -l` and `pw-cli ls Node` in `$H sh $R` with `PIPEWIRE_REMOTE=rig-pipewire` show
  that the app reads only `rig-mic`.

## The NVIDIA GPU and the AppImage

- The sandbox binds only the non-NVIDIA render node, so an app sees no NVIDIA GPU. `app-start --nvidia` (not with
  `--hosted`) binds the NVIDIA device nodes into the app's sandbox and drops the Mesa-only EGL vendor list, which
  makes NVIDIA's Vulkan driver fail to load.
- A compositor that renders on the Radeon makes Mesa's device-select layer list the Radeon first, and that is the
  adapter ONNX Runtime's WebGPU picks. `--env NODEVICE_SELECT=1` restores the RTX as the first device, as on a
  desktop whose compositor renders on it.
- An AppImage cannot mount in the sandbox (no FUSE). Extract it with `--appimage-extract` and give `app-start` a
  wrapper script that `exec`s the extracted `AppRun`; `ctl` runs the same wrapper.

## A VM without GPU acceleration

A virtio GPU without 3D (bit 0 of `/sys/class/drm/renderD*/device/virtio*/features` is `0`, no
virgl) has no hardware GL, so Mesa draws in software, and that needs dumb buffers, which a render
node refuses. `up` detects this and binds the host's primary node (`/dev/dri/card0`) at the render
node's path, so both compositors and `grim` work; the user must be in the `video` group. The
sandbox then holds a primary node, which also allows modesetting, so use it only on a VM with no
display session of its own.
`THALVI_RIG_RENDER=software` forces the mode and `hardware` keeps the render node.

- Every pixel is drawn on the CPU: 20 back-to-back `grim` frames took 2.1 s on a 4-core VM. Judge
  nothing about frame rates or animation smoothness from such a run.
- On-device speech cannot use a GPU there: Mesa's software Vulkan (lavapipe) counts as no usable
  GPU, so `ctl models` shows `Will run on the CPU: no usable GPU` for a model that could use one.
  A check of GPU recognition (`--nvidia`) needs a machine with the GPU.
- On a machine with a GPU nothing changes; the mode is chosen only for such a virtio GPU.

A host with no render node at all — a GitHub-hosted runner's Hyper-V `card1` — cannot use that route:
Masquerading the Hyper-V primary node as a render node left Hyprland without a working backend. The
supported route there is `vgem`: `modprobe vgem` (from `linux-modules-extra` when the running kernel
does not ship it), `udevadm settle`, grant the user rw on the vgem card node (e.g. `setfacl`), and set
`THALVI_RIG_VGEM=/dev/dri/cardN`. `up` then binds that device at its own card path and at the render
path the kernel advertises for it (`/dev/dri/renderD*` under its `device/drm`), with
`LIBGL_ALWAYS_SOFTWARE=1`, so Mesa draws in software and both compositors and `grim` work. A host with
a render node keeps using that render node.

## GNOME

`$H up --gnome` starts a headless `gnome-shell` instead of kwin and Hyprland, in the
same sandbox. The compositor's sandbox has its own network namespace, so Xwayland's
abstract socket stays private and cannot collide with the host's `:0`; app sandboxes
keep the host network for downloads unless the run is `--offline`. Apps see
`XDG_CURRENT_DESKTOP=GNOME`, `XDG_SESSION_TYPE=wayland`, Wayland `rig-gnome` and
Xwayland (`DISPLAY` names the socket file, with the run's `XAUTHORITY`). That Xwayland
offers no MIT-SHM, unlike a real session's: every sandbox has its own SysV
IPC, so a shared-memory attach would name another sandbox's segment and can kill the app (#1098). `proof`, `app-start`, `app-stop`, `ctl`, `sh`, `shot` and `down`
work as above; `hypr` and `burst` do not exist. Commands run with `hosted` run in the
compositor's sandbox, so they have no internet access.

| Need | Command |
| --- | --- |
| Which window has focus | `$H gnome $R focus` (titles), `$H gnome $R windows` (focus, class, size, title) |
| Keys | `$H gnome $R key Return`, `$H gnome $R type 'text'` (to the focused window); `down NAME` / `up NAME` hold a key for chords, e.g. `down Alt_L`, `key Tab`, `up Alt_L` |
| Clipboard text | `$H gnome $R clip` reads through X11 without taking focus |
| Say something | `$H say $R file.wav` plays into the default microphone, in real time, once the app captures (16 kHz mono; later files queue; `played NAME` in `$R/out/mic.log` when done) |
| A window that logs focus | `$H hosted $R /tmp/thalvi-gnome-rig.py victim /tmp/out/victim-focus.log` in a separate managed command; `hosted` runs it in the compositor's own sandbox, so the shell sees its window and the bus can attribute its PID |
| RemoteDesktop portal | `$H gnome $R portal-introspect` (properties and methods), `$H gnome $R portal-flow TOKEN` (the full keyboard-grant scenario below); any other command in the compositor's sandbox: `$H hosted $R CMD...` |

- `wl-copy` and `wl-paste` each take keyboard focus for about a millisecond, every
  time (10 of 10 in a victim window). An X11 selection does not, and mutter
  bridges it both ways: judge whether the app steals focus from what it does, not
  from reading back with `wl-paste`.
- A Wayland window cannot refuse focus or place itself (GTK 3 `accept_focus`,
  keep-above and type hints did not help). An X11 window with the same hints takes
  no focus, and `move()` puts it at the top centre (below the 32 px panel).
- `shot` and `windows` ask the shell over D-Bus, which answers only the owner of
  names on its allow-lists. When the host has the portal installed, `up --gnome`
  also starts the real `/usr/libexec/xdg-desktop-portal` and
  `xdg-desktop-portal-gnome` in the run (`$R/out/portal.ready` appears), and the
  backend owns `org.freedesktop.impl.portal.desktop.gnome`; the helper then takes
  the other allow-listed names (`org.gnome.SettingsDaemon.MediaKeys` for
  Screenshot, `org.freedesktop.impl.portal.desktop.gtk` for Introspect, which the
  portal never activates because the run sets `XDG_DESKTOP_PORTAL_DIR` to a
  directory holding only `gnome.portal`). The orange dot in the panel comes with
  the virtual keyboard session.
- Playback goes to a speaker that discards, in real time.

### GNOME RemoteDesktop portal (issue #104 route)

A `--gnome` run on a host with `xdg-desktop-portal` and `xdg-desktop-portal-gnome`
installed exposes the real `org.freedesktop.portal.Desktop` on the run's private
session bus, backed by the real GNOME backend. Live read:

```sh
$H sh $R gdbus introspect --session --dest org.freedesktop.portal.Desktop \
  --object-path /org/freedesktop/portal/desktop
```

lists `org.freedesktop.portal.RemoteDesktop` with `version = 2`,
`AvailableDeviceTypes = 7` (keyboard|pointer|touchscreen) and the methods
`CreateSession`, `SelectDevices`, `Start`, `NotifyKeyboardKeycode`,
`NotifyKeyboardKeysym`, the `NotifyPointer*`/`NotifyTouch*` methods and
`ConnectToEIS`.

Portal clients must run in the compositor's own PID namespace, because the bus
can attribute a PID only to callers there and the portal refuses the others
(`UnixProcessIdUnknown`). That is what `hosted` is for, and the `portal-*`
verbs of `gnome` use it automatically:

```sh
$H gnome "$R" portal-flow rigflow1     # run as a managed command; it blocks on the dialog
```

`portal-flow TOKEN` drives one client connection through the whole scenario
(sessions die with their client, so it is one process): `CreateSession` →
`SelectDevices(types=1, persist_mode=2)` → `Start` → Ctrl+V via
`NotifyKeyboardKeycode` (evdev 29, 47; press 1, release 0) → `Close` →
`NotifyKeyboardKeycode` on the closed session → a second session with the
`restore_token` in `SelectDevices` → `Start` → Ctrl+V again. It prints one JSON
line per step.

While `Start` blocks, GNOME's permission dialog is up: a `xdg-desktop-portal-gnome`
window titled **Remote Desktop** (`$H gnome $R windows` shows it, `$H shot $R d`
captures it). Answer it with rig input; the **Share** button is insensitive until
**Allow Remote Interaction** is on, and with `persist_mode=2` the
**Remember This Selection** checkbox is already checked, so the mnemonics
`down Alt_L`, `key i`, `up Alt_L` (interaction on) then `down Alt_L`, `key s`,
`up Alt_L` (Share) grant it, and `key c` with Alt held denies it. `Start`'s
response is `0` on allow with `results` `{devices: 1, restore_token: <uuid>}`
(`restore_token` only when the persist checkbox was left on), `1` on deny with
empty `results`. The request handle is
`/org/freedesktop/portal/desktop/request/<unique name, ':' dropped, '.' → '_'>/<token>`
with the `handle_token` option as token, and the answer arrives as the
`org.freedesktop.portal.Request.Response(u response, a{sv} results)` signal on
that path; the session handle is
`/org/freedesktop/portal/desktop/session/<sender>/<session_handle_token>`.
`NotifyKeyboardKeycode` on a closed (or denied) session fails with
`org.freedesktop.DBus.Error.AccessDenied`. A restored session starts without a
dialog and returns the same `restore_token`.

To paste into the victim, set the clipboard through X11 and keep the victim
focused, then let the flow paste:

```sh
$H gnome "$R" clip-set 'text to paste'
$H hosted "$R" /tmp/thalvi-gnome-rig.py victim /tmp/out/victim-focus.log   # managed command
$H gnome "$R" focus                                                        # must name victim
$H gnome "$R" portal-flow rigflow1
```

Afterwards `$R/out/victim.txt` holds the pasted text (once per paste) and
`$H shot $R name` shows it in the window.

### GNOME recognition and clipboard check

Start with **Paste & actions → Paste into the focused window (at your own risk)**
off (the default). GNOME then delivers to the clipboard and shows the manual
paste notice. The opt-in RemoteDesktop paste path needs a separate check in
a disposable editor. A portal grant alone does not prove delivery. Physical hold shortcuts are
unavailable on GNOME Wayland. The CLI hold controls below exercise the engine;
they do not establish a working keyboard shortcut.

After Launch and Doctor, keep the victim alive in a separate managed command
(run it through `hosted`, so the shell sees its window and `gnome focus` names it):

```sh
$H hosted "$R" /tmp/thalvi-gnome-rig.py victim /tmp/out/victim-focus.log
```

Use the existing `say` recipe with a padded PCM16, mono, 16 kHz sentence. Check
`gnome focus` names `victim` before starting, record the count of
`desktop_transcription_ready`, issue `ctl hold-start`, and wait boundedly for
a new ready event before queuing speech. Wait for that queue item's `played`
line, then issue `ctl hold-end`. Wait for the new successful
`desktop_capture_flow` and `desktop_host_call` with `call: deliver`, and read
`gnome clip` to assert the expected sentence. Capture the delivery notice with
`shot`. The victim's focus log must contain no `focus-out` during the capture
or clipboard read; an empty victim text field is expected until the user pastes.

Repeat with `ctl cancel` after speech has played, then release with
`ctl hold-end`. Require a cancelled capture metric, unchanged clipboard, and
the same focused window. Cancellation may hide its notice before a screenshot;
the metric and unchanged destination establish its effect.

For the actual spoken entry point, queue a separate **Hey Thalvi** clip with
`say`. Wait for the new ready event, then queue a different sentence ending
with **Finish dictation**. Require the accepted ending metric and clipboard
text containing the new sentence without the ending phrase. Do not replace
this with CLI hold controls when claiming wake behavior.

### A self-hosted recognizer

Use `ctl speech-check` with a `realtime` entry before applying it to the
isolated app. The entry has `kind: realtime`, a unique `id` and `name`,
`active: true`, its `ws://` or `wss://` `address`, a nonempty `model`, and
`api_key` (empty for the repository's self-hosted ASR). `thalvi_server` is a
removed legacy kind; it is not the current realtime entry.

`speech-check` validates the fields only: it says `ready: true` for an
unreachable address. Apply the entry through `ctl settings set` as
`stt.entries`; `ctl state` then names it with status `ready`, which does not
prove a connection either. Run the GNOME recipe above and require a new
`desktop_transcription_ready` with `outcome: ok` during the capture, then its
transcription and delivery evidence.

The same synthetic clip can come from a real TTS server. Qwen's
`/v1/audio/speech/pcm-stream` accepts `input` and `voice`; decode each
big-endian four-byte length followed by that many PCM bytes, require the
zero-length terminal frame, and save the PCM as mono PCM16 at 24 kHz before
resampling to 16 kHz. Keep request timing, the terminal-frame assertion and
the recognized sentence. This proves synthesis and recognition through the
app, not audible playback or a physical microphone.

### Mounted AppImage smoke test

From the checkout root, pass an existing AppImage and a fresh evidence directory.

```sh
.github/scripts/e2e/gnome/appimage-smoke /path/to/Thalvi.AppImage /var/tmp/thalvi-gnome-smoke
```

The smoke test mounts the AppImage with FUSE outside the rig and binds the mount read-only into headless software GNOME. Use the GNOME rig packages plus `fuse3`, `jq`, `xdotool`, and `tesseract-ocr` with English language data, as installed by the `gnome-appimage` job in [CI](../../../.github/workflows/ci.yml). The host needs `/dev/fuse` and working unprivileged user namespaces.

The script looks for the Nemotron and wake models in `THALVI_MODEL_CACHE` and then in the local Thalvi model directory. It copies a complete set into the rig and runs offline. A cold run allows the app to download models and saves them back to `THALVI_MODEL_CACHE` when set.

The evidence directory keeps the package digest, isolation and mount proof, clipboard and editor text, capture metrics, Recognition screenshot, and teardown results.

## Synthetic audio scope

The private microphone above makes wake, recognition, endings, cancellation
and destination assertions repeatable without a person speaking. Keep a fixed
synthetic corpus and its hashes, expected normalized transcripts, model and
build identity, and metrics for each case. `source: microphone` in a capture
metric also describes the private PipeWire microphone; it is not evidence of
physical hardware. `ctl feed` is a separate file-input route.

Use the private microphone/file input and null output described here by default.
Do not routinely plan hardware fixtures or supervised headset sessions. If an
issue or PR needs physical audio for acceptance, ask the developer before merge
under the exception in [synthetic-audio.md](synthetic-audio.md); do not assume
the setup or participation is available. Synthetic audio
can exercise real recognizers; it does not establish physical transducers,
room acoustics or comfort.

## Isolation, and its limits

`$H proof $R` records what the sandbox cannot reach. A passing run shows: a PID
namespace that differs from the host's, no `/dev/snd`, only one render node, a
private `/run/user/<uid>` holding only the run's sockets (no PipeWire, Pulse or
real Wayland or Hyprland socket), `/home/<you>` absent with a private `HOME`,
no `DISPLAY`, and an ALSA null device. A GNOME run has its own system bus,
Xwayland and a private PipeWire instead (`rig-pipewire`, also in `up --mic` runs),
and on a host with the portal packages its own `xdg-desktop-portal` and
`xdg-desktop-portal-gnome` on the run's private session bus (the host's portal
is never touched; `$R/out/portal.ready` marks a run that has them). App sandboxes
share the host network namespace on purpose unless the run is `--offline`, so downloads
are real and local proxies work; a GNOME run's compositor sandbox always has its own
network namespace, keeping its Xwayland abstract socket off the host while apps reach X
through the run's socket file. Hyprland runs have X11 off and the app is forced onto
Wayland.

## Evidence

Keep screenshots, burst frames, logs and `isolation.txt` under
`$R/out/`. Name frames by case. For a timeline, read `name-times.txt` beside the
log's stamps and state what frame first shows a notice and which first does not.

## Teardown

```sh
$H ctl $R quit     # the app quits as the tray's Quit does; the next two make sure
$H app-stop $R     # the app only
$H down $R         # app and compositors; $R/out stays
```

On `up`, the rig removes stopped runs older than 24 h and unreferenced bin
folders untouched for 24 h. Keep evidence you must retain outside the base.

Before teardown, save the nonempty `app.pid` and `compositor.pid` values in
your evidence; the helper clears these files when it stops them. Afterwards,
check `kill -0` fails for each saved PID and confirm screenshots and logs still
exist. Both stop by recorded PID (the holder shell of each sandbox). The one name
match is a `--hosted` app, which `app-stop` ends with `pkill -x app-bin` inside
the run's own compositor PID namespace. Stop proxies you started by their recorded
PID. Stop a run with `down` only: a `pkill` or `killall` by name also matches the developer's own
compositor and ends the desktop session. `down` and `app-stop` skip a recorded PID that is no longer the
run's holder. A developer whose account must not start runs writes `~/.config/thalvi-rig/refuse`, saying
where they go instead; `up` then fails with that text. Never run `thalvi-desktop` outside the sandbox: even `--help` starts the
app against the real session.

## Why it is built this way

- Hyprland needs a Wayland host that offers `xdg_wm_base` version 6. `sway`
  1.11 offers 5 (Hyprland exits with `CBackend::create() failed`), headless
  Hyprland cannot start without a host, so the host is `kwin_wayland --virtual`.
- NVIDIA's EGL fails inside the sandbox (no device nodes), so only an AMD or
  Intel render node is bound, with Mesa forced.
- A software run binds the primary node at the render node's path because Mesa's `kms_swrast`
  fails on a render node (`DRM_IOCTL_MODE_CREATE_DUMB: Permission denied`). Binding only the
  primary node under its own name made kwin fall back from OpenGL and Hyprland exit (`Missing
  protocols`); binding both nodes made Mesa pick the render node again.
- `bwrap --die-with-parent` follows the process that launched it, so each
  sandbox is started under a detached holder shell; killing the holder takes the
  sandbox down.
- `gnome-shell` cannot start without logind, and the host's is the developer's
  session, so the host's system bus is hidden and `thalvi-gnome-rig.py logind`
  serves one session on a private one. Without a keyboard in the seat clients never
  get focus, so a held RemoteDesktop session makes one.
- ALSA's `file` and `null` plugins deliver audio at CPU speed and zero-fill a short
  read, so a FIFO does not pace them. The microphone is a PipeWire source on a pipe
  that a feeder writes in real time, and the ALSA default device is PipeWire's.
- A GNOME run's compositor has its own network namespace, so its Xwayland abstract
  socket is not visible to the host and the host's `:0` stays its own; `proof` compares
  the two network namespaces. Apps reach X through the run's socket-file `DISPLAY`.
- The private D-Bus runs without AppArmor mediation, which fails inside the
  sandbox and would stop the relaunch path (`ctl`) from working.
