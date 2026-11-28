"""생성된 음성을 SenseVoice ASR로 되돌려 원문과 비교 (발음 정확도 대리 지표).

사용법: .venv-sherpa/bin/python asr_check.py out/supertonic out/melo
"""
import glob
import os
import sys

import numpy as np
import sherpa_onnx
import soundfile as sf

from sentences import SENTENCES

HERE = os.path.dirname(os.path.abspath(__file__))
SV = glob.glob(os.path.join(HERE, "models", "sherpa-onnx-sense-voice-*"))[0]


def resample(x, sr, target=16000):
    if sr == target:
        return x
    n = int(len(x) * target / sr)
    return np.interp(np.linspace(0, len(x) - 1, n), np.arange(len(x)), x).astype(np.float32)


def main():
    rec = sherpa_onnx.OfflineRecognizer.from_sense_voice(
        model=os.path.join(SV, "model.int8.onnx"),
        tokens=os.path.join(SV, "tokens.txt"),
        language="ko",
        use_itn=True,
        num_threads=4,
    )
    texts = dict(SENTENCES)
    for d in sys.argv[1:]:
        print(f"\n=== {d}")
        for sid_name, _ in SENTENCES:
            f = sorted(glob.glob(os.path.join(HERE, d, f"{sid_name}*.wav")))
            if not f:
                continue
            x, sr = sf.read(f[0], dtype="float32")
            s = rec.create_stream()
            s.accept_waveform(16000, resample(x, sr))
            rec.decode_stream(s)
            print(f"[{sid_name}]\n  원문: {texts[sid_name]}\n  인식: {s.result.text}")


if __name__ == "__main__":
    main()
