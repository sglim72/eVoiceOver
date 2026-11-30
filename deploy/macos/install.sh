#!/bin/bash
# eVoiceOver macOS 설치: Homebrew(Caddy, Ollama, Rust) + launchd 서비스 3개 + (선택) 옛 서버 DB·설정 가져오기.
# Linux의 deploy/install.sh(systemd·apt·ufw)에 해당한다. macOS 기본 bash 3.2에서 동작하도록 쓴다.
#
# 사용법 (저장소 루트에서, 서비스를 돌릴 일반 계정으로. 필요한 곳에서만 sudo 비밀번호를 묻는다):
#   deploy/macos/install.sh <도메인>                                   ← 새로 설치
#   deploy/macos/install.sh <도메인> --import ~/evoiceover-migration-….tar.gz
#                                                                       ← 옛 서버의 DB·설정을 가져와 설치
# 다시 실행해도 된다 (이미 있는 DB·설정 파일은 덮어쓰지 않고, 서비스는 새 설정으로 다시 띄운다).
#
# 미리 할 일
#   - Xcode Command Line Tools (xcode-select --install), Homebrew (https://brew.sh)
#   - 이 저장소와 eAIWebSearch 저장소를 같은 폴더에 나란히 받기 (빌드에 필요)
#   - --import 없이 새로 설치하면 ~/.config/evoiceover/google.env (GOOGLE_CLIENT_ID, GOOGLE_CLIENT_SECRET, 권한 600)
set -euo pipefail

usage() { echo "사용법: deploy/macos/install.sh <도메인> [--import <묶음.tar.gz>]" >&2; exit 1; }
DOMAIN="${1:-}"; [[ -n "$DOMAIN" ]] || usage
BUNDLE=""
if [[ "${2:-}" == "--import" ]]; then BUNDLE="${3:-}"; [[ -f "$BUNDLE" ]] || { echo "묶음 파일이 없음: $BUNDLE" >&2; exit 1; }
elif [[ -n "${2:-}" ]]; then usage; fi
if [[ ! "$DOMAIN" =~ ^[A-Za-z0-9.-]+\.[A-Za-z]{2,}$ ]]; then echo "도메인 형식이 아님: $DOMAIN" >&2; exit 1; fi

[[ "$(uname -s)" == "Darwin" ]] || { echo "macOS 전용입니다. Linux는 deploy/install.sh" >&2; exit 1; }
[[ $EUID -ne 0 ]] || { echo "sudo 없이 서비스 계정으로 실행하세요 (필요한 곳에서만 sudo를 묻습니다)." >&2; exit 1; }

DIR="$(cd "$(dirname "$0")/../.." && pwd)"
RUN_USER="$(id -un)"
CONF="$HOME/.config/evoiceover"
LOGS="$HOME/Library/Logs/evoiceover"
DB="$DIR/data/evoiceover.db"
LD=/Library/LaunchDaemons
step() { echo; echo "== $*"; }
echo "서비스 계정: $RUN_USER, 저장소: $DIR, 설정 폴더: $CONF"

# ---------------------------------------------------------------- 1. 준비물
step "1. 준비물 확인"
xcode-select -p > /dev/null 2>&1 || { echo "Xcode Command Line Tools가 필요합니다: xcode-select --install 후 다시 실행" >&2; exit 1; }
command -v brew > /dev/null || { echo "Homebrew가 필요합니다: https://brew.sh 의 설치 명령을 실행한 뒤 다시 실행" >&2; exit 1; }
[[ -d "$DIR/../eAIWebSearch/clients/rust/eaiwebsearch-client" ]] \
  || { echo "../eAIWebSearch 저장소가 없음. 같은 폴더에 받아 두세요 (docs/git.md 1장)" >&2; exit 1; }
BREW="$(brew --prefix)"
for pkg in caddy ollama; do
  brew list --formula "$pkg" > /dev/null 2>&1 || brew install "$pkg"
