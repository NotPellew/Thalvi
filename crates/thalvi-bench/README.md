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
final and records every partial transcript with its time. Finals are not partials: a final ends a segment and
only appears in the text that follows it. Like the engine, a session that needs release silence (a realtime
server) is done at its first final after the release, so a server that splits the turn there loses the rest.

The report replays the rule over the recorded partials. A word prefix commits once one more partial agrees with it,
or after it has been unchanged for the quiet timer. The first partial never commits, a lengthened last word
counts as growth, not a revision, and steps at the same instant count as one commit. Unless `--quiet` overrides it, the timer is the proposed heuristic: 1.5x the
median partial interval, rounded up to 0.1 s. Populations are counted separately:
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
- A server reads its key from `THALVI_BENCH_API_KEY`.
- Timing runs need normal CPU priority.

## Results, 2026-12-19

Measured on Linux (AMD Ryzen 7 9800X3D, Ubuntu 26.04.1) under unrelated load (load average 9-13 on 16 threads).
This is not a Windows result and not real voices. Fixtures: 22 phrases x 2 Piper voices = 44, 16 of them with a
spoken correction, played 5 times each. Nemotron Streaming is English-only, so it ran 22 fixtures. Local models are
the int8 exports on CPU. The Qwen3-ASR server is a self-hosted Qwen3-ASR 1.7B fine-tune, reached over the network.
The quiet timer comes from the heuristic: 0.3 s for the local models, 0.5 s for the server.

| | Nemotron Streaming | Nemotron Unified | Qwen3-ASR server |
|---|---:|---:|---:|
| Runs | 110 | 220 | 220 |
| Partial interval p50 | 0.17 s | 0.16 s | 0.32 s |
| Final after endpoint p50 (p10-p90) | 0.13 s (0.09-0.21) | 0.10 s (0.07-0.20) | 0.05 s (0.04-0.08) |
| Runs whose final heard no words | 0 | 5 | 0 |
| Runs whose committed words were revised | 0 | 0 | 115 |
| Corrections whose taken-back object committed early | 40 of 40 | 70 of 80 | 75 of 80 |

Leads are replay-derived estimates, taken over the early commits: medians, with p10-p90 in brackets.

| Recognizer | Milestone | Final has it / early / retracted | Final lacks it / false triggers | Lead vs endpoint | Lead vs final |
|---|---|---:|---:|---:|---:|
| Nemotron Streaming | first actionable | 105 / 100 / 0 | 5 / 0 | 1.42 s (0.20-3.48) | 1.55 s (0.32-3.62) |
| Nemotron Streaming | last scripted | 110 / 105 / 0 | 0 / 0 | 0.38 s (0.21-0.62) | 0.50 s (0.32-0.87) |
| Nemotron Unified | first actionable | 175 / 133 / 0 | 45 / 0 | 2.41 s (-0.07-3.26) | 2.51 s (0.03-3.38) |
| Nemotron Unified | last scripted | 140 / 80 / 0 | 80 / 0 | -0.06 s (-0.12-0.24) | 0.03 s (0.01-0.42) |
| Qwen3-ASR server | first actionable | 195 / 190 / 25 | 25 / 5 | 1.18 s (0.10-3.71) | 1.27 s (0.15-3.77) |
| Qwen3-ASR server | last scripted | 175 / 160 / 10 | 45 / 0 | 0.39 s (0.08-0.68) | 0.43 s (0.13-0.75) |

- **Timer:** with a 0.3 s timer on the Qwen3-ASR server, 177 of 220 runs revised committed words and 35 first
  actions were retracted, against 115 and 25 at 0.5 s. Both Nemotron models only lengthen words.
- **False triggers:** all 5 come from one German fixture. Its partials heard "Schreib dem Team", and its final turned
  that into "Schreik".
- **Corrections:** before a spoken correction, the early rule usually commits the object the speaker takes back. A
  correction has to cancel an early look action.
- **Unified in German:** it often missed the command words; 5 runs ended with no words at all.
- **Known limits:** while it sends the release silence, the bench, like the engine, does not read events, so an event
  in those 10 sends is timed after them. Not measured: Windows, real voices, hesitant speech, an idle CPU, WebGPU,
  Parakeet TDT.
