# Browse lane benchmark (Windows)

Times [Browse](https://www.npmjs.com/package/@opencode/browse-windows-x64) driving Edge (extension) and Firefox
(WebDriver BiDi) through a fixed flow on a local fake tracker, headed, with a Playwright reference. Rerun it to see
whether a Browse release or a lane change made the browser lane slower, or to compare drivers. Feeds the browser
lane in [decisions/desktop-control.md](../../decisions/desktop-control.md). No real accounts or live sites.

| File | Purpose |
|---|---|
| `fakeapp.py` | Fake tracker on loopback: search, results, ticket page; `?delay=ms`, `?log=1` records input events |
| `bench_browse.py` | Times the flow (one `execute` script, or separate CLI calls), relay overhead, Stop, correction, cold start |
| `run_windows.ps1` | One lane's full batch: human-like input on and off, 0 and 300 ms page delay |
| `edge.ps1` | Dedicated Edge profile with the unpacked extension: id, start, click-free pairing, stop (only its own Edge) |
| `edge_cold.ps1` | Edge lane cold start |
| `observe.ps1` | Visible side effects: focus while Browse types, screenshots |
| `desktop.ps1` | Runs a script in the desktop session from SSH, holding the shared desktop lock |
| `bench_pw.mjs` | Playwright reference, in-process |

## Run

Put next to the scripts: `browse-0.5.1\browse.exe` (npm `@opencode/browse-windows-x64`, sha512-checked),
`ext\browse-extension-0.5.1\` (release zip, checked against `SHA256SUMS`) and, for the Firefox lane, a Firefox.
Python 3 and Node 22 run the scripts. The relay is isolated in `home\` on port 19997; nothing is installed with
`browse install`. Run from the desktop session, or wrap each script in `desktop.ps1 -Script ... -Arguments ...`.

```powershell
npm ci
powershell -ExecutionPolicy Bypass -File edge.ps1 -Action pair      # once
powershell -ExecutionPolicy Bypass -File run_windows.ps1 -Lane edge
powershell -ExecutionPolicy Bypass -File run_windows.ps1 -Lane firefox -Firefox C:\path\to\firefox.exe
Start-Process python -ArgumentList fakeapp.py, 18777   # the batches stop their own fixture; these two need one
powershell -ExecutionPolicy Bypass -File edge_cold.ps1
node bench_pw.mjs 12 0 msedge headed
```

Summaries land in `results\summary-<lane>.txt`, one JSONL per cell beside them. Run one batch at a time:
`browse restart` changes the relay's settings for every client.

## Baseline, 2026-12-19

Browse 0.5.1, headed, Windows 11 25H2 on a Ryzen 5 2600, Edge 159, Firefox 162; 12 warm runs, p50 total in ms,
human-like input off.

| Lane | 0 ms delay | 300 ms delay |
|---|---:|---:|
| Firefox BiDi, one script | 477 | 1,340 |
| Firefox BiDi, separate calls | 875 | 1,764 |
| Edge + extension, separate calls | 1,033 | 1,914 |
| Edge + extension, one script | failed (Search click never navigates) | failed |
| Playwright + Edge, in-process | 342 | 1,242 |

A no-op call through the relay costs 28-35 ms. Cold start: Edge about 1.0 s, Firefox 4.6-5.3 s to the first page.
