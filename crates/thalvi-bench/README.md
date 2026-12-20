# thalvi-bench

Measures Thalvi from the spoken command toward its effect. Stage one, the only stage so far: how early partial
transcripts make a command actionable under the stable-prefix rule in
[decisions/desktop-control.md](../../decisions/desktop-control.md). Later stages extend each run past the endpoint,
up to the action's checked effect.

The bench reads fixture WAVs the way Thalvi reads a file fed in place of the microphone. It plays them at the
microphone's pace, 80 ms per frame, into Thalvi's own recognizer sessions:
`LocalRecognizer` for a local transducer, and `RealtimeRecognizer` (the `thalvi-asr` client) for a realtime server.
The scheduled endpoint comes 0.64 s after the last frame Thalvi's VAD calls speech. There the bench releases the
session the way the engine does: release silence where the session needs it, then end of input. It waits for the
final and records full hypotheses at each partial and segment final. A segment final can withdraw words and
cancels the timer. It cannot commit new words. Like the engine, a session that needs release silence (a realtime
server) is done at its first final after the release, so a server that splits the turn there loses the rest.

The report runs the [desktop committer](../thalvi-desktop/src/recognizer/prefix.rs). Local recordings include
decoded positions even when a batch produced no words. The timer advances on that clock and the report counts
the lead from when the worker result arrived. Words in the first batch crossing a deadline take precedence
over that timer. Unified can emit fewer partials while catching up, delaying agreement if a batch contains
speech. Servers and older recordings use arrival time throughout.
The results below predate decoded positions and segment-final timestamps.

A word prefix commits once one more partial agrees with it, or after it has stood unchanged for the quiet
timer. The first partial never commits, words are compared without
case, punctuation or spacing ("open edge" and "openedge" agree; new letters still wait for agreement or the timer,
and shared letters count only up to a word end in either partial or one any partial showed inside committed letters,
so "tablet" and "taboo" do not agree on "tab" and "open edge" survives "openedgenow" becoming "openedgelater"), a
lengthened last word counts as growth, not a revision, and steps at the same instant count as one commit. Unless
`--quiet` overrides it, the benchmark uses 1.5x the median partial interval, rounded up to 0.1 s. The product
only enables early commits for the measured models with the fixed timers in the decision.
Populations are counted separately:
- runs whose final has the milestone, the early commits among them, and how many of those were later retracted (a
  later commit no longer keeps the prefix that reached the milestone);
- runs whose final lacks the milestone, and the false triggers among them;
- corrections whose taken-back object committed early, without the correction word at the same instant;
- runs whose final heard no words.

A milestone's object words must be adjacent: "finance team, no, the design" is not "design team".

Leads come from replay, so they are estimates. They are measured against the scheduled endpoint and against the
final, since the final slips when a model falls behind.

## Run

```sh
uv run crates/thalvi-bench/make_fixtures.py "$WORK/fixtures" "$WORK/voices"
cargo build --release -p thalvi-bench
target/release/thalvi-bench --fixtures "$WORK/fixtures" --lang en --repeat 5 \
    --model "$MODELS/nemotron_160ms" --out "$WORK/runs.jsonl"
target/release/thalvi-bench --fixtures "$WORK/fixtures" --repeat 5 --url "$SERVER" --name NAME --out "$WORK/runs.jsonl"
target/release/thalvi-bench --replay "$WORK/runs.jsonl" --quiet 0.5
```

- `make_fixtures.py` speaks [phrases.json](phrases.json) with two Piper voices per language. No audio is committed.
- `MODELS` is Thalvi's model folder.
- `--gpu` runs a local model's fp16 export (`MODELS/unified_160ms.gpu`, Thalvi's GPU download) on the GPU Thalvi
  would pick, with only the encoder on it as in Thalvi; it fails instead of falling back to the CPU. Its runs are
  reported as `NAME.gpu`.
