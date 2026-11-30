#!/bin/bash
# macOS launchd에서 eVoiceOver를 실행하는 래퍼. systemd의 EnvironmentFile처럼
# ~/.config/evoiceover/evoiceover.env, google.env를 읽어 환경 변수로 넘긴 뒤 서버를 실행한다.
# 값은 셸로 해석하지 않는다 (KEY=VALUE 한 줄씩, 앞뒤 따옴표만 벗김). 내용은 출력하지 않는다.
set -euo pipefail

CONF="${EVO_CONF_DIR:-$HOME/.config/evoiceover}"
cd "$(dirname "$0")/../.."

load_env() {
  local file="$1" line key value
  [[ -f "$file" ]] || return 0
  while IFS= read -r line || [[ -n "$line" ]]; do
    line="${line%$'\r'}"
    [[ "$line" =~ ^[[:space:]]*(#|$) ]] && continue
    [[ "$line" == *=* ]] || continue
    key="${line%%=*}"; key="${key//[[:space:]]/}"
    value="${line#*=}"
    if [[ "$value" =~ ^\"(.*)\"$ || "$value" =~ ^\'(.*)\'$ ]]; then value="${BASH_REMATCH[1]}"; fi
    [[ "$key" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]] && export "$key=$value"
  done < "$file"
}

load_env "$CONF/evoiceover.env"
load_env "$CONF/google.env"

exec ./target/release/evoiceover
