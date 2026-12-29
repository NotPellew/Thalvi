---
name: verify-thalvi
description: Launch and drive Thalvi's real desktop app in an isolated Hyprland or GNOME sandbox, or on an opted-in Windows desktop, and capture evidence. Covers the overlay, native Settings, downloads, recognition, Submit, history, writing and clipboard delivery. Use to confirm user-visible desktop behavior beyond unit tests.
---

# Verify Thalvi

Preflight: bash .agents/skills/verify-thalvi/scripts/try-app check

Run the checked-out commit's real app with one script from the repository
root (the same commands on Linux and from Git Bash on Windows):

```sh
bash .agents/skills/verify-thalvi/scripts/try-app check   # can this machine do it? names each missing item and its fix
bash .agents/skills/verify-thalvi/scripts/try-app up      # build the commit if stale, start it with test settings, open Settings
bash .agents/skills/verify-thalvi/scripts/try-app look    # print state and the Settings controls (kind, name, value, on/off), save a picture
bash .agents/skills/verify-thalvi/scripts/try-app press "Overlay & sounds"   # press a control by the exact name from look
bash .agents/skills/verify-thalvi/scripts/try-app type "Entries to keep" 50  # replace a text field, or type a drop-down option's name
bash .agents/skills/verify-thalvi/scripts/try-app feed hello.wav             # play a WAV into a scratch window and print the arrived text
bash .agents/skills/verify-thalvi/scripts/try-app down    # stop the app and restore everything
```

`up` takes `--desktop hyprland|gnome` (Linux, default hyprland) and
`--config FILE` (test settings). Linux starts with on-device `nemotron_160ms`,
all cues off, metrics on and a microphone name that is not connected, so
`state` is `failed` with `Microphone not connected` and `feed` still works.
Windows runs in the logged-in session only on a PC opted in with a marker file
outside the repository ([windows.md](windows.md)). Default test settings hold
no key or server address and call no paid service.

To change a setting and show it: `up`, `look`, `press` the page or control name
from `look`, `press` the switch, then `look` again and quote its line showing
`on` (or its new value). Finish with `down`. For example, turning on Wake sound:
`up`; `press "Overlay & sounds"`; `press "Wake sound"`; `look` (its line is
`switch      Wake sound  on`); `down`. When a name matches no control or
several, `press` and `type` exit 1 and list the control names to choose from.

Thalvi is the desktop app (`crates/thalvi-app`, `crates/thalvi-desktop`). The
longer guides below stay for special cases and custom runs; they run the real
app the way the user would, with no paid service and no developer involved:

- [desktop.md](desktop.md): a chosen commit's debug build on a real Hyprland,
  nested and sandboxed, or on GNOME, for the overlay, Settings window,
  downloads, tray commands, recognition and delivery.
- [windows.md](windows.md): native Windows session prerequisites, Settings
  persistence and file-driven recognition and paste, with build identity and
  cleanup.
- [synthetic-audio.md](synthetic-audio.md): what synthetic audio proves, and
  when to ask the developer for a physical-audio check.
- [Feature map](features/README.md) for individual journeys. Start with
  [Submit](features/submit.md) for destination or Enter changes,
  [History](features/history.md) for privacy and recovery,
  [Writing](features/writing.md) for wording and prompt selection, or
  [Clipboard](features/clipboard.md) for restoration and temporary audio.

`.agents/skills/verify-thalvi/scripts/settings-boxes PAGE 400x680,780x680,1280x900 OUT.json ROLE=NAME...`
checks a Settings page's layout in Chromium (the real window exposes no DOM;
`look` reads its controls over AT-SPI or UI Automation); [features/README.md](features/README.md) says how.

For writing, run `python3 /home/rig/writing-fixture.py` only inside the
offline rig as [described here](features/writing.md). It serves canned replies
for synthetic speech on loopback. Teardown stops it with the compositor.

## Specs

Use the [feature map](features/README.md) for the debug build. The packaged
checks below exercise parts of these journeys. A pass covers only the steps
the script asserts. Use a fresh output directory for each run.

- Linux package CI on affected PRs runs `.github/scripts/e2e/gnome/appimage-smoke APPIMAGE OUT_DIR`
  for Settings, file dictation, clipboard and manual paste, and
  `.github/scripts/e2e/gnome/spoken-endings APPIMAGE OUT_DIR` for spoken
  endings, including cancellation. See [prerequisites](desktop.md#mounted-appimage-smoke-test)
  and the voice requirements at the top of the second script.
- Windows package CI on affected PRs runs
  `.github/scripts/windows-smoke.ps1 -Installer INSTALLER -OutDir OUT_DIR`
  on a fresh test account for Settings and dictation into Notepad.
- Heavy runs `.github/scripts/e2e-linux APPIMAGE OUT_DIR` on Hyprland for
  keybinds after restart, local and realtime dictation, Settings, pause, cancel,
  recognizer failures, the write key, spoken endings with the submit pause and
  a clean quit. It needs the GNOME script's Piper and voice.
- `.github/scripts/e2e/hyprland/held-modifier BIN OUT_DIR` proves on the hosted
  Hyprland rig whether a paste survives a held modifier (#780); see
  [desktop.md](desktop.md#paste-with-a-held-modifier-hyprland-issue-780).
- The PR `desktop-ui` gate runs Vitest and the fake-backend Playwright
  checks (`npm run layout` and `npm run explore` in `crates/thalvi-app/ui`).
  They do not drive the installed window.

A run still needs the affected gates before pushing (AGENTS.md, Gates: `TESTS`
narrows them). A desktop PR names each desktop it was used
on; CI and fixtures are not use.

`speech/asr/thalvi_asr.py` implements the realtime ASR protocol for a
self-hosted recognizer; [desktop.md](desktop.md) exercises it through a
`realtime` speech entry.