done
if ! command -v cargo > /dev/null && [[ ! -x "$HOME/.cargo/bin/cargo" ]]; then brew install rust; fi
export PATH="$HOME/.cargo/bin:$BREW/bin:$PATH"
CADDY="$BREW/bin/caddy"; OLLAMA="$BREW/bin/ollama"
echo "caddy: $("$CADDY" version | cut -d' ' -f1), ollama: $("$OLLAMA" --version 2>/dev/null | tail -1), $(cargo --version)"

if pgrep -xq Ollama; then
  echo "Ollama.app(메뉴 막대 앱)이 실행 중입니다. 11434 포트가 겹치므로 앱을 종료하고" >&2
  echo "시스템 설정 → 일반 → 로그인 항목에서 Ollama를 뺀 뒤 다시 실행하세요 (받아 둔 모델은 그대로 씁니다)." >&2
  exit 1
fi
for p in 80 443 8080; do
  owner="$(lsof -nP -iTCP:$p -sTCP:LISTEN 2>/dev/null | awk 'NR==2{print $1}')"
  if [[ -n "$owner" && "$owner" != caddy && "$owner" != evoiceove* ]]; then
    echo "포트 $p를 다른 프로그램($owner)이 쓰고 있습니다. 끄고 다시 실행하세요." >&2; exit 1
  fi
done

# ---------------------------------------------------------------- 2. 옛 서버 DB·설정 가져오기
umask 077
mkdir -p "$CONF" "$DIR/data" "$LOGS"
chmod 700 "$CONF" "$DIR/data"
if [[ -n "$BUNDLE" ]]; then
  step "2. 옛 서버 DB·설정 가져오기: $BUNDLE"
  TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT
  tar -xzf "$BUNDLE" -C "$TMP"
  SRC="$TMP/evoiceover-migration"
  [[ -f "$SRC/data/evoiceover.db" ]] || { echo "묶음에 DB가 없음 (deploy/export-for-migration.sh로 만든 파일인지 확인)" >&2; exit 1; }

  if [[ -e "$DB" ]]; then
    echo "이미 DB가 있어 가져오지 않습니다: $DB" >&2
    echo "  가져오려면 서비스를 멈추고(sudo launchctl bootout system/local.evoiceover.server) 기존 DB 파일들을 다른 곳으로 옮긴 뒤 다시 실행하세요." >&2
    exit 1
  fi
  cp -p "$SRC"/data/evoiceover.db* "$DIR/data/"
  chmod 600 "$DIR"/data/evoiceover.db*
  echo "DB 검사: $(/usr/bin/sqlite3 "$DB" 'PRAGMA integrity_check;')"
  echo "  $(/usr/bin/sqlite3 "$DB" "SELECT 'users='||(SELECT COUNT(*) FROM users)||' messages='||(SELECT COUNT(*) FROM messages)||' auth_sessions='||(SELECT COUNT(*) FROM auth_sessions)||' access_requests='||(SELECT COUNT(*) FROM access_requests)||' app_settings='||(SELECT COUNT(*) FROM app_settings);")"
  echo "  (옛 서버에서 export할 때 찍힌 개수와 같아야 합니다)"

  for f in "$SRC"/config/*; do
    [[ -e "$f" ]] || continue
    name="$(basename "$f")"
    if [[ -e "$CONF/$name" ]]; then echo "이미 있어 그대로 둠: $CONF/$name"
    else cp -p "$f" "$CONF/$name"; chmod 600 "$CONF/$name"; echo "가져옴: $CONF/$name"; fi
  done
  # 옛 서버(Linux) 홈 경로(/home/<계정>/)를 이 맥의 홈으로 바꾼다 (EAIWS_TOKEN_FILE 등). 값은 출력하지 않는다.
  if [[ -f "$CONF/evoiceover.env" ]] && grep -q '/home/[^/]*/' "$CONF/evoiceover.env"; then
    sed -E "s#/home/[^/]+/#$HOME/#g" "$CONF/evoiceover.env" > "$CONF/evoiceover.env.new"
    mv "$CONF/evoiceover.env.new" "$CONF/evoiceover.env"; chmod 600 "$CONF/evoiceover.env"
    echo "evoiceover.env의 파일 경로를 $HOME 기준으로 바꿨습니다."
  fi
