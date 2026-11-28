"""Supertonic 3 (sherpa-onnx, int8) 한국어 PoC 벤치마크.

사용법: .venv-sherpa/bin/python bench_supertonic.py [--threads N] [--sid S] [--steps K]
"""
import argparse
import glob
import os
import threading
import time

import sherpa_onnx
import soundfile as sf

from sentences import SENTENCES

HERE = os.path.dirname(os.path.abspath(__file__))
MODEL_DIR = glob.glob(os.path.join(HERE, "models", "sherpa-onnx-supertonic-3-*"))[0]
OUT_DIR = os.path.join(HERE, "out", "supertonic")


def make_tts(threads: int) -> sherpa_onnx.OfflineTts:
    m = lambda n: os.path.join(MODEL_DIR, n)
    st = sherpa_onnx.OfflineTtsSupertonicModelConfig(
        duration_predictor=m("duration_predictor.int8.onnx"),
        text_encoder=m("text_encoder.int8.onnx"),
        vector_estimator=m("vector_estimator.int8.onnx"),
        vocoder=m("vocoder.int8.onnx"),
        tts_json=m("tts.json"),
        unicode_indexer=m("unicode_indexer.bin"),
        voice_style=m("voice.bin"),
    )
    cfg = sherpa_onnx.OfflineTtsConfig(
        model=sherpa_onnx.OfflineTtsModelConfig(supertonic=st, num_threads=threads, provider="cpu")
    )
    assert cfg.validate(), "invalid config"
    return sherpa_onnx.OfflineTts(cfg)


def gen_cfg(sid: int, steps: int) -> sherpa_onnx.GenerationConfig:
    g = sherpa_onnx.GenerationConfig()
    g.sid = sid
    g.speed = 1.0
    g.num_steps = steps
    g.extra = {"lang": "ko"}
    return g


def synth(tts, text, g):
    t0 = time.perf_counter()
    audio = tts.generate(text, g)
    el = time.perf_counter() - t0
    dur = len(audio.samples) / audio.sample_rate
    return audio, el, dur


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--threads", type=int, default=4)
    ap.add_argument("--sid", type=int, default=0)
    ap.add_argument("--steps", type=int, default=5)
    ap.add_argument("--concurrency", type=int, default=5)
    a = ap.parse_args()
    os.makedirs(OUT_DIR, exist_ok=True)

    t0 = time.perf_counter()
    tts = make_tts(a.threads)
    print(f"model load: {time.perf_counter() - t0:.2f}s, speakers={tts.num_speakers}, sr={tts.sample_rate}")
    g = gen_cfg(a.sid, a.steps)
    synth(tts, "준비", g)  # warm-up

    print(f"\n[single] threads={a.threads} sid={a.sid} steps={a.steps}")
    print(f"{'id':<11}{'gen(s)':>8}{'audio(s)':>10}{'RTF':>7}")
    for sid_name, text in SENTENCES:
        audio, el, dur = synth(tts, text, g)
        sf.write(os.path.join(OUT_DIR, f"{sid_name}_sid{a.sid}.wav"), audio.samples, audio.sample_rate)
        print(f"{sid_name:<11}{el:>8.2f}{dur:>10.2f}{el / dur:>7.3f}")

    # 동시 사용자 시뮬레이션: 인스턴스 N개를 각 스레드에서 동시에 실행
    n = a.concurrency
    per_threads = max(1, a.threads // n) if a.threads >= n else 1
    insts = [make_tts(per_threads) for _ in range(n)]
    for t in insts:
        synth(t, "준비", g)
    text = SENTENCES[2][1]
    results = [None] * n

    def worker(i):
        _, el, dur = synth(insts[i], text, g)
        results[i] = (el, dur)

    ths = [threading.Thread(target=worker, args=(i,)) for i in range(n)]
    t0 = time.perf_counter()
    for t in ths:
        t.start()
    for t in ths:
        t.join()
    wall = time.perf_counter() - t0
    els = [r[0] for r in results]
    print(f"\n[concurrent x{n}] threads/inst={per_threads} text=ko_long ({results[0][1]:.2f}s audio)")
    print(f"per-request gen: min {min(els):.2f}s / max {max(els):.2f}s, wall {wall:.2f}s")


if __name__ == "__main__":
    main()
