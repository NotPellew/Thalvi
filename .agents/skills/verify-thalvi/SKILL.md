---
name: verify-thalvi
description: Launch and drive Thalvi's real desktop app in an isolated Hyprland or GNOME sandbox, or a Windows test account, and capture evidence. Covers the overlay, native Settings, downloads, recognition, Submit, history, writing and clipboard delivery. Use to confirm user-visible desktop behavior beyond unit tests.
---

# Verify Thalvi

On Windows use the existing [test account guide](windows.md).

## Try the app on Linux

Run `try-app check` first from the repository root. It finds a writable rig
directory and checks the models. The workflow preflight below is separate.

Use `look` to find the page, then `look` again for the exact switch name.
If the page is wrong, choose another from the controls on screen. This example
turns on Wake sound when it is off and shows the result.

```sh
bash .agents/skills/verify-thalvi/scripts/try-app check
bash .agents/skills/verify-thalvi/scripts/try-app up
bash .agents/skills/verify-thalvi/scripts/try-app look
bash .agents/skills/verify-thalvi/scripts/try-app press "Overlay & sounds"
bash .agents/skills/verify-thalvi/scripts/try-app look   # find the switch and its current value
bash .agents/skills/verify-thalvi/scripts/try-app press "Wake sound"
bash .agents/skills/verify-thalvi/scripts/try-app look   # quote the line showing the new value
bash .agents/skills/verify-thalvi/scripts/try-app down
```

Always finish with `down`. A missing or ambiguous name lists the available
controls. Use `type "Entries to keep" 50` to replace a field on History & privacy, or
`type` with a drop-down's name and option to select it. Use `feed hello.wav`
to dictate a recording into a scratch window and read back the text.

`up` builds if needed and opens Settings on an isolated Hyprland desktop.
Use `up --desktop gnome` for GNOME or `up --config FILE` for custom test
settings. The default uses the local
`nemotron_160ms` model with sound cues off, metrics on and no physical mic.
The expected `Microphone not connected` state still allows `feed`.

## Other checks

Automated desktop workflows use this separate prerequisite check.

Preflight: bash .agents/skills/verify-thalvi/scripts/thalvi-desktop-rig preflight

Thalvi is the desktop app (`crates/thalvi-app`, `crates/thalvi-desktop`). These
guides run the real app the way the user would, with no paid service and no
developer involved:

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
checks a Settings page's layout in Chromium (the real window exposes no DOM);
[features/README.md](features/README.md) says how.

For writing, run `python3 /home/rig/writing-fixture.py` only inside the
offline rig, with [canned replies](features/writing.md) for synthetic speech or
[a delayed, fixed or echoed reply](desktop.md#writing-and-cleanup-without-a-model).
Teardown stops it with the compositor.

## Specs

Use the [feature map](features/README.md) for the debug build. The packaged
checks below exercise parts of these journeys. A pass covers only the steps
the script asserts. Use a fresh output directory for each run.

- Linux package CI on affected PRs runs `.github/scripts/e2e/gnome/appimage-smoke APPIMAGE OUT_DIR`
  for Settings, file dictation, clipboard and manual paste, and with `THALVI_SPOKEN_ENDINGS_OUT=DIR`
  for spoken endings, including cancellation. See [prerequisites](desktop.md#mounted-appimage-smoke-test)
  and the voice requirements at the top of `.github/scripts/e2e/gnome/spoken-endings-cases`.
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
