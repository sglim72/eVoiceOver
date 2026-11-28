"""eVoiceOver /chat 동시 요청 지연 측정 (Python 표준 라이브러리만 사용).

사용법: python3 bench_chat.py [--url http://127.0.0.1:18080] [-n 5]
측정: 첫 토큰까지 시간, 첫 문장 완성까지 시간(TTS 투입 시점), 전체 응답 시간.
"""
import argparse
import json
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
SENTENCE_END = (".", "?", "!", "요", "다")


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


def run(url, i, out, cookie=""):
    body = json.dumps({"message": QUESTIONS[i % len(QUESTIONS)]}).encode()
    req = urllib.request.Request(f"{url}/chat", data=body, headers={"content-type": "application/json", "cookie": cookie})
    t0 = time.perf_counter()
    first = first_sentence = None
    text = ""
    event = None
    with urllib.request.urlopen(req, timeout=300) as res:
        for raw in res:
            line = raw.decode().rstrip("\n")
            if line.startswith("event: "):
                event = line[7:]
            elif line.startswith("data: ") and event == "delta":
                now = time.perf_counter() - t0
                text += json.loads(line[6:])["text"]
                first = first if first is not None else now
                if first_sentence is None and any(p in text for p in (". ", "? ", "! ")):
                    first_sentence = now
            elif line.startswith("data: ") and event == "error":
                out[i] = ("error", line)
                return
    total = time.perf_counter() - t0
    out[i] = (first, first_sentence or total, total, len(text))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", default="http://127.0.0.1:18080")
    ap.add_argument("-n", type=int, default=5)
    ap.add_argument("--bin", default="./target/release/evoiceover", help="세션 생성에 쓸 서버 바이너리")
    ap.add_argument("--db", default=None, help="서버와 같은 EVO_DB_PATH (기본: 환경 변수 또는 data/evoiceover.db)")
    a = ap.parse_args()
    cookies = make_cookies(a.n, a.bin, a.db)
    out = [None] * a.n
    ths = [threading.Thread(target=run, args=(a.url, i, out, cookies[i])) for i in range(a.n)]
    for t in ths:
        t.start()
    for t in ths:
        t.join()
    print(f"{'#':<3}{'첫토큰(s)':>10}{'첫문장(s)':>10}{'전체(s)':>9}{'글자수':>7}")
    for i, r in enumerate(out):
        if r and r[0] == "error":
            print(f"{i:<3}ERROR {r[1]}")
        else:
            print(f"{i:<3}{r[0]:>10.2f}{r[1]:>10.2f}{r[2]:>9.2f}{r[3]:>7}")


if __name__ == "__main__":
    main()
