#!/usr/bin/env bash
# 다른 서버(macOS 등)로 옮기기 위해 DB와 운영 설정을 한 파일로 묶는다. 기존(Linux) 서버에서 실행한다.
#
# 사용법 (저장소 루트에서, 서비스 계정으로):
#   deploy/export-for-migration.sh            ← 연습: 잠깐 멈춰 복사한 뒤 서비스를 다시 켠다
#   deploy/export-for-migration.sh --final    ← 실제 이전: 복사 후 서비스를 끈 채로 두고 자동 시작도 끈다
#                                                (이후 대화가 옛 서버에 쌓이지 않도록)
#
# 결과: ~/evoiceover-migration-<시각>.tar.gz (권한 600)
#   data/evoiceover.db(-wal, -shm)    사용자·세션·대화·신청·관리 설정
#   config/                           ~/.config/evoiceover/ 전체 (google.env, evoiceover.env, 검색기 토큰·CA)
# 비밀 정보와 개인정보가 들어 있다. scp로 새 서버에 직접 옮기고, 가져오기가 끝나면 양쪽에서 지운다.
# 채팅·메일·클라우드 드라이브·저장소에 올리지 않는다. 이 스크립트는 파일 내용을 화면에 출력하지 않는다.
set -euo pipefail

FINAL=0
[[ "${1:-}" == "--final" ]] && FINAL=1
[[ $EUID -ne 0 ]] || { echo "root가 아닌 서비스 계정으로 실행하세요 (sudo는 필요한 곳에서만 묻습니다)." >&2; exit 1; }

DIR="$(cd "$(dirname "$0")/.." && pwd)"
CONF="$HOME/.config/evoiceover"
DB_DIR="$DIR/data"
DB="$DB_DIR/evoiceover.db"
STAMP="$(date +%Y%m%d-%H%M)"
OUT="$HOME/evoiceover-migration-$STAMP.tar.gz"

[[ -f "$DB" ]] || { echo "DB가 없음: $DB (EVO_DB_PATH를 바꿨다면 이 스크립트의 DB 경로를 고치세요)" >&2; exit 1; }
[[ -d "$CONF" ]] || { echo "설정 폴더가 없음: $CONF" >&2; exit 1; }

umask 077
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$WORK/evoiceover-migration/data" "$WORK/evoiceover-migration/config"

# 1. 서비스를 멈춰야 DB가 일관된 상태로 복사된다 (WAL 파일까지 함께 복사)
WAS_ACTIVE=0
if systemctl is-active --quiet evoiceover; then
  WAS_ACTIVE=1
  echo "evoiceover 서비스를 잠시 멈춥니다."
  sudo systemctl stop evoiceover
fi
for f in "$DB" "$DB-wal" "$DB-shm"; do
  [[ -f "$f" ]] && cp -p "$f" "$WORK/evoiceover-migration/data/"
done
cp -p "$CONF"/* "$WORK/evoiceover-migration/config/" 2>/dev/null || true

if [[ $FINAL -eq 1 ]]; then
  sudo systemctl disable evoiceover
  echo "옛 서버의 evoiceover를 끄고 자동 시작을 해제했습니다. (되돌리기: sudo systemctl enable --now evoiceover)"
  echo "도메인(DNS)·공유기 포트포워딩을 새 서버로 바꾼 뒤 옛 서버의 Caddy도 끄세요: sudo systemctl disable --now caddy"
elif [[ $WAS_ACTIVE -eq 1 ]]; then
  sudo systemctl start evoiceover
  echo "evoiceover 서비스를 다시 켰습니다 (연습 모드)."
fi

# 2. 복사본 검사 (원본이 아니라 복사본을 연다). 개수만 출력하고 내용은 출력하지 않는다.
python3 - "$WORK/evoiceover-migration/data/evoiceover.db" <<'PY'
import sqlite3, sys
con = sqlite3.connect(sys.argv[1])
ok = con.execute("PRAGMA integrity_check").fetchone()[0]
counts = {t: con.execute(f"SELECT COUNT(*) FROM {t}").fetchone()[0]
          for t in ("users", "messages", "auth_sessions", "access_requests", "app_settings")}
print("DB 검사:", ok, " ".join(f"{k}={v}" for k, v in counts.items()))
if ok != "ok":
    sys.exit("DB 무결성 검사 실패")
PY

# 3. 묶기 (권한 600)
tar -czf "$OUT" -C "$WORK" evoiceover-migration
chmod 600 "$OUT"
echo
echo "완료: $OUT ($(du -h "$OUT" | cut -f1))"
echo "SHA-256: $(sha256sum "$OUT" | cut -d' ' -f1)"
echo "포함한 설정 파일: $(ls "$WORK/evoiceover-migration/config" | tr '\n' ' ')"
echo
echo "다음: 새 서버로 직접 복사한 뒤 (예: scp \"$OUT\" <계정>@<새 서버>:~/)"
echo "      새 서버에서 deploy/macos/install.sh <도메인> --import ~/$(basename "$OUT")"
echo "      가져오기가 끝나면 양쪽에서 이 파일을 지우세요."