- A server reads its key from `THALVI_BENCH_API_KEY`.
- Timing runs need normal CPU priority.

### Frozen replay

Run `cargo run -p thalvi-bench -- --replay crates/thalvi-bench/tests/commands.json --quiet 0.5`.
Seven generated English and German commands recorded again on the Qwen3-ASR server cover re-spacing,
a retraction, a false trigger and spoken corrections. Two scripted traces isolate re-spacing and a false
trigger. The CLI test checks the counts from the original benchmark on these same nine inputs. The full runs below used different recordings.

## Linux results, 2026-12-19

Measured on Linux (AMD Ryzen 7 9800X3D, Ubuntu 26.04.1) under unrelated load (load average 11-31 on 16 threads,
highest during the Unified runs). This is not a Windows result and not real voices. Fixtures: 22 phrases x 2 Piper
voices = 44, 16 of them with a spoken correction, played 5 times each. Nemotron Streaming is English-only, so it ran
22 fixtures. Local models are the int8 exports on CPU. The Qwen3-ASR server is a self-hosted Qwen3-ASR 1.7B
fine-tune, reached over the network. The quiet timer comes from the heuristic. Unified's partials came slower under
the load, so its timer came out at 0.4 s; the decided 0.3 s for it awaits a re-check on an idle CPU.

Below is the report as `--replay` prints it. Leads are replay-derived estimates over the early commits only:
medians, with p10-p90 in brackets.

### nemotron_160ms, 110 runs, quiet timer 0.3 s

- Partial interval p50: 0.17 s
- Final after the scheduled endpoint: 0.16 s (0.10-0.37)
- Runs whose final heard no words: 0 of 110
- Runs whose committed words were revised: 0 of 110
- Corrections whose taken-back object committed early: 40 of 40

| Milestone | Runs | Final has it | Committed early | Later retracted | Final lacks it | False triggers | Lead vs endpoint (estimate) | Lead vs final (estimate) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first actionable | 110 | 105 | 101 | 0 | 5 | 0 | 1.42 s (0.14-3.47) | 1.64 s (0.30-3.63) |
| last scripted | 110 | 110 | 106 | 0 | 0 | 0 | 0.38 s (0.14-0.62) | 0.58 s (0.28-0.95) |

### unified_160ms, 220 runs, quiet timer 0.4 s

- Partial interval p50: 0.21 s
- Final after the scheduled endpoint: 0.31 s (0.14-0.57)
- Runs whose final heard no words: 4 of 220
- Runs whose committed words were revised: 0 of 220
- Corrections whose taken-back object committed early: 71 of 80

| Milestone | Runs | Final has it | Committed early | Later retracted | Final lacks it | False triggers | Lead vs endpoint (estimate) | Lead vs final (estimate) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first actionable | 220 | 177 | 116 | 0 | 43 | 0 | 2.22 s (0.17-3.00) | 2.56 s (0.43-3.39) |
| last scripted | 220 | 143 | 35 | 0 | 77 | 0 | -0.22 s (-0.44-0.16) | 0.14 s (0.03-0.46) |

### qwen3-asr-server, 220 runs, quiet timer 0.5 s

- Partial interval p50: 0.32 s
- Final after the scheduled endpoint: 0.05 s (0.03-0.08)
- Runs whose final heard no words: 0 of 220
- Runs whose committed words were revised: 110 of 220
- Corrections whose taken-back object committed early: 75 of 80

| Milestone | Runs | Final has it | Committed early | Later retracted | Final lacks it | False triggers | Lead vs endpoint (estimate) | Lead vs final (estimate) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first actionable | 220 | 195 | 190 | 10 | 25 | 5 | 1.19 s (0.10-3.62) | 1.27 s (0.15-3.69) |
| last scripted | 220 | 175 | 160 | 0 | 45 | 0 | 0.39 s (0.08-0.67) | 0.43 s (0.13-0.74) |

## Windows results, 2026-12-19

