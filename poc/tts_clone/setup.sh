#!/usr/bin/env bash
# 목소리 복제 TTS 후보 PoC 환경 (CPU 전용 PyTorch). 모델 비교용, Rust 빌드와 무관.
set -euo pipefail
cd "$(dirname "$0")"
CPU_IDX=https://download.pytorch.org/whl/cpu
mk() { # venv 이름, 패키지...
  local v=$1; shift
  [ -d "$v" ] || uv venv -q --python 3.11 "$v"
  VIRTUAL_ENV=$PWD/$v uv pip install -q --index-strategy unsafe-best-match --extra-index-url "$CPU_IDX" "$@"
}
mk .venv-qwen3 torch torchaudio qwen-tts soundfile
mk .venv-chatterbox torch torchaudio chatterbox-tts soundfile "setuptools<81"  # perth 워터마커가 pkg_resources 필요
echo OK
