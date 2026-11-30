"""긴 녹음에서 참조용 구간(기본 10~15초)을 잘라 모노 wav로 저장하고, 그 구간의 문장을 로컬 ASR로 받아 적는다.

  ../tts/.venv-sherpa/bin/python prep_ref.py IN.wav OUT_DIR [--min 10 --max 15]
OUT_DIR/clip.wav, OUT_DIR/clip.txt (chmod 600). 녹음 내용은 출력하지 않는다.
"""
import argparse, glob, os

import numpy as np, sherpa_onnx, soundfile as sf

p = argparse.ArgumentParser()
p.add_argument("inp"); p.add_argument("out_dir")
p.add_argument("--min", type=float, default=10.0); p.add_argument("--max", type=float, default=15.0)
a = p.parse_args()

x, sr = sf.read(a.inp, dtype="float32")
if x.ndim > 1:
    x = x.mean(1)
# 앞쪽 무음은 건너뛴다.
frame = int(sr * 0.02)
rms = np.sqrt(np.convolve(x**2, np.ones(frame) / frame, mode="same"))
thr = max(0.01, float(np.percentile(rms, 20)) * 2)
start = int(np.argmax(rms > thr))
start = max(0, start - int(0.1 * sr))
# min~max 구간에서 가장 조용한 지점에서 자른다 (문장 사이 쉼).
lo, hi = start + int(a.min * sr), min(len(x), start + int(a.max * sr))
win = int(0.25 * sr)
best = min(range(lo, hi - win, frame), key=lambda i: rms[i:i + win].mean())
clip = x[start:best + win // 2]
clip = clip / max(1e-6, float(np.abs(clip).max())) * 0.9

os.makedirs(a.out_dir, exist_ok=True)
out_wav = os.path.join(a.out_dir, "clip.wav")
sf.write(out_wav, clip, sr)

SV = glob.glob(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "tts", "models", "sherpa-onnx-sense-voice-*"))[0]
rec = sherpa_onnx.OfflineRecognizer.from_sense_voice(
    model=os.path.join(SV, "model.int8.onnx"), tokens=os.path.join(SV, "tokens.txt"),
    language="ko", use_itn=False, num_threads=4)
y = np.interp(np.linspace(0, len(clip) - 1, int(len(clip) * 16000 / sr)), np.arange(len(clip)), clip).astype(np.float32)
s = rec.create_stream(); s.accept_waveform(16000, y); rec.decode_stream(s)
out_txt = os.path.join(a.out_dir, "clip.txt")
with open(out_txt, "w") as f:
    f.write(s.result.text.strip() + "\n")
for f in (out_wav, out_txt):
    os.chmod(f, 0o600)
print(f"구간 {start / sr:.2f}s ~ {(start + len(clip)) / sr:.2f}s ({len(clip) / sr:.1f}s), 받아 적은 글자 {len(s.result.text.strip())}자")
