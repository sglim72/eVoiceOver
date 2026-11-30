#!/usr/bin/env python3
"""PreToolUse(Bash) 훅: DB를 지우거나 덮어쓰는 명령을 막고, 사용자가 직접 실행할 스크립트로 만들어 준다.

- Claude가 실행하려는 Bash 명령이 아래 규칙에 걸리면 실행을 거부(deny)한다.
- 대신 `.claude/db-pending/<시각>.sh`를 만든다. 스크립트는 실행 전에 DB를 저장소 밖(~/.local/share/evoiceover/db-backup/)에 백업하고, 확인(y)을 받은 뒤 원래 명령을 실행한다.
- 사용자는 그 스크립트를 자기 터미널에서 직접 실행한다.

걸리는 명령 (대소문자 무시)
1. `evoiceover revoke-sessions` (세션 전체 삭제)
2. SQL 삭제문(DELETE FROM, DROP, TRUNCATE)을 sqlite3·sqlx·.db 파일과 함께 쓰는 명령
3. `sqlx database drop|reset`, `sqlx migrate revert`
4. rm·unlink·shred·truncate·mv·find -delete 등이 DB 파일(*.db, *.db-wal, *.db-shm)이나 data/ 폴더를 대상으로 할 때
5. `> something.db`처럼 DB 파일을 덮어쓰는 리디렉션, DB 파일로의 cp
6. 저장소 전체를 지우는 rm -r (., *, 저장소 경로), `git clean -x/-X` (무시된 data/까지 지움)

판단이 애매하면 막는 쪽을 택한다. 오탐이면 사용자가 스크립트로 실행하면 된다.
"""

import json
import os
import re
import shlex
import sys
from datetime import datetime

DB_FILE = r"[\w./~-]*\.db(-wal|-shm)?\b"
DATA_DIR = r"(^|[\s'\"=/])(\./)?data(/[\w.*-]*)?/?($|[\s'\";|&])"

RULES = [
    (r"\brevoke-sessions\b", "세션 전체 삭제 (revoke-sessions)"),
    (r"\bsqlx\s+(database\s+(drop|reset)|migrate\s+revert)\b", "sqlx DB 삭제·되돌리기"),
    (r"\bgit\s+clean\b[^;|&]*\s-[a-zA-Z]*[xX]", "git clean -x (무시된 data/ 포함 삭제)"),
]

DESTRUCTIVE_TOOLS = r"\b(rm|unlink|shred|truncate|mv|srm|trash|gio\s+trash)\b"
SQL_DELETE = r"\b(delete\s+from|drop\s+(table|index|view|trigger|database)|truncate\s+table)\b"
SQL_CONTEXT = r"(\bsqlite3?\b|\bsqlx\b|\.db\b|evoiceover\.db|EVO_DB_PATH)"


def reasons_for(cmd: str) -> list[str]:
    found = []
    low = cmd.lower()
    for pattern, why in RULES:
        if re.search(pattern, cmd, re.IGNORECASE):
            found.append(why)

    if re.search(SQL_DELETE, low) and re.search(SQL_CONTEXT, cmd, re.IGNORECASE):
        found.append("SQL 삭제문 (DELETE/DROP/TRUNCATE)")

    # 명령을 ; && || | 단위로 나눠, 삭제 도구가 DB 파일·data 폴더를 건드리는지 본다.
    for part in re.split(r"(?:;|&&|\|\||\||\n)", cmd):
        if re.search(DESTRUCTIVE_TOOLS, part) or re.search(r"\bfind\b.*-delete\b", part):
            if re.search(DB_FILE, part) or re.search(DATA_DIR, part):
                found.append("DB 파일·data 폴더 삭제/이동")
            if re.search(r"\brm\b", part) and re.search(r"\s-[a-zA-Z]*[rR]", part):
                try:
                    args = shlex.split(part)
                except ValueError:
                    args = part.split()
                repo = os.path.basename(os.getcwd().rstrip("/"))
                for a in args:
                    a = a.rstrip("/")
                    if a in (".", "*", "./*", "~", "$HOME", "..") or (repo and a.endswith(repo)):
                        found.append("저장소 전체 삭제 (rm -r)")
                        break
        if re.search(r"\bcp\b", part) and re.search(r"\s" + DB_FILE + r"\s*$", part.strip() + " "):
            # cp의 마지막 인자(대상)가 DB 파일이면 덮어쓰기
            try:
                args = shlex.split(part)
            except ValueError:
                args = part.split()
            if args and re.fullmatch(DB_FILE, args[-1]):
                found.append("DB 파일 덮어쓰기 (cp)")

    if re.search(r"(^|[^>&0-9])>\s*" + DB_FILE, cmd):
        found.append("DB 파일 덮어쓰기 (리디렉션)")

    return list(dict.fromkeys(found))


