# Recognition

Turning speech into text: on-device models, speech servers and the word list.

- **Local recognition in the desktop app.** `stt.engine: local` runs a catalog model on `ort`, picked in Settings from one Model drop-down on the On this computer row, with no language filter; a pick is downloaded, or its folder checked, before it is saved, so captures keep the old model meanwhile and the latest pick wins. The models: Nemotron Streaming (0.6B, 160 ms, default), Nemotron Unified (0.6B, buffered) or Parakeet TDT v3 (0.6B, offline, re-read every 160 ms with 0.8 s of silence after it). Why: offline; a model is listed for a real trade-off, not only for the fewest errors; word errors on
  LibriSpeech and the developer's takes 3.46/7.14% and 3.03/6.35%, Unified also 8.38% German, 7.09% Spanish; Parakeet about 0.15× real time against Unified's 1×, at 2.33/4.76% (Unified 2.25/4.76% on those clips), 12.44% German, 7.95% Spanish. Rejected: Moonshine (7.4%), Zipformer
  (28%), Nemotron 3.5 (15%), the 80 and 560 ms exports (no real choice; 3.62 and 3.46% on LibriSpeech). Settings warns before switching to a model if its catalog CPU factor is 0.5× real time or higher and the model will run on the CPU, including GPU fallback. The estimate uses measured model classes: Streaming 0.22×, Unified 1× and Parakeet 0.15× on CPU. Unified's approximate 0.2× GPU factor uses #282's partial-lag median as a proxy.
