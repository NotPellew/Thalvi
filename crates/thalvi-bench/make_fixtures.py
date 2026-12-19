# /// script
# requires-python = "==3.12.*"
# dependencies = [
#     "piper-tts==1.9.2",  # local TTS that speaks the phrases
#     "soxr==1.2.0",       # resamples Piper's output to Thalvi's 16 kHz
#     "numpy==2.5.5",      # audio buffers and the padding noise
# ]
# ///
"""Speaks every phrase in phrases.json with two local Piper voices per language, into 16 kHz WAVs for thalvi-bench.

    uv run make_fixtures.py OUT_DIR VOICES_DIR

Voices are downloaded once into VOICES_DIR and checked against pinned SHA-256s. Each WAV gets 0.3 s of lead and
1.6 s of trailing near-silence (fixed-seed noise at -72 dBFS, so no recognizer sees exact digital zeros).
"""

import hashlib
import json
import sys
import urllib.request
import wave
from pathlib import Path

import numpy as np
import soxr
from piper import PiperVoice

RATE = 16_000
BASE = "https://huggingface.co/rhasspy/piper-voices/resolve/v1.0.0/"
VOICES = {  # name: (language, folder, SHA-256 of .onnx, SHA-256 of .onnx.json)
    "de_DE-thorsten-medium": ("de", "de/de_DE/thorsten/medium/",
        "7e64762d8e5118bb578f2eea6207e1a35a8e0c30595010b666f983fc87bb7819",
        "974adee790533adb273a1ac88f49027d2a1b8f0f2cf4905954a4791e79264e85"),
    "de_DE-ramona-low": ("de", "de/de_DE/ramona/low/",
        "a1068592532aad8c49bf3d1a01b8749c11d7dba726689ee28ad64e7b627ae4c5",
        "64906ab7a050ac685fa3dcea044baa798f67ed77be164f9c668a69298c6487d2"),
    "en_US-lessac-medium": ("en", "en/en_US/lessac/medium/",
        "5efe09e69902187827af646e1a6e9d269dee769f9877d17b16b1b46eeaaf019f",
        "efe19c417bed055f2d69908248c6ba650fa135bc868b0e6abb3da181dab690a0"),
    "en_US-amy-medium": ("en", "en/en_US/amy/medium/",
        "b3a6e47b57b8c7fbe6a0ce2518161a50f59a9cdd8a50835c02cb02bdd6206c18",
        "95a23eb4d42909d38df73bb9ac7f45f597dbfcde2d1bf9526fdeaf5466977d77"),
}


def fetch(url: str, sha: str, target: Path) -> Path:
    if not target.exists():
        data = urllib.request.urlopen(url, timeout=120).read()
        if hashlib.sha256(data).hexdigest() != sha:
            raise SystemExit(f"{url}: checksum mismatch")
        target.write_bytes(data)
    return target


def main(out: Path, voices_dir: Path) -> None:
    out.mkdir(parents=True, exist_ok=True)
    voices_dir.mkdir(parents=True, exist_ok=True)
    phrases = json.loads((Path(__file__).parent / "phrases.json").read_text(encoding="utf-8"))["phrases"]
    rng = np.random.default_rng(4)
    for name, (lang, folder, onnx_sha, json_sha) in VOICES.items():
        fetch(f"{BASE}{folder}{name}.onnx.json", json_sha, voices_dir / f"{name}.onnx.json")
        voice = PiperVoice.load(str(fetch(f"{BASE}{folder}{name}.onnx", onnx_sha, voices_dir / f"{name}.onnx")))
        for phrase in (p for p in phrases if p["lang"] == lang):
            chunks = list(voice.synthesize(phrase["text"]))
            audio = soxr.resample(np.concatenate([c.audio_float_array for c in chunks]), chunks[0].sample_rate, RATE)
            loud = np.flatnonzero(np.abs(audio) > 10 ** (-50 / 20))
            body = np.concatenate([np.zeros(int(0.3 * RATE)), audio[loud[0] : loud[-1] + 1], np.zeros(int(1.6 * RATE))])
            body += rng.normal(0, 10 ** (-72 / 20), len(body))
            with wave.open(str(out / f"{phrase['id']}@{name}.wav"), "wb") as w:
                w.setnchannels(1)
                w.setsampwidth(2)
                w.setframerate(RATE)
                w.writeframes((np.clip(body, -1, 1) * 32767).astype("<i2").tobytes())
            print(f"{phrase['id']}@{name}: {len(body) / RATE:.2f} s", flush=True)


if __name__ == "__main__":
    if len(sys.argv) != 3:
        raise SystemExit(__doc__)
    main(Path(sys.argv[1]), Path(sys.argv[2]))
