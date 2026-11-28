#!/usr/bin/env bash
# Supertonic 3 (sherpa-onnx int8) 모델을 models/supertonic-3 에 내려받는다.
# 모델 라이선스: OpenRAIL-M (docs/tts-selection.md 참고)
set -euo pipefail
cd "$(dirname "$0")/.."
NAME=sherpa-onnx-supertonic-3-tts-int8-2026-05-11
URL=https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/$NAME.tar.bz2
DEST=models/supertonic-3
if [ -f "$DEST/tts.json" ]; then echo "이미 있음: $DEST"; exit 0; fi
mkdir -p models
TMP=$(mktemp -d); trap 'rm -rf "$TMP"' EXIT
echo "다운로드: $URL"
curl -fL --progress-bar -o "$TMP/model.tar.bz2" "$URL"
# bzip2 명령이 없는 환경도 있어 Python tarfile로 해제한다.
python3 -c "import sys,tarfile; tarfile.open(sys.argv[1],'r:bz2').extractall(sys.argv[2], filter='data')" "$TMP/model.tar.bz2" "$TMP"
mv "$TMP/$NAME" "$DEST"
echo "완료: $DEST"; ls -la "$DEST"
