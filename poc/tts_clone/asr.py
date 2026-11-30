"""합성 음성을 SenseVoice(로컬 ASR)로 다시 받아 적어 발음 오류를 대략 확인한다.
  ../tts/.venv-sherpa/bin/python asr.py out/qwen3/*.wav
"""
import glob, os, sys
import numpy as np, sherpa_onnx, soundfile as sf

SV = glob.glob(os.path.join(os.path.dirname(__file__), "..", "tts", "models", "sherpa-onnx-sense-voice-*"))[0]
rec = sherpa_onnx.OfflineRecognizer.from_sense_voice(
    model=os.path.join(SV, "model.int8.onnx"), tokens=os.path.join(SV, "tokens.txt"),
    language="ko", use_itn=False, num_threads=4)
for f in sys.argv[1:]:
    x, sr = sf.read(f, dtype="float32")
    if x.ndim > 1:
        x = x.mean(1)
    if sr != 16000:
        x = np.interp(np.linspace(0, len(x) - 1, int(len(x) * 16000 / sr)), np.arange(len(x)), x).astype(np.float32)
    s = rec.create_stream(); s.accept_waveform(16000, x); rec.decode_stream(s)
    print(f"{os.path.basename(f)}: {s.result.text}")
