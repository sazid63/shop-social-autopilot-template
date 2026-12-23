"""Speak each line of a text file with Chatterbox TTS (Resemble AI, MIT) into voice0.wav, voice1.wav ...

Called by the Rust app (src/voice.rs) only when VOICE_ENGINE=chatterbox. Kokoro runs first; its
first clip is passed as --ref so Chatterbox copies that voice (keeps the per-video voice variety).
Install: py -3.11 -m venv .venv ; .venv\\Scripts\\python -m pip install chatterbox-tts
The model (~3 GB) downloads from Hugging Face on the first run.
"""
import argparse
import os
import sys


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--lines", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--ref", default="")
    ap.add_argument("--exaggeration", type=float, default=0.6)
    ap.add_argument("--cfg", type=float, default=0.4)
    a = ap.parse_args()

    import torch
    import torchaudio
    from chatterbox.tts import ChatterboxTTS

    with open(a.lines, encoding="utf-8") as f:
        lines = [l.strip() for l in f.read().splitlines()]
    device = os.environ.get("CHATTERBOX_DEVICE") or ("cuda" if torch.cuda.is_available() else "cpu")
    model = ChatterboxTTS.from_pretrained(device=device)
    ref = a.ref if a.ref and os.path.exists(a.ref) else None
    for i, text in enumerate(lines):
        if not text:
            print(f"line {i + 1} is empty", file=sys.stderr)
            return 2
        wav = model.generate(text, audio_prompt_path=ref, exaggeration=a.exaggeration, cfg_weight=a.cfg)
        torchaudio.save(os.path.join(a.out, f"voice{i}.wav"), wav.cpu(), model.sr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