def write_script(cmd: str, cwd: str, reasons: list[str]) -> str:
    project = os.environ.get("CLAUDE_PROJECT_DIR") or cwd
    pending = os.path.join(project, ".claude", "db-pending")
    os.makedirs(pending, mode=0o700, exist_ok=True)
    stamp = datetime.now().strftime("%Y%m%d-%H%M%S")
    path = os.path.join(pending, f"{stamp}.sh")
    n = 1
    while os.path.exists(path):
        path = os.path.join(pending, f"{stamp}-{n}.sh")
        n += 1

    reason_lines = "\n".join(f"#   - {r}" for r in reasons)
    shown = "\n".join(f"#   {line}" for line in cmd.splitlines())
    script = f"""#!/usr/bin/env bash
# Claude가 실행하려다 DB 보호 훅(.claude/hooks/db-guard.py)에 막힌 명령이다.
# 생성: {datetime.now().isoformat(timespec="seconds")}
# 막힌 이유:
{reason_lines}
# 명령:
{shown}
#
# 실행하면: (1) DB를 ~/.local/share/evoiceover/db-backup/에 백업 → (2) 명령을 보여 주고 확인 → (3) y를 입력하면 실행
set -euo pipefail
cd {shlex.quote(cwd)}

DB="${{EVO_DB_PATH:-{shlex.quote(os.path.join(project, "data", "evoiceover.db"))}}}"
if [[ -f "$DB" ]]; then
  # data/ 폴더째 지우는 명령도 있으므로 백업은 저장소 밖에 둔다.
  BK_DIR="$HOME/.local/share/evoiceover/db-backup"
  mkdir -p "$BK_DIR" && chmod 700 "$BK_DIR"
  BK="$BK_DIR/$(basename "$DB").{stamp}.bak"
  # 서버가 실행 중이어도 안전한 SQLite 온라인 백업 (WAL 내용 포함)
  python3 -I -c 'import sqlite3,sys; s=sqlite3.connect(sys.argv[1]); d=sqlite3.connect(sys.argv[2]); s.backup(d); d.close(); s.close()' "$DB" "$BK"
  chmod 600 "$BK"
  echo "백업: $BK"
else
  echo "DB 파일 없음($DB), 백업 생략"
fi

cat <<'__EVO_CMD__'
----- 실행할 명령 -----
{cmd}
-----------------------
__EVO_CMD__
read -r -p "실행할까요? [y/N] " ans
[[ "$ans" == "y" || "$ans" == "Y" ]] || {{ echo "취소"; exit 1; }}

{cmd}
"""
    with open(path, "w") as f:
        f.write(script)
    os.chmod(path, 0o700)
    return path


def main() -> None:
    try:
        data = json.load(sys.stdin)
    except Exception:
        return
    if data.get("tool_name") != "Bash":
        return
    cmd = (data.get("tool_input") or {}).get("command") or ""
    reasons = reasons_for(cmd)
    if not reasons:
        return
    cwd = data.get("cwd") or os.getcwd()
    path = write_script(cmd, cwd, reasons)
    rel = os.path.relpath(path, cwd) if path.startswith(cwd) else path
    msg = (
        f"DB 보호 훅이 명령을 막았습니다 ({', '.join(reasons)}). "
        f"사용자가 직접 실행할 스크립트를 만들었습니다: {path} "
        "(실행 시 DB 백업 후 확인을 받습니다)."
    )
    print(
        json.dumps(
            {
                "systemMessage": f"DB 보호: 명령 차단 → 직접 실행하려면 터미널에서 {rel}",
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": msg
                    + " 이 명령을 다른 방법으로 다시 실행하거나 우회하지 말고, 사용자에게 스크립트 경로를 알려 주세요.",
                },
            },
            ensure_ascii=False,
        )
    )


if __name__ == "__main__":
    main()
