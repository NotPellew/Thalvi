# Thalvi in Blood

An experiment on the long-lived `feat/blood` branch: parts of Thalvi rebuilt in
[Blood](https://github.com/anomalyco/blood). It never merges to `main` and never ships.

## Works

- `framer.blood`: 16 kHz mono frames of 80 ms, ported from `crates/thalvi-desktop/src/audio/framer.rs` with its tests.
  `flush` and `reset` wait until something calls them.
- `mic.blood` and `win/mic_win.c`: the default Windows microphone. Blood has no microphone package.
- `main.blood`: `thalvi SECONDS FILE.wav` records to a file.

## Set up on Windows

Blood has no Windows release yet. Its CI builds one: artifact `blood-windows-x86_64-cold-bootstrap` of
[run 51186235186](https://github.com/anomalyco/blood/actions/runs/51186235186) (0.0.19), installed with its
`tools/install/install.ps1 -ArchivePath … -ChecksumsPath … -NoPathUpdate`. It also needs LLVM 21 (`clang`,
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
