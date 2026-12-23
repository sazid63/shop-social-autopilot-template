"""Speak each line of a text file with Kokoro-82M (kokoro-onnx) into voice0.wav, voice1.wav ...

Called by the Rust app (src/voice.rs). Needs Python 3.10-3.13 with: pip install kokoro-onnx
Model files next to this script: kokoro-v1.0.onnx (or the int8 one) and voices-v1.0.bin.
"""
import argparse
import os
import sys
import wave

import numpy as np
from kokoro_onnx import Kokoro


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--model", required=True)
    ap.add_argument("--voices", required=True)
    ap.add_argument("--voice", default="af_heart")
    ap.add_argument("--speed", type=float, default=1.0)
    ap.add_argument("--lines", required=True)
    ap.add_argument("--out", required=True)
    a = ap.parse_args()

    with open(a.lines, encoding="utf-8") as f:
        lines = [l.strip() for l in f.read().splitlines()]
    kokoro = Kokoro(a.model, a.voices)
    for i, text in enumerate(lines):
        if not text:
            print(f"line {i + 1} is empty", file=sys.stderr)
            return 2
        samples, rate = kokoro.create(text, voice=a.voice, speed=a.speed, lang="en-us")
        pcm = (np.clip(np.asarray(samples, dtype=np.float32), -1.0, 1.0) * 32767).astype("<i2")
        with wave.open(os.path.join(a.out, f"voice{i}.wav"), "wb") as w:
            w.setnchannels(1)
            w.setsampwidth(2)
            w.setframerate(int(rate))
            w.writeframes(pcm.tobytes())
    return 0


if __name__ == "__main__":
    sys.exit(main())
