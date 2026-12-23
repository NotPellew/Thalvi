# Thalvi in Blood

An experiment on the long-lived `feat/blood` branch: parts of Thalvi rebuilt in
[Blood](https://github.com/anomalyco/blood). It never merges to `main` and never ships.

## Works

- **Hold to talk:** `thalvi` streams the microphone to the active realtime server in Thalvi's settings while F8 is held,
  then pastes the text if the same window is still in front, and otherwise only copies it.
- `thalvi --from FILE.wav` does the same with a recording, which tests everything but the microphone.
- `thalvi record SECONDS FILE.wav` records the microphone.

Windows only. C covers what Blood has no package for: the microphone (`win/mic_win.c`), and the key, clipboard and paste
(`win/desktop_win.c`).

## Missing

- A speech check: from a quiet room the server can make up words, and they are pasted.
- Putting back what was on the clipboard before a paste.
- Holding text back from terminals. Line breaks and control characters become spaces.

## Set up on Windows

Blood has no Windows release yet. Its CI builds one: artifact `blood-windows-x86_64-cold-bootstrap` of
[run 51186235186](https://github.com/anomalyco/blood/actions/runs/51186235186) (0.0.19), installed with its
`tools/install/install.ps1 -ArchivePath … -ChecksumsPath … -NoPathUpdate`. That build comes from commit `e586e2d8`, not the
v0.0.19 tag, so `package.blood` pins Blood's packages to the same commit; move both together. It also needs LLVM 21 (`clang`,
`lld-link`) on `PATH` and the Visual Studio C++ build tools.

```sh
blood check && blood test
blood build thalvi.main -o thalvi.exe
```

## Reports to Blood

| Problem | Upstream |
| --- | --- |
| `blood lint` lists findings inside fetched packages | [#390](https://github.com/anomalyco/blood/issues/390), fix in [#141](https://github.com/anomalyco/blood/pull/141) |
| No Windows download | [#187](https://github.com/anomalyco/blood/issues/187) |
| A desktop app always opens a console | [#353](https://github.com/anomalyco/blood/issues/353) |
| No tray icon | [#169](https://github.com/anomalyco/blood/issues/169) |
| No transparent windows on Linux | [#160](https://github.com/anomalyco/blood/issues/160) |
| An array length cannot be a named `const` | part of [#234](https://github.com/anomalyco/blood/issues/234) |
| No microphone capture | not reported yet |
