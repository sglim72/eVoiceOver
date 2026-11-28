#!/usr/bin/env bash
# 모델별 동시 요청 지연·VRAM 비교. 사용법: poc/llm/compare_models.sh model1 model2 ...
set -u
PORT=18090
N=${N:-5}
BIN=./target/release/evoiceover
vram(){ rocm-smi --showmeminfo vram 2>/dev/null | awk '/Used/{printf "%.2f\n", $NF/1e9}'; }
unload_all(){ for m in $(curl -s localhost:11434/api/ps | python3 -c "import sys,json;print(' '.join(x['name'] for x in json.load(sys.stdin)['models']))"); do
  curl -s localhost:11434/api/generate -d "{\"model\":\"$m\",\"keep_alive\":0}" >/dev/null; done; sleep 2; }
for MODEL in "$@"; do
  echo "################ $MODEL"
  unload_all
  OLLAMA_MODEL=$MODEL EVO_BIND=127.0.0.1:$PORT $BIN >/dev/null 2>&1 & PID=$!
  sleep 1
  python3 poc/llm/bench_chat.py --url http://127.0.0.1:$PORT -n 1 >/dev/null   # 모델 적재 + 예열
  ( while kill -0 $PID 2>/dev/null; do vram; sleep 0.5; done > /tmp/vram_$$.log ) &
  echo "--- n=1"; python3 poc/llm/bench_chat.py --url http://127.0.0.1:$PORT -n 1
  for r in 1 2 3; do echo "--- n=$N round $r"; python3 poc/llm/bench_chat.py --url http://127.0.0.1:$PORT -n $N; done
  ollama ps | sed -n 2p
  kill $PID; wait $PID 2>/dev/null; sleep 1
  echo "VRAM peak: $(sort -n /tmp/vram_$$.log | tail -1) GB"; rm -f /tmp/vram_$$.log
done