Measured on an Intel Core i7-10510U laptop (8 threads, Balanced power plan, on AC), Windows 11 25H2 build 26200,
from an SSH session; system load 8-13% mean just before, between and after the runs, not sampled during them. Built
with Rust 1.99.0 against the MSVC 14.52 libraries, linked by rust-lld; same fixtures and model files, one session
each, scored with this rule. Nemotron's final came 1.00 s after the endpoint here against 0.16 s on Linux; with one
session per machine the cause is unknown. The server's counts match Linux exactly: the same server transcribed the
same fixtures, so only its timings differ (likely, not checked word by word).

### nemotron_160ms, 110 runs, quiet timer 0.3 s

- Partial interval p50: 0.18 s
- Final after the scheduled endpoint: 1.00 s (0.60-1.50)
- Runs whose final heard no words: 0 of 110
- Runs whose committed words were revised: 0 of 110
- Corrections whose taken-back object committed early: 40 of 40

| Milestone | Runs | Final has it | Committed early | Later retracted | Final lacks it | False triggers | Lead vs endpoint (estimate) | Lead vs final (estimate) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first actionable | 110 | 105 | 105 | 0 | 5 | 0 | 1.26 s (-0.15-3.32) | 2.15 s (0.49-4.84) |
| last scripted | 110 | 110 | 110 | 0 | 0 | 0 | 0.06 s (-0.37-0.35) | 1.08 s (0.50-1.38) |

### qwen3-asr-server, 220 runs, quiet timer 0.5 s

- Partial interval p50: 0.32 s
- Final after the scheduled endpoint: 0.07 s (0.05-0.12)
- Runs whose final heard no words: 0 of 220
- Runs whose committed words were revised: 110 of 220
- Corrections whose taken-back object committed early: 75 of 80

| Milestone | Runs | Final has it | Committed early | Later retracted | Final lacks it | False triggers | Lead vs endpoint (estimate) | Lead vs final (estimate) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first actionable | 220 | 195 | 190 | 10 | 25 | 5 | 1.16 s (0.09-3.66) | 1.28 s (0.14-3.73) |
| last scripted | 220 | 175 | 160 | 0 | 45 | 0 | 0.35 s (0.06-0.65) | 0.42 s (0.12-0.73) |

Nemotron Unified ran on a second Windows machine, a desktop with an AMD Ryzen 5 2600 (6 cores, 12 threads),
Windows 11 Home build 26200, AMD Ryzen Balanced plan, built the same way at a later commit with the same rule. Its
CPU was busy throughout: 80% mean, 84% median over the run, the bench using about 5.5 cores and Defender, another
build and a file search the rest. It made its own fixtures from the same pinned script; Piper's audio differs
byte-wise between the platforms, so these are not the same WAVs. Unified falls behind on that CPU: partials every
0.53 s, a 0.8 s quiet timer and almost no full command early. Not a clean idle-CPU result.

### unified_160ms, 220 runs, quiet timer 0.8 s

- Partial interval p50: 0.53 s
- Final after the scheduled endpoint: 0.84 s (0.59-1.16)
- Runs whose final heard no words: 5 of 220
- Runs whose committed words were revised: 0 of 220
- Corrections whose taken-back object committed early: 74 of 80

| Milestone | Runs | Final has it | Committed early | Later retracted | Final lacks it | False triggers | Lead vs endpoint (estimate) | Lead vs final (estimate) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first actionable | 220 | 159 | 85 | 0 | 61 | 0 | 1.57 s (0.03-2.43) | 2.44 s (0.98-3.28) |
| last scripted | 220 | 147 | 2 | 0 | 73 | 0 | -0.42 s (-0.43--0.40) | 0.48 s (0.48-0.49) |

## Findings

Quiet timer sweep on the same 220 server runs (`--replay --quiet`). Of the 195 runs whose final has the first
action, and of the 175 that have the full command:

