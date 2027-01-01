# Recognition

Turning speech into text: on-device models, speech servers and the word list.

- **Local recognition in the desktop app.** Settings offers Nemotron Streaming (default), Nemotron Unified and Parakeet TDT v3 without a language filter. A model is downloaded or checked before saving; existing captures keep theirs; the latest pick wins.
  Why: offline choice with distinct speed and accuracy trade-offs. Rejected: Moonshine, Zipformer, Nemotron 3.5 and the 80 and 560 ms exports.
  Settings warns at 0.5× real time or higher when the model will run on CPU, including GPU fallback.
- **On-device recognition stops three seconds behind the microphone.** The capture ends named after the model once
  its oldest unprocessed frame is 3 s old, and the metrics record `cant_keep_up` with that lag. Why:
  later words cannot fix what is on screen; an unbounded backlog once froze the app (#455). Rejected: carrying on late.
- **A can't-keep-up failure offers Parakeet TDT v3 as the lighter model.** The notice and the tray
  offer it only while the on-device choice is Nemotron Streaming or Unified; otherwise it points to a server recognizer.
  Why: Parakeet costs about 0.15× real time against Unified's 1×. Rejected: offering every other model or ranking by speed.
- **Experimental Whisper Turbo in an app-owned whisper.cpp helper.** Separate CPU and Vulkan loopback binaries restart on cancelled requests. Both carry `whisper-helper.patch` for timestamp jumps (#723). Only Vulkan shows previews; the final reuses the capture's latest language or detects its own.
  Why: missing Vulkan driver affects only Vulkan, per-call VAD keeps silence empty, reuse avoids a second encoder pass.
  Rejected: linking whisper.cpp, one binary for both backends, a device picker, locking language from first preview or across captures.
- **Whole-clip recognizers get no call without voice.** A buffered capture sends no frames until three 80 ms frames (240 ms) pass the WebRTC voice detector, fresh per capture, keeping 2 s of leading silence; a subset of a two-entry word list after folding case, punctuation, separators and a fixed credit is dropped, recorded without the text.
  Why: a silent hold could paste "Thank you." or the word list.
  Rejected: the strict detector, an unbounded silent lead, filtering only after the call.
- **Self-hosted recognition speaks Meta's ASR protocol.** `speech/asr` serves Nemotron unified ASR
  0.6B (NeMo, buffered, 0.56 s lookahead, detects language) as a realtime entry. Why: the app speaks it; it fits an 8 GB GPU. Rejected: Voxtral 4B Realtime (too big), Nemotron 3.5 streaming, Qwen3-ASR.
- **Realtime finals may carry per-word confidence.** `speechComplete` takes an optional `words` list of
  `{word, confidence}` per whitespace word; a mismatch or score outside 0–1 is dropped, keeping the text.
  Why: mark least sure words (#1044). Rejected: a handshake flag, a fixed cut-off.
- **The desktop connects to its recognizer itself, from a list of speech servers.** `stt.entries` holds realtime
  ASR, OpenAI-compatible buffered transcription and on-device entries.
  Why: switch recognizers with one click, no restart. Rejected: one setting per recognizer, a silent fallback, several live entries, first-answer-wins races.
- **A fresh install recognizes on this computer.** With no `stt.entries` the one active entry is On this computer
  with Nemotron Streaming; the first start writes the defaults, opens Settings on Speech & spelling and downloads it.
  Why: the packaged app ships no server. Rejected: a setup wizard, waiting for a click.
- **The self-hosted recognizer computes in fp32.** Why: in fp16 its encoder overflows to NaN, decoded as `⁇`,
  after seconds of digital silence (#220). Rejected: bfloat16 (Turing has none), filling silence with noise, restarts.
- **The word list goes to every path that can carry it.** A non-empty `stt.phrases` goes to on-device boosting, direct realtime or `phraseBoosting` servers, OpenAI-compatible uploads (`prompt` or system message), Meta uploads (`keywords`), and the Whisper helper (`prompt`, `vad=true`).
  Why: a word added in Settings works on any path; replacements correct recurring mistakes.
  Rejected: a flat logit bonus (stray tokens in silence).
- **Local boosting fuses NeMo's phrase tree into the greedy search at alpha 2.** Why: the word list and digits came
  through with no new errors on the test takes. Rejected: a beam of 4, NeMo's alpha 1 (both failed the dictations).
- **ONNX Runtime from ort's prebuilt binaries, linked in.** Its WebGPU build also needs
  `libwebgpu_dawn.so` beside the executable on Linux (rpath `$ORIGIN`, in the AppImage) and
  `webgpu_dawn.dll` + `dxcompiler.dll` beside it on Windows (in NSIS). Why: one way to provide it.
  Rejected: a system or bundled dynamic ONNX Runtime (a version and a file per OS).
- **WebGPU for on-device recognition.** Nemotron Unified's fp16 encoder runs on
  discrete GPUs and AMD Strix Halo (`0x1002:0x1586`, Radeon 8050S/8060S) with `shader-f16`, one intra-op thread, `session.intra_op.allow_spinning=0`, else CPU (reason in Settings), also until its 1.3 GB download; queued encoder steps coalesce, tail frames fuse with end, mid-pause checks reuse the last right context; tiny decoder/joiner stay on CPU.
  Why: WebGPU cut encoder lag, many spinning threads cost the shared TDP, and the decoder/joiner run faster on CPU.
  Rejected: CUDA (NVIDIA only), DirectML (corrupt fp16 on Radeon), ordinary integrated GPUs, GPUs without `shader-f16`.
- **Model files checked once, on download.** A pinned model file must match its SHA-256;
  one already on disk counts as intact at the pinned size, else it is replaced.
  Why: hashing on every load made switching back take 11–20 s.
  Rejected: trusting a file of the wrong size.
- **A dictation waits for a model that is loading, not for one that is downloading.** A capture waits
  without limit while the model reads from disk, fails at once with the percent while it downloads; servers keep the 8 s limit. Why: a read takes seconds, a download minutes.
  Rejected: one longer fixed limit for both.
- **Idle models free their memory only when asked.** `stt.unload_after_minutes` after the last use, the speech model and chat child go; next use loads them again.
  Why: the app fell from 1.58 to 0.21 GB, its chat child from 2.24 GB to 0, for a 2.6–3.3 s reload (Nemotron); glibc keeps 0.6 GB without `malloc_trim`.
  Rejected: on by default (an unasked wait); RSS alone in metrics (misses swap).
- **One recognizer per capture.** One live entry is active; its final text goes to local formatting, optional cleanup and delivery. Why: one role keeps Settings to one pick. Rejected: a merged extra and a final pass (#727).
- **Parakeet hears silence as NeMo pads it, and words only where there was voice.** Each mel bin is normalized over the audio's frames; the 0.8 s after it is zero features; a stretch without three voiced 80 ms frames in a row yields none.
  Why: zero samples made clear speech decode empty at some lengths, while the new statistics let steady hum read as words.
  Rejected: beam search, the fp32 encoder, a longer pad, any one voiced frame.
- **Long dictation repair.** A decode committing 24 frames without a token while the voice detector still hears speech
  replays the whole stretch, and the final rehears the last eight seconds from a word boundary, with the silence after it;
  only up to 9.6 s is heard whole. Why: a windowed encode's frames differ from the stretch's, so the greedy search
  emits blanks forever. Rejected: left context and a global mel (both stall too); a whole-stretch final at every length.
- **One contract for every recognizer session.** One table of rows runs against each session on a scripted backend,
  and against `ChosenSession` around each. Why: the engine's tests script a fake, so a wrapper that dropped the
  language went unseen (#1028). Rejected: a test per session; adding the scripted `FakeSession` to the table.
