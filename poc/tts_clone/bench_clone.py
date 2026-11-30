"""목소리 복제(Zero-shot) TTS 후보 CPU 측정.

각 후보의 가상환경에서 실행한다 (setup.sh 참고).
  .venv-qwen3/bin/python bench_clone.py qwen3 --ref REF.wav [--ref-text REF.txt]
  .venv-chatterbox/bin/python bench_clone.py chatterbox --ref REF.wav

측정: 모델 적재, 참조 음성 처리(목소리 준비), 문장별 합성 시간·음성 길이·RTF.
--parallel N: 같은 프로세스에서 N개 문장을 동시에 합성해 동시 사용 시 느려지는 정도를 본다.
결과 음성은 out/<engine>/ 에 저장한다 (git 제외). 참조 음성 경로·내용은 출력하지 않는다.
"""

import argparse
import os
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import numpy as np
import soundfile as sf
import torch

# 서버 파이프라인은 textnorm을 거친 문장을 보내므로, 전처리가 끝난 형태로 측정한다.
SENTENCES = [
    ("short", "안녕하세요, 무엇을 도와드릴까요?"),
    ("mid", "오늘 서울의 날씨는 맑고, 낮 최고 기온은 십팔 도로 예상됩니다."),
    ("long", "요청하신 내용을 정리해 보면, 먼저 계정 설정을 확인한 뒤에 결제 수단을 등록하시고, 마지막으로 알림 설정을 변경하시면 됩니다."),
    ("num", "주문 번호 일이삼사오 번은 이천이십육 년 십일 월 이십이 일 오후 세 시 삼십 분에 배송될 예정입니다."),
    ("mix", "이 기능은 에이피아이를 통해 호출되며, 제이슨 형식으로 결과를 반환합니다."),
]


class Qwen3:
    def __init__(self, args):
        from qwen_tts import Qwen3TTSModel

        self.model = Qwen3TTSModel.from_pretrained(
            args.qwen_model, device_map="cpu", dtype=torch.float32
        )
        self.args = args

    def prepare(self, ref, ref_text):
        self.prompt = self.model.create_voice_clone_prompt(
            ref_audio=ref, ref_text=ref_text, x_vector_only_mode=ref_text is None
        )

    def synth(self, text):
        wavs, sr = self.model.generate_voice_clone(
            text=text,
            language="Korean",
            voice_clone_prompt=self.prompt,
            # 끝을 못 내고 계속 생성하는 경우를 막는다 (12.5 토큰/초, 한 글자 최대 약 0.6초).
            max_new_tokens=60 + 8 * len(text),
        )
        return np.asarray(wavs[0], dtype=np.float32), sr


class Chatterbox:
    def __init__(self, args):
        from chatterbox.mtl_tts import ChatterboxMultilingualTTS

        self.model = ChatterboxMultilingualTTS.from_pretrained(device="cpu")  # 문자열이어야 CPU로 적재

    def prepare(self, ref, ref_text):
        self.model.prepare_conditionals(ref)

    def synth(self, text):
        wav = self.model.generate(text, language_id="ko")
        return wav.squeeze(0).cpu().numpy().astype(np.float32), self.model.sr


ENGINES = {"qwen3": Qwen3, "chatterbox": Chatterbox}


def main():
    p = argparse.ArgumentParser()
    p.add_argument("engine", choices=ENGINES)
    p.add_argument("--ref", required=True, help="참조 음성 파일")
    p.add_argument("--ref-text", help="참조 음성에서 말한 문장이 든 텍스트 파일 (qwen3 ICL 모드)")
    p.add_argument("--threads", type=int, default=8)
    p.add_argument("--parallel", type=int, default=1)
    p.add_argument("--only", help="쉼표로 구분한 문장 이름만")
    p.add_argument("--tag", default="", help="출력 파일 이름에 붙일 표시")
    p.add_argument("--qwen-model", default="Qwen/Qwen3-TTS-12Hz-0.6B-Base")
    args = p.parse_args()

    torch.set_num_threads(args.threads)
    torch.manual_seed(0)
    ref_text = Path(args.ref_text).read_text().strip() if args.ref_text else None
    out = Path(__file__).parent / "out" / args.engine
    out.mkdir(parents=True, exist_ok=True)
    os.chmod(out.parent, 0o700)

    t = time.perf_counter()
    eng = ENGINES[args.engine](args)
    print(f"[{args.engine}] 모델 적재 {time.perf_counter() - t:.1f}s, threads={args.threads}")

    t = time.perf_counter()
    eng.prepare(args.ref, ref_text)
    mode = "ICL(참조 문장 사용)" if ref_text else "음성만"
    print(f"목소리 준비 {time.perf_counter() - t:.2f}s ({mode})")

    eng.synth("준비.")  # 첫 호출 지연 제거

    sents = SENTENCES
    if args.only:
        keep = set(args.only.split(","))
        sents = [s for s in SENTENCES if s[0] in keep]

    def run(item):
        name, text = item
        t0 = time.perf_counter()
        wav, sr = eng.synth(text)
        dt = time.perf_counter() - t0
        sf.write(out / f"{name}{args.tag}.wav", wav, sr)
        return name, len(text), dt, len(wav) / sr

    print(f"{'문장':6} {'글자':>4} {'합성(s)':>8} {'음성(s)':>8} {'RTF':>6}")
    if args.parallel == 1:
        results = [run(s) for s in sents]
    else:
        jobs = (sents * args.parallel)[: args.parallel]
        t = time.perf_counter()
        with ThreadPoolExecutor(args.parallel) as ex:
            results = list(ex.map(run, jobs))
        print(f"동시 {args.parallel}개 전체 {time.perf_counter() - t:.1f}s")
    for name, n, dt, dur in results:
        print(f"{name:6} {n:4} {dt:8.2f} {dur:8.2f} {dt / dur:6.2f}")
    sys.stdout.flush()


if __name__ == "__main__":
    main()