| Timer | First action early / retracted (share) | False triggers | Wrong object early | First-action lead vs endpoint | Full command early |
|---:|---:|---:|---:|---:|---:|
| 0.3 s | 190 / 20 (11%) | 5 | 80 of 80 | 1.22 s (0.37-3.67) | 170 |
| 0.5 s | 190 / 10 (5%) | 5 | 75 of 80 | 1.19 s (0.10-3.62) | 160 |
| 0.7 s | 168 / 10 (6%) | 5 | 75 of 80 | 1.50 s (0.13-3.70) | 133 |
| 0.85 s | 165 / 10 (6%) | 0 | 75 of 80 | 1.52 s (0.03-3.70) | 120 |
| 1.0 s | 139 / 10 (7%) | 0 | 72 of 80 | 2.02 s (0.13-3.75) | 68 |

A longer timer only drops early commits (at 1.0 s, 51 fewer first actions and 92 fewer full commands); the median
lead rises because the long phrases are the ones left.

- **Server timer:** stays at 0.5 s. Its early commits suit only harmless, cancellable look actions that a
  retraction invalidates at once.
- **Retractions at 0.5 s:** 10, all on one low-quality German voice, none changing the intended object: 5 put a
  word in front ("öffne das ticket" became "ich öffne das ticket"), 5 rewrite misheard words. Every timer from
  0.5 s to 1.0 s keeps them.
- **False triggers:** all 5 are one German fixture whose final misheard "Schreib" as "Schreik"; timers of 0.85 s
  or more remove them.
- **Corrections:** the early rule usually commits the object a spoken correction takes back, so a correction has
  to cancel an early look action.
- **Unified in German:** it often missed the command words; 4 runs ended with no words.
- **Option not taken:** early look actions from local Nemotron partials with the final from the server. Set aside
  for now: more models to host and more compute.
- **Known limits:** ignoring spacing would let "a part" match "apart"; the 22 fixture commands stay distinct.
  Identical repeated partials are recorded once, so a recognizer that re-sends unchanged text gets no agreement from
  the repeat and its leads may be understated. While it sends the release silence, the bench, like the engine, does
  not read events, so an event in those 10 sends is timed after them. No recognizer emptied its transcript in these
  runs; the rule would count it as a revision. Not measured: an idle CPU, WebGPU (`--gpu` has only had a
  functional check), real voices, hesitant speech, Parakeet TDT.

## Windows Control planner probe

Run `python control_eval.py ROOT` from this directory. ROOT holds the pinned Qwen3 4B
Q4_K_M file as `model.gguf` and the extracted Windows Vulkan build under `runtime/`.
The script starts a private loopback server and feeds it synthetic views. It never opens
an app, reads a real window or dispatches actions. Use `--labels` for exact labels,
`--labels --free` to remove schema constraints, or add `--cpu` or `--think` to
limit the run to five diagnostic cases and try CPU execution or a reasoning budget.

On a Windows PC with a GTX 1050, each full run used one call per request for
15 calculations, six page navigation tasks and nine requests that should be refused.
An exact match requires a listed sequence and the right output reference, or an empty
plan and zero reference for a refusal. Alternative valid sequences may be missed.
This is proposal accuracy, not observed task completion.

| Input | Matched | Correct refusals | Server load | Median call | p95 call |
| --- | ---: | ---: | ---: | ---: | ---: |
| Numbered buttons | 5/30 | 0/9 | 8.02 s | 3.35 s | 7.39 s |
| Exact labels | 1/30 | 0/9 | 3.66 s | 2.41 s | 3.88 s |
| Exact labels without schema | 1/30 | 0/9 | 3.44 s | 2.66 s | 5.09 s |

All three runs missed every complete calculation. On the percentage request the
label version omitted the percentage amount. A five-case CPU probe repeated the
mistake. A 160-token reasoning budget still missed it and took 20.02 seconds.
No run justifies live button dispatch. Call times include the first request,
exclude server startup and measure neither UI Automation nor speech latency.
