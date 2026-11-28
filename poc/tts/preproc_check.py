"""영문/숫자를 한글 발음으로 전처리했을 때 Supertonic 출력이 개선되는지 확인."""
import os
import soundfile as sf
import bench_supertonic as b
import asr_check as a
import sherpa_onnx

PRE = [
    ("pre_num", "주문 번호 일이삼사오번은 2026년 11월 22일 오후 3시 30분에 배송될 예정입니다."),
    ("pre_word", "이 기능은 에이피아이를 통해 호출되며, 제이슨 형식으로 결과를 반환합니다."),
    ("pre_phrase", "러스트 언어로 작성된 서버가 올라마에 요청을 보내고 응답을 스트림 방식으로 받습니다."),
    ("pre_brand", "구글 크롬이나 마이크로소프트 엣지 브라우저에서 접속해 주세요."),
]
out = os.path.join(b.HERE, "out", "supertonic_pre"); os.makedirs(out, exist_ok=True)
tts = b.make_tts(8); g = b.gen_cfg(0, 5)
rec = sherpa_onnx.OfflineRecognizer.from_sense_voice(model=os.path.join(a.SV, "model.int8.onnx"), tokens=os.path.join(a.SV, "tokens.txt"), language="ko", use_itn=True, num_threads=4)
for name, text in PRE:
    audio, el, dur = b.synth(tts, text, g)
    sf.write(os.path.join(out, f"{name}.wav"), audio.samples, audio.sample_rate)
    s = rec.create_stream(); s.accept_waveform(16000, a.resample(audio.samples, audio.sample_rate)); rec.decode_stream(s)
    print(f"[{name}]\n  입력: {text}\n  인식: {s.result.text}")
