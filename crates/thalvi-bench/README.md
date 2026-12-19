# thalvi-bench

Measures Thalvi from the spoken command toward its effect. Stage one, the only stage so far: how early partial
transcripts make a command actionable under the stable-prefix rule in
[decisions/desktop-control.md](../../decisions/desktop-control.md). Later stages extend each run past the endpoint,
up to the action's checked effect.

The bench plays 16 kHz fixtures at the microphone's pace, 80 ms per frame, into Thalvi's own recognizer sessions:
`LocalRecognizer` for a local transducer, and `RealtimeRecognizer` (the `thalvi-asr` client) for a realtime server.
The scheduled endpoint comes 0.64 s after the last frame Thalvi's VAD calls speech. There the bench releases the
session the way the engine does: release silence where the session needs it, then end of input. It waits for the
final and records every transcript change with its time.

The report replays the rule over the recorded partials. A word prefix commits once one more partial agrees with it,
or after it has been unchanged for the quiet timer. The first partial never commits, and a lengthened last word
counts as growth, not a revision. Unless `--quiet` overrides it, the timer is the proposed heuristic: 1.5x the
median partial interval, rounded up to 0.1 s. Populations are counted separately:
- runs whose final has the milestone, the early commits among them, and how many of those were later retracted;
- runs whose final lacks the milestone, and the false triggers among them;
- corrections whose taken-back object committed early.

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
- A server reads its key from `THALVI_BENCH_API_KEY`.
- Timing runs need normal CPU priority.

## Results, 2026-12-19

Measured on Linux (AMD Ryzen 7 9800X3D, Ubuntu 26.04.1) under unrelated load (load average 11-28 on 16 threads).
This is not a Windows result and not real voices. Fixtures: 22 phrases x 2 Piper voices = 44, 8 of them with a
spoken correction, played 5 times each. Nemotron Streaming is English-only, so it ran 22 fixtures. Local models are
the int8 exports on CPU. The Qwen3-ASR server is a self-hosted Qwen3-ASR 1.7B fine-tune, reached over the network.
The quiet timer comes from the heuristic: 0.3 s for the local models, 0.5 s for the server.

| | Nemotron Streaming | Nemotron Unified | Qwen3-ASR server |
|---|---:|---:|---:|
| Runs | 110 | 220 | 220 |
| Partial interval p50 | 0.17 s | 0.17 s | 0.32 s |
| Final after endpoint p50 (p10-p90) | 0.16 s (0.11-0.27) | 0.19 s (0.11-0.35) | 0.07 s (0.04-0.09) |
| Runs whose committed words were revised | 0 | 0 | 101 |
| Corrections whose taken-back object committed early | 40 of 40 | 65 of 80 | 75 of 80 |

Leads are replay-derived estimates: medians, with p10-p90 in brackets.

| Recognizer | Milestone | Final has it / early / retracted | Final lacks it / false triggers | Lead vs endpoint | Lead vs final |
|---|---|---:|---:|---:|---:|
| Nemotron Streaming | first actionable | 100 / 95 / 0 | 10 / 0 | 1.64 s (0.21-4.11) | 1.78 s |
| Nemotron Streaming | last scripted | 105 / 100 / 0 | 5 / 0 | 0.38 s (0.20-1.06) | 0.57 s |
| Nemotron Unified | first actionable | 145 / 108 / 0 | 75 / 0 | 1.39 s (-0.14-3.26) | 1.62 s |
| Nemotron Unified | last scripted | 140 / 66 / 0 | 80 / 0 | -0.08 s (-0.27-0.70) | 0.14 s |
| Qwen3-ASR server | first actionable | 180 / 160 / 5 | 40 / 5 | 1.73 s (0.26-3.82) | 1.79 s |
| Qwen3-ASR server | last scripted | 180 / 146 / 5 | 40 / 0 | 0.35 s (0.00-1.11) | 0.41 s |

- **Timer:** with a 0.3 s timer on the Qwen3-ASR server, 168 of 220 runs revised committed words, against 101 at
  0.5 s. Both Nemotron models only lengthen words.
- **False triggers:** all 5 come from one German fixture. Its partials heard "Öffne das Ticket", and its final
  garbled that to "Waffe das Ticket".
- **Corrections:** before a spoken correction, the early rule usually commits the object the speaker takes back. A
  correction has to cancel an early look action.
- **Unified in German:** it often missed the command words; 5 runs ended with no words at all.
- **Not measured:** Windows, real voices, hesitant speech, an idle CPU, WebGPU, Parakeet TDT.
