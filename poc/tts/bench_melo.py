"""MeloTTS-Korean (PyTorch CPU) 한국어 PoC 벤치마크.

사용법: .venv-melo/bin/python bench_melo.py [--threads N]
"""
import argparse
import os
import threading
import time
import warnings

warnings.filterwarnings("ignore")

import soundfile as sf
import torch
from melo.api import TTS

from sentences import SENTENCES

HERE = os.path.dirname(os.path.abspath(__file__))
OUT_DIR = os.path.join(HERE, "out", "melo")


def synth(tts, text):
    t0 = time.perf_counter()
    wav = tts.tts_to_file(text, tts.hps.data.spk2id["KR"], output_path=None, speed=1.0, quiet=True)
    el = time.perf_counter() - t0
    return wav, el, len(wav) / tts.hps.data.sampling_rate


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--threads", type=int, default=8)
    ap.add_argument("--concurrency", type=int, default=5)
    a = ap.parse_args()
    torch.set_num_threads(a.threads)
    os.makedirs(OUT_DIR, exist_ok=True)

    t0 = time.perf_counter()
    tts = TTS(language="KR", device="cpu")
    print(f"model load: {time.perf_counter() - t0:.2f}s, sr={tts.hps.data.sampling_rate}")
    synth(tts, "준비")  # warm-up

    print(f"\n[single] threads={a.threads}")
    print(f"{'id':<11}{'gen(s)':>8}{'audio(s)':>10}{'RTF':>7}")
    for sid_name, text in SENTENCES:
        wav, el, dur = synth(tts, text)
        sf.write(os.path.join(OUT_DIR, f"{sid_name}.wav"), wav, tts.hps.data.sampling_rate)
        print(f"{sid_name:<11}{el:>8.2f}{dur:>10.2f}{el / dur:>7.3f}")

    # 동시 5건: 하나의 모델을 공유해 스레드 5개에서 동시에 호출 (PyTorch 추론은 GIL을 대부분 해제)
    n = a.concurrency
    text = SENTENCES[2][1]
    results = [None] * n

    def worker(i):
        _, el, dur = synth(tts, text)
        results[i] = (el, dur)

    ths = [threading.Thread(target=worker, args=(i,)) for i in range(n)]
    t0 = time.perf_counter()
    for t in ths:
        t.start()
    for t in ths:
        t.join()
    wall = time.perf_counter() - t0
    els = [r[0] for r in results]
    print(f"\n[concurrent x{n}] shared model, text=ko_long ({results[0][1]:.2f}s audio)")
    print(f"per-request gen: min {min(els):.2f}s / max {max(els):.2f}s, wall {wall:.2f}s")


if __name__ == "__main__":
    main()