else
  step "2. 가져올 묶음 없음 (새로 설치)"
fi

[[ -f "$CONF/google.env" ]] || { echo "$CONF/google.env 없음. GOOGLE_CLIENT_ID, GOOGLE_CLIENT_SECRET을 넣고(권한 600) 다시 실행" >&2; exit 1; }
if [[ ! -f "$CONF/evoiceover.env" ]]; then
  sed "s|__DOMAIN__|$DOMAIN|g" "$DIR/deploy/evoiceover.env.example" > "$CONF/evoiceover.env"
  chmod 600 "$CONF/evoiceover.env"
  echo "생성: $CONF/evoiceover.env  ← EVO_ALLOWED_EMAILS 등을 채운 뒤 서비스를 다시 시작하세요"
fi
if ! grep -q "^EVO_PUBLIC_URL=https://$DOMAIN\$" "$CONF/evoiceover.env"; then
  echo "주의: evoiceover.env의 EVO_PUBLIC_URL이 https://$DOMAIN 이 아닙니다. 로그인·WebSocket이 그 주소 기준으로 동작합니다."
fi
for key in EAIWS_TOKEN_FILE EAIWS_CA_FILE EAIWS_CLIENT_PEM_FILE; do
  path="$(grep -E "^$key=" "$CONF/evoiceover.env" | head -1 | cut -d= -f2- || true)"
  [[ -z "$path" || -f "$path" ]] || echo "주의: $key 파일이 없음: $path"
done

# ---------------------------------------------------------------- 3. 빌드
step "3. TTS 모델과 빌드 (처음에는 수 분 걸린다)"
"$DIR/scripts/download-models.sh"
(cd "$DIR" && cargo build --release)

# ---------------------------------------------------------------- 4. 서비스 (launchd)
step "4. launchd 서비스 설치"
install_plist() {  # $1 템플릿, $2 라벨, 나머지: sed 치환식
  local tpl="$1" label="$2"; shift 2
  local dst="$LD/$label.plist"
  sed "$@" "$tpl" | sudo tee "$dst" > /dev/null
  sudo chown root:wheel "$dst"; sudo chmod 644 "$dst"
  sudo launchctl bootout "system/$label" 2> /dev/null || true
  sudo launchctl bootstrap system "$dst"
  echo "시작: $label"
}
wait_http() {  # $1 URL, $2 초
  local i
  for ((i = 0; i < $2; i++)); do curl -fsS -o /dev/null "$1" 2> /dev/null && return 0; sleep 1; done
  return 1
}
COMMON=(-e "s|__USER__|$RUN_USER|g" -e "s|__HOME__|$HOME|g" -e "s|__DIR__|$DIR|g")

# Ollama
install_plist "$DIR/deploy/macos/ollama.plist" local.evoiceover.ollama "${COMMON[@]}" -e "s|__OLLAMA__|$OLLAMA|g"
wait_http http://127.0.0.1:11434/api/version 30 || { echo "Ollama가 뜨지 않음: tail $LOGS/ollama.log" >&2; exit 1; }
MODELS="$(grep -E '^OLLAMA_MODEL=' "$CONF/evoiceover.env" | cut -d= -f2- || true)"; MODELS="${MODELS:-gemma4:e4b}"
if [[ -f "$DB" ]]; then
  ADMIN_MODEL="$(/usr/bin/sqlite3 -readonly "$DB" "SELECT value FROM app_settings WHERE key='chat_model';" 2> /dev/null || true)"
  [[ -n "$ADMIN_MODEL" && "$ADMIN_MODEL" != "$MODELS" ]] && MODELS="$MODELS $ADMIN_MODEL"
fi
for m in $MODELS; do
  if "$OLLAMA" list | awk 'NR>1{print $1}' | grep -qx "$m"; then echo "모델 있음: $m"
  else echo "모델 받기: $m"; "$OLLAMA" pull "$m"; fi
