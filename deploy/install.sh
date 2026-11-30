#!/usr/bin/env bash
# eVoiceOver 외부 접속 설치: systemd 서비스 + Caddy(HTTPS) + 방화벽.
# 사용법 (저장소 루트에서, 서비스를 돌릴 일반 계정으로):
#   deploy/install.sh <도메인>          ← 권장. 필요한 곳에서만 sudo를 부르고 비밀번호를 묻는다
#   sudo deploy/install.sh <도메인>     ← 이것도 된다. SUDO_USER(원래 계정)의 홈과 권한으로 처리한다
# root로 직접 로그인해 실행하는 것은 막는다 (서비스 계정을 알 수 없으므로).
#
# 미리 할 일
#   1. 도메인의 DNS A 레코드 → 공유기의 공인 IP
#   2. 공유기 포트포워딩: TCP 80, 443 → 이 PC (고정 내부 IP)
#   3. cargo build --release
#   4. ~/.config/evoiceover/google.env (GOOGLE_CLIENT_ID, GOOGLE_CLIENT_SECRET, 권한 600)
set -euo pipefail

DOMAIN="${1:?사용법: deploy/install.sh <도메인>}"
if [[ ! "$DOMAIN" =~ ^[A-Za-z0-9.-]+\.[A-Za-z]{2,}$ ]]; then
  echo "도메인 형식이 아님: $DOMAIN" >&2; exit 1
fi
DIR="$(cd "$(dirname "$0")/.." && pwd)"

# 서비스를 돌릴 계정과 그 홈. sudo로 실행해도 root가 아니라 원래 계정을 쓴다.
if [[ $EUID -eq 0 ]]; then
  RUN_USER="${SUDO_USER:-}"
  if [[ -z "$RUN_USER" || "$RUN_USER" == "root" ]]; then
    echo "root로 직접 실행하지 마세요. 일반 계정에서 deploy/install.sh <도메인> 으로 실행하세요." >&2; exit 1
  fi
  SUDO=""
  as_user() { sudo -u "$RUN_USER" -- "$@"; }
else
  RUN_USER="$(id -un)"
  SUDO="sudo"
  as_user() { "$@"; }
fi
RUN_HOME="$(getent passwd "$RUN_USER" | cut -d: -f6)"
[[ -n "$RUN_HOME" && -d "$RUN_HOME" ]] || { echo "$RUN_USER 계정의 홈을 찾을 수 없음" >&2; exit 1; }
CONF="$RUN_HOME/.config/evoiceover"
echo "서비스 계정: $RUN_USER, 설정 폴더: $CONF"

[[ -x "$DIR/target/release/evoiceover" ]] || { echo "먼저 cargo build --release" >&2; exit 1; }
[[ -d "$DIR/models/supertonic-3" ]] || { echo "먼저 scripts/download-models.sh" >&2; exit 1; }
# 내용은 읽지 않고, 그 계정이 읽을 수 있는지만 본다
as_user test -r "$CONF/google.env" || { echo "$CONF/google.env 없음 (또는 $RUN_USER가 읽을 수 없음)" >&2; exit 1; }
as_user mkdir -p "$DIR/data"

# 1. 운영 설정 파일 (없을 때만 만든다. 이미 있으면 그대로 둔다). 소유자는 서비스 계정.
if ! as_user test -f "$CONF/evoiceover.env"; then
  sed "s|__DOMAIN__|$DOMAIN|g" "$DIR/deploy/evoiceover.env.example" \
    | as_user sh -c 'umask 077; cat > "$1"' sh "$CONF/evoiceover.env"
  echo "생성: $CONF/evoiceover.env  ← EVO_ALLOWED_EMAILS를 채운 뒤 서비스를 재시작하세요"
fi

# 2. systemd 서비스
sed -e "s|__USER__|$RUN_USER|g" -e "s|__DIR__|$DIR|g" -e "s|__CONF__|$CONF|g" \
  "$DIR/deploy/evoiceover.service" | $SUDO tee /etc/systemd/system/evoiceover.service > /dev/null

# 3. Caddy
if ! command -v caddy > /dev/null; then
  $SUDO apt-get install -y caddy
fi
if [[ -f /etc/caddy/Caddyfile ]]; then
  $SUDO cp /etc/caddy/Caddyfile "/etc/caddy/Caddyfile.bak.$(date +%Y%m%d%H%M%S)"
fi
sed "s|__DOMAIN__|$DOMAIN|g" "$DIR/deploy/Caddyfile" | $SUDO tee /etc/caddy/Caddyfile > /dev/null
$SUDO caddy validate --config /etc/caddy/Caddyfile --adapter caddyfile

# 4. 방화벽: 80(인증서 발급·HTTPS 이동), 443만 연다. 8080·11434는 열지 않는다
if $SUDO ufw status | grep -q "Status: active"; then
  $SUDO ufw allow 80/tcp
  $SUDO ufw allow 443/tcp
fi

# 5. 기동 (수동으로 켜 둔 서버가 8080을 쓰고 있으면 먼저 끈다)
if ss -ltn | grep -q "127.0.0.1:8080 " && ! systemctl is-active --quiet evoiceover; then
  echo "8080을 쓰는 다른 eVoiceOver가 실행 중입니다. 끈 뒤 다시 실행하세요." >&2; exit 1
fi
$SUDO systemctl daemon-reload
$SUDO systemctl enable --now evoiceover
$SUDO systemctl enable caddy
$SUDO systemctl reload-or-restart caddy

echo
echo "완료. 확인:"
echo "  systemctl status evoiceover caddy"
echo "  curl -sI https://$DOMAIN/health"
echo "Google Cloud 콘솔에 리디렉션 URI 추가: https://$DOMAIN/auth/google/callback"
