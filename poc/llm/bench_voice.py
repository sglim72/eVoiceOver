"""eVoiceOver /chat/voice 동시 요청 지연 측정 (Python 표준 라이브러리만 사용).

사용법: python3 bench_voice.py [--url http://127.0.0.1:8080] [-n 5] [--rounds 2] [--save DIR]
측정 (클라이언트 기준): 첫 텍스트, 첫 음성 도착 시간(= 5초 목표 대상), 전체 완료 시간.
서버가 done 이벤트로 보내는 timings(첫 토큰/첫 문장/첫 음성)도 함께 출력한다.
TTS대기 = 서버 첫 음성 - 첫 문장 (초). 첫 문장 합성 시간 + TTS 대기열에서 기다린 시간이다.
짧은 문장 합성은 0.3~0.6초이므로, 1초를 크게 넘으면 대기열에서 기다린 것이다.
"""
import argparse
import base64
import json
import os
import threading
import time
import urllib.request

QUESTIONS = [
    "주말에 가볼 만한 서울 근교 여행지를 추천해줘.",
    "비밀번호를 잊어버렸을 때 어떻게 해야 해?",
    "건강한 아침 식사 메뉴를 알려줘.",
    "회의 시간을 잘 관리하는 방법은 뭐야?",
    "택배가 늦게 오면 어디에 문의해야 해?",
]


def make_cookies(n, binary, db_path):
    """사용자 n명의 세션 쿠키를 만든다 (6단계부터 로그인 필요, 동시 요청은 사용자별로 하나만 허용)."""
    import os, subprocess
    env = dict(os.environ)
    if db_path:
        env["EVO_DB_PATH"] = db_path
    return [
        subprocess.run([binary, "create-session", f"bench-{i}"], env=env, check=True,
                       capture_output=True, text=True).stdout.strip()
        for i in range(n)
    ]


def run(url, i, out, save, cookie="", model=None):
    req_body = {"message": QUESTIONS[i % len(QUESTIONS)]}
    if model:
        req_body["model"] = model
    body = json.dumps(req_body).encode()
    req = urllib.request.Request(f"{url}/chat/voice", data=body, headers={"content-type": "application/json", "cookie": cookie})
    t0 = time.perf_counter()
    first_text = first_audio = None
    seqs, audio_secs, server = [], 0.0, {}
    event = None
    with urllib.request.urlopen(req, timeout=300) as res:
        for raw in res:
            line = raw.decode().rstrip("\n")
            if line.startswith("event: "):
                event = line[7:]
                continue
            if not line.startswith("data: "):
                continue
            data = json.loads(line[6:])
            now = time.perf_counter() - t0
            if event == "delta" and first_text is None:
                first_text = now
            elif event == "audio":
                first_audio = first_audio if first_audio is not None else now
                seqs.append(data["seq"])
                audio_secs += data["duration_ms"] / 1000
                if save:
                    os.makedirs(save, exist_ok=True)
                    with open(os.path.join(save, f"q{i}_s{data['seq']:02d}.wav"), "wb") as f:
                        f.write(base64.b64decode(data["wav_base64"]))
            elif event == "done":
                server = data["timings"]
            elif event == "error":
                out[i] = {"error": data}
                return
    out[i] = {
        "first_text": first_text,
        "first_audio": first_audio,
        "total": time.perf_counter() - t0,
        "ordered": seqs == sorted(seqs),
        "sentences": len(seqs),
        "audio_secs": audio_secs,
        "server": server,
    }


def tts_wait(server):
    """서버 기준 첫 문장 완성 → 첫 음성 (초). 값이 없으면 None."""
    a, s = server.get("first_audio_ms"), server.get("first_sentence_ms")
    return (a - s) / 1000 if a is not None and s is not None else None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", default="http://127.0.0.1:8080")
    ap.add_argument("-n", type=int, default=5)
    ap.add_argument("--rounds", type=int, default=1)
    ap.add_argument("--save", default=None, help="첫 라운드 음성을 저장할 디렉터리")
    ap.add_argument("--bin", default="./target/release/evoiceover", help="세션 생성에 쓸 서버 바이너리")
    ap.add_argument("--db", default=None, help="서버와 같은 EVO_DB_PATH (기본: 환경 변수 또는 data/evoiceover.db)")
    ap.add_argument("--model", default=None, help="사용할 모델 (서버 허용 목록 안, 기본: 서버 기본 모델)")
    a = ap.parse_args()
    cookies = make_cookies(a.n, a.bin, a.db)
    worst = 0.0
    worst_wait = 0.0
    for r in range(a.rounds):
        out = [None] * a.n
        ths = [threading.Thread(target=run, args=(a.url, i, out, a.save if r == 0 else None, cookies[i], a.model)) for i in range(a.n)]
        [t.start() for t in ths]
        [t.join() for t in ths]
        print(f"--- n={a.n} round {r + 1}")
        print(f"{'#':<3}{'첫텍스트':>8}{'첫음성':>8}{'TTS대기':>8}{'전체':>7}{'문장':>5}{'음성길이':>8}  서버(첫토큰/첫문장/첫음성 ms)  순서")
        for i, o in enumerate(out):
            if "error" in o:
                print(f"{i:<3}ERROR {o['error']}")
                continue
            s = o["server"]
            worst = max(worst, o["first_audio"] or 0)
            wait = tts_wait(s)
            worst_wait = max(worst_wait, wait or 0)
            wait_txt = f"{wait:>8.2f}" if wait is not None else f"{'-':>8}"
            print(f"{i:<3}{o['first_text']:>8.2f}{o['first_audio']:>8.2f}{wait_txt}{o['total']:>7.2f}{o['sentences']:>5}{o['audio_secs']:>8.1f}"
                  f"  {s.get('first_token_ms')}/{s.get('first_sentence_ms')}/{s.get('first_audio_ms')}"
                  f"  {'OK' if o['ordered'] else 'NG'}")
    print(f"=== 최악 TTS대기: {worst_wait:.2f}s (서버 첫 문장 완성 → 첫 음성)")
    print(f"=== 최악 첫 음성: {worst:.2f}s (목표 5s 이내: {'충족' if worst <= 5 else '미달'})")


if __name__ == "__main__":
    main()