- **On-device recognition stops three seconds behind the microphone.** The capture ends with the model's name once
  the oldest frame the model has not processed is 3 s old, and the metrics record `cant_keep_up` with that lag. Why:
  past 3 s the words come too late to correct what is on screen, and an unbounded backlog once left the app
  unresponsive for 15 minutes on a 4-CPU VM (#455). Rejected: carrying on late and only saying so, which keeps the backlog.
- **A can't-keep-up failure offers Parakeet TDT v3 as the lighter model.** The offer shows on the notice and in the
  tray only while the active on-device choice is Nemotron Streaming or Unified; with Parakeet, a folder, Whisper or a
  server live, the notice points to a server recognizer. Why: Parakeet costs about 0.15× real time against Unified's 1×.
  Rejected: offering every other model, or ranking them by measured speed.
- **Experimental Whisper Turbo in an app-owned whisper.cpp helper.** On this computer also offers Whisper Turbo on the CPU or a Vulkan GPU: pinned Turbo q5_0 and Silero VAD 6.2.0 (MIT) download like the catalog, and the packaged whisper.cpp d1be6fde server runs on loopback per backend with VAD (400 ms pad), timestamps, `-bo 1` and `-nlp`, gets each finished capture, sends a non-empty word list as `prompt` with `vad=true` per call, and is restarted when one is cancelled mid-request. Both helper builds carry `whisper-helper.patch` for #723 until whisper.cpp fixes the timestamp jump (ggml-org/whisper.cpp#4062). The jump stops at a later Silero speech span in the same window and skips to the next window when there is no such span. On Vulkan, text previews while the user speaks (re-read once 0.8 s of new audio has come and the last preview answered; only the final is delivered), and every preview detects the language, which the final transcription of that capture reuses (the latest one detected). The CPU shows none.
  Why: the app never loads Vulkan, so a missing driver fails only that choice; an empty overlay hid what was being heard (#482), and a CPU read takes as long as the speech; on 40 FLEURS clips 4.3% German, 5.0% English errors, f16 no better; without VAD silence became "Thank you.", without timestamps a sentence after 30 s vanished; `language=auto` runs whisper.cpp's encoder twice, so a final call with a known language, `-nlp` and `-bo 1` cut 11 s Radeon 8060S Vulkan calls from ~637 to ~403 ms (ROCm ~659 to ~370 ms); a dropped request held the next one ~5 s on the CPU; per the 2026-11-23 decision to send the word list everywhere (superseding #381), on the real CPU helper the list fixed "QEN 3.8." → "Qwen, Qwen3.8" while per-call VAD kept 5 s silence and 5 s pink noise empty with a 10-entry list (VAD off echoed "Q1"; Vulkan unmeasured).
  Rejected: linking whisper.cpp into the app, one binary for both (it needs vulkan-1.dll even on the CPU), transcribe.cpp (untested), a device picker, cross-capture language locking (breaks EN/DE switching), locking from the first preview (judged on as little as 1 s of audio).
- **Whole-clip recognizers get no call without voice.** A buffered capture sends no frames until three 80 ms frames (240 ms) pass the normal WebRTC voice detector, fresh each capture, keeping only the last 2 s of leading silence before voice; a result equal to a subset of a two-entry word list after folding case, punctuation and separators and a fixed trailing subtitle credit are dropped, each recorded by rule without the text.
  Why: real speech at −40 dBFS peak passes where −30 dBFS room noise stays out; a silent hold could paste "Thank you." or the word list and would otherwise retain about 110 MiB an hour before voice.
  Rejected: the strict detector (missed quiet speech and let adapted noise through on the next capture), an unbounded silent lead, filtering only after the call.
- **Self-hosted recognition speaks Meta's ASR protocol.** `speech/asr` serves Nemotron unified ASR
  0.6B (NeMo, buffered, 0.56 s lookahead, language detected) as a realtime speech entry. Why: the app
  already speaks it; 5.8–6.6% word errors on the developer's takes (Meta-free, en/de/es), fits on an
  8 GB RTX 2080. Rejected: Voxtral 4B Realtime (too big), Nemotron 3.5 streaming (15%), Qwen3-ASR (2 s chunks).
- **The desktop connects to its recognizer itself, from a list of speech servers.** `stt.entries` holds realtime
  ASR, OpenAI-compatible buffered transcription (request kind Transcriptions or Chat with audio, optional language) and on-device entries; one live entry is active.
  Why: switch recognizers with one click, no config edit or restart, and no ranking to manage. Rejected: one setting per recognizer, a silent fallback between entries, several live entries, first-answer-wins races (#228).
- **A fresh install recognizes on this computer.** With no `stt.entries` the one active entry is On this computer
  with Nemotron Streaming; the first start writes the defaults, opens Settings on Recognition and downloads the model.
  Why: the packaged app ships no server. Rejected: a setup wizard, waiting for a click before downloading.
- **The self-hosted recognizer computes in fp32.** Why: in fp16 its encoder overflows to NaN, decoded as `⁇`,
  when speech follows seconds of digital silence (#220); fp32 takes 1.25 GB more VRAM (7.7 of 8 GB beside TTS)
  and about 2 ms more per step on the RTX 2080. Rejected: bfloat16 (Turing has none), filling silence with
  noise (rescued one stretch of two), restarting streams.
- **The word list goes to every transcription path whose protocol can carry it.** When `stt.phrases` is non-empty, it goes to on-device boosting, direct realtime or `phraseBoosting` servers, OpenAI-compatible uploads (as `, `-joined `prompt` or chat system message), Meta `/asr/transcribe` uploads (as `keywords` in `request`), and the Whisper Turbo helper (`prompt` with `vad=true`); empty sends nothing extra.
  Why: owner decision of 2026-11-23 so a word added in Settings works whichever path runs; phrase replacements complement the hint by correcting recurring mistakes in the final text. NeMo boosting fixed "Cybrex2" with no new errors; on "Qwen. Qwen 3.8." (2026-11-23), Qwen3-ASR-1.7B on Cybrex2 went from "Quen. Quen 3.8." to "Qwen. Qwen 3.8." with `prompt`, and Meta `muse-voice-transcribe-1.0` returned "Qwen Qwen 3.8" with `keywords`.
  Rejected: a flat logit bonus (no fix, stray tokens in silence).
- **Local boosting fuses NeMo's phrase tree into the greedy search at alpha 2.** Why: "Cybrex2", digit
  and all, in 8 of 8 dictations, no new errors on 48 takes with a two-entry list, about 1 ms more per
  step. Rejected: a beam of 4 (0 of 8 at alpha 1, twice the step time), NeMo's alpha 1 (0 of 8).
- **ONNX Runtime from ort's prebuilt binaries, linked in.** Its WebGPU build also needs
  `libwebgpu_dawn.so` beside the executable on Linux (rpath `$ORIGIN`, shipped in the AppImage) and
  `webgpu_dawn.dll` + `dxcompiler.dll` beside the executable on Windows (shipped in NSIS, built with MSVC 14.50+ on `windows-2025-vs2026`). Why: one way
  to provide it. Rejected: a system or bundled dynamic ONNX Runtime (a version and a file per OS).
- **WebGPU for on-device recognition, discrete GPUs and AMD Strix Halo.** Linux and Windows run Nemotron Unified's fp16 encoder on
  discrete GPUs and AMD Strix Halo (`0x1002:0x1586`, Radeon 8050S/8060S) with one intra-op thread and `session.intra_op.allow_spinning=0`, else on the CPU with the reason in Settings, also until its 1.3 GB are downloaded; queued steps on the buffered encoder coalesce into one pass (up to 8 steps / 1.28 s), queued tail frames fuse with end-of-input into one pass, mid-pause endpoint checks reuse the last encoded right context on CPU, and the tiny 1×1 decoder/joiner and other models
  stay on the CPU. Why: Linux RTX 5070 Ti partial lag p50 73 → 32 ms; Windows Radeon 8060S D3D12 steady-state encoder 190 → 86 ms (cosine parity 0.958–0.989, 0 NaNs), while `intra=16` with spinning cost ~13 ms/step competing for Strix Halo's shared TDP, coalescing prevents cold-start GPU clock ramp-ups (240–375 ms) from snowballing lag, avoiding extra buffered GPU passes eliminates ~310 ms mid-pause spikes (662 vs 351 ms) and second release passes (120–350 ms), and decoder/joiner were 6–8× faster on CPU (0.45/0.17 ms vs 3.84/1.01 ms on WebGPU). Rejected: CUDA (NVIDIA only, 1.65 GiB, wrong fp16 in #282), DirectML (corrupt fp16 output on Radeon 8060S: cosine 0.41–0.68), ordinary integrated GPUs.
- **Model files checked once, on download.** A pinned model file must match its SHA-256 as it is
  downloaded; a file already on disk counts as intact when it has the pinned size, else it is replaced.
  Why: hashing 0.6–1.9 GB on every load made switching back to a model take 11–20 s (#494).
  Rejected: hashing on every load; trusting a file of the wrong size.
- **A dictation waits for a model that is loading, not for one that is downloading.** On this computer the
  capture waits with no limit while the model is read from disk, and fails at once with the percent once it
  downloads; servers keep the 8 s limit. Why: a read takes seconds and ends, a 1.3 GB download takes minutes.
  Rejected: one longer fixed limit for both.
- **One recognizer per capture.** Exactly one live entry is active and its final text goes to local formatting, optional cleanup and delivery. Why: rarely used; the final pass was not noticeably better; one role keeps Settings to a single pick. Rejected: extras merged by the chat model and a final pass (both removed by #727).
- **Parakeet hears silence as NeMo pads it, and words only where there was voice.** Each mel bin is normalized over the audio's own frames, and the 0.8 s after it is zero features; a stretch without three 80 ms frames of voice in a row yields no words.
  Why: zero samples in the statistics made clear speech decode empty at some lengths (4 of 1209 cuts; sherpa-onnx and the fp32 export too) and cut the last word when a hold ended on it (21 → 10 errors in 425 words); the new statistics made steady hum read as "Yeah" (31 words on 12 fan sounds, none with the gate), while speech down to −40 dB and single words stay unchanged.
  Rejected: beam search (12–17 empty), the fp32 encoder (more empty), a retry with a longer pad (treats the symptom), any one voiced frame (hum passes it: 8 words).
- **Long dictation repair.** A decoding that commits 24 frames without a token while the voice detector still hears speech
  replays the whole stretch, and the final hears the last eight seconds again from a word boundary, with the silence after it;
  only a stretch up to 9.6 s is heard whole. Why: a windowed encode's frames differ from the stretch's, so the greedy search can
  wander off and emit blanks forever (12 s lost its last sentence), and a whole-stretch final grows past the wait (620 ms at
  30 s, 1.7 s at 64 s), while its last eight seconds cost 75-180 ms and at most one word. Rejected: 32 frames of left context
  and a global mel over the capture (both stall the same way); a longer release wait; a whole-stretch final at every length.