done

# eVoiceOver
chmod +x "$DIR/deploy/macos/run.sh"
install_plist "$DIR/deploy/macos/evoiceover.plist" local.evoiceover.server "${COMMON[@]}"
wait_http http://127.0.0.1:8080/health 90 || { echo "eVoiceOver가 뜨지 않음: tail -50 $LOGS/server.log" >&2; exit 1; }
echo "eVoiceOver /health 정상"

# Caddy
CADDYFILE="$BREW/etc/Caddyfile"
mkdir -p "$BREW/etc"
[[ -f "$CADDYFILE" ]] && cp "$CADDYFILE" "$CADDYFILE.bak.$(date +%Y%m%d%H%M%S)"
sed "s|__DOMAIN__|$DOMAIN|g" "$DIR/deploy/Caddyfile" > "$CADDYFILE"
chmod 644 "$CADDYFILE"
"$CADDY" validate --config "$CADDYFILE" --adapter caddyfile > /dev/null
brew services stop caddy > /dev/null 2>&1 || true   # brew 서비스로 띄운 Caddy가 있으면 끈다
install_plist "$DIR/deploy/macos/caddy.plist" local.evoiceover.caddy "${COMMON[@]}" \
  -e "s|__CADDY__|$CADDY|g" -e "s|__CADDYFILE__|$CADDYFILE|g"

# ---------------------------------------------------------------- 5. 방화벽·절전
step "5. 방화벽·절전 설정"
FW=/usr/libexec/ApplicationFirewall/socketfilterfw
if sudo "$FW" --getglobalstate | grep -q "State = [12]"; then
  # 방화벽은 심볼릭 링크가 아닌 실제 실행 파일 경로로 등록해야 한다
  REAL_CADDY="$(/usr/bin/python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$CADDY")"
  sudo "$FW" --add "$REAL_CADDY" > /dev/null; sudo "$FW" --unblockapp "$REAL_CADDY" > /dev/null
  echo "방화벽: Caddy 수신 허용 ($REAL_CADDY). 8080·11434는 127.0.0.1에만 열려 있다"
else
  echo "방화벽 꺼져 있음 (8080·11434는 127.0.0.1에만 열려 있다)"
fi
# 서버이므로 잠자기를 끄고, 정전 후 자동으로 켜지게 한다 (지원하는 기종만)
sudo pmset -a sleep 0 disksleep 0
sudo pmset -a autorestart 1 2> /dev/null || true
echo "잠자기 끔"
if fdesetup status 2> /dev/null | grep -q "is On"; then
  echo "주의: FileVault가 켜져 있어 재부팅 후 누군가 로그인(또는 sudo fdesetup authrestart)해야 디스크가 풀리고 서비스가 시작됩니다."
fi

# ---------------------------------------------------------------- 6. 마무리
step "완료"
IP="$(ipconfig getifaddr en0 2> /dev/null || ipconfig getifaddr en1 2> /dev/null || echo '?')"
cat << EOF
서비스: local.evoiceover.{ollama,server,caddy} (/Library/LaunchDaemons, 부팅 시 자동 시작)
로그:   tail -f $LOGS/server.log   (caddy.log, ollama.log)
재시작: sudo launchctl kickstart -k system/local.evoiceover.server

남은 일
  1. 공유기: 이 맥에 고정 내부 IP($IP)를 주고 TCP 80·443 포트포워딩을 이 맥으로 바꾼다
     (도메인이 공유기의 공인 IP를 가리키면 DNS는 그대로. 회선이 바뀌면 A 레코드 수정)
  2. 웹 검색기 서버의 EAIWS_ALLOWED_CLIENTS에 이 맥의 IP($IP)를 추가한다
  3. 확인: curl -sI https://$DOMAIN/health → 200, 외부 회선으로 로그인·음성 확인
  4. --import로 가져왔다면 묶음 파일을 지운다 (이 맥과 옛 서버 모두): rm $BUNDLE
EOF
