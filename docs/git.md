# Git 설정

이 저장소의 Git 규칙, 올리지 않는 파일의 기준, 커밋·배포 전 점검을 정리한다. (2026-11-28 작성, 2026-11-30 갱신)

## 1. 저장소 상태

| 항목 | 값 |
|---|---|
| 기본 브랜치 | `main` |
| 첫 커밋 | `3c900e8` 최초 등록 (2026-11-28, 0~7단계) |
| 두 번째 커밋 | 2026-11-30: 외부 접속 배포, 사용 신청·관리 화면, 날씨, 웹 검색, 현재 시각, 문서 정리 |
| 원격 저장소 | 아직 없음. 비공개 저장소로 올릴 예정 (7장) |

### 함께 받아야 하는 저장소

`Cargo.toml`이 웹 검색기 클라이언트를 경로로 참조한다.

```toml
eaiwebsearch-client = { path = "../eAIWebSearch/clients/rust/eaiwebsearch-client" }
```

그래서 `eAIWebSearch` 저장소를 같은 폴더에 나란히 받아야 빌드된다 (웹 검색을 끄고 써도 마찬가지).

```
~/workspace/
├── eVoiceOver/
└── eAIWebSearch/
```

나중에 두 저장소가 모두 원격에 올라가면 경로 의존을 Git 의존(`git = "…", tag = "…"`)으로 바꿔 버전을 고정하는 것을 검토한다.

## 2. 올리지 않는 파일 (`.gitignore`)

| 제외 대상 | 이유 |
|---|---|
| `/data`, `*.db`, `*.db-wal`, `*.db-shm` | 운영 DB. 사용자·대화 내용과 신청자 이메일이 암호화 없이 들어 있으므로 **절대 올리지 않는다** |
| `.env*`, `*.env` | 비밀 정보. 운영 설정 `evoiceover.env`(이메일, 기상청 키)와 `google.env`(OAuth 클라이언트 ID·보안 비밀번호)는 저장소 밖 `~/.config/evoiceover/`(권한 600)에만 둔다. 예시 `deploy/evoiceover.env.example`만 올린다 |
| `/models` | Supertonic 3 모델. `scripts/download-models.sh`로 다시 받는다 |
| `poc/tts/models/` | PoC용 모델 (약 369 MB) |
| `poc/tts/.venv-*/`, `poc/tts_clone/.venv-*/` | PoC용 Python 가상환경 (수 GB) |
| `poc/tts/out/`, `poc/llm/out/`, `poc/tts_clone/out/` | PoC가 만든 음성 파일과 측정 결과 (목소리 복제 결과에는 참조 녹음에서 나온 목소리가 있다) |
| `__pycache__/`, `*.pyc` | Python 캐시 |
| `/target` | Rust 빌드 결과. 로컬 시험 파일(`target/live/`)도 여기에 둔다 |
| `.claude/settings.local.json`, `.vscode/`, `.idea/`, `*.swp`, `.DS_Store` | 개인 설정, 편집기·OS 파일 |
| `.claude/db-pending/` | DB 보호 훅이 만든 실행 대기 스크립트 (명령 내용이 들어 있음) |

`poc/tts/.gitignore`에도 PoC 폴더 기준으로 같은 규칙(`.venv-*/`, `models/`, `out/`, `__pycache__/`)이 있다.

저장소 밖에 두는 것 (참고): 웹 검색기 토큰·CA 파일(`~/.config/evoiceover/`), 목소리 복제용 참조 녹음(`~/.local/share/evoiceover/voice-refs/`), DB 백업(`~/.local/share/evoiceover/db-backup/`).

## 3. 올리는 파일

| 경로 | 내용 |
|---|---|
| `src/`, `tests/`, `examples/` | 소스, 통합 테스트, `/ws` 명령줄 Client |
| `migrations/` | DB 스키마 (0001~0004) |
| `static/` | 화면 (채팅, 목소리 선택, 사용 신청, 관리) |
| `deploy/` | Caddyfile, systemd 서비스, 운영 설정 예시, 설치 스크립트, macOS용(`deploy/macos/`), 이전용 내보내기 스크립트 ([deploy.md](deploy.md)) |
| `docs/`, `CLAUDE.md`, `README.md` | 문서 |
| `scripts/`, `poc/**/*.py`, `poc/**/*.sh` | 모델 다운로드, 측정·PoC 스크립트 |
| `.claude/settings.json`, `.claude/hooks/db-guard.py` | DB 보호 훅 (6장) |
| `Cargo.toml`, `Cargo.lock` | 실행 프로그램이므로 `Cargo.lock`도 올려 모두가 같은 의존성 버전으로 빌드한다 |

## 4. 비밀 정보 점검

커밋 전에 아래 명령으로 비밀 정보가 섞이지 않았는지 확인한다. 결과가 없어야 정상이다.

```bash
# 비밀 값 패턴 (Google 보안 비밀번호, 세션 쿠키, 개인키, 긴 토큰 할당)
git diff --cached --name-only -z | xargs -0 grep -nE \
  "GOCSPX-|evo_session=[0-9a-f]{20}|BEGIN [A-Z ]*PRIVATE KEY|(TOKEN|SECRET|KEY)=[A-Za-z0-9%+/=_-]{20,}" 2>/dev/null
# 올리면 안 되는 파일
git diff --cached --name-only | grep -E "\.db|\.env$|^data/|^models/|\.token$|\.pem$|\.crt$|/out/|evoiceover-migration"
# 실제 이메일 주소 (예시용 example.com과 테스트용 가짜 주소는 괜찮다)
git diff --cached --name-only -z | xargs -0 grep -noE "[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[a-z]{2,}" 2>/dev/null | grep -v "example\.\|noreply@"
```

- 2026-11-28 점검: 걸린 것은 `tests/auth.rs`의 테스트용 가짜 클라이언트 ID(`test-client.apps.googleusercontent.com`) 하나로, 실제 값이 아니다.
- 실수로 비밀 정보를 커밋했다면 기록에서 지우는 것만으로는 부족하다. 해당 값(Google 보안 비밀번호, 기상청 키, 검색기 토큰 등)을 **즉시 새로 발급**한다.

## 5. 커밋 규칙

- 커밋 메시지는 한국어로, 무엇을 왜 바꿨는지 쓴다.
- 커밋 전에 확인한다.
  ```bash
  cargo fmt
  cargo clippy --all-targets -- -D warnings
  cargo test
  ```
- 프로토콜을 바꾸면 `src/ws.rs`와 `docs/client-protocol.md`를 같은 커밋에서 함께 바꾼다.
- 외부 호출을 늘리거나 설계를 바꾸면 `docs/develop-process.md` 결정 기록에 먼저 남긴다. 단계가 끝나면 진행 현황과 `docs/last-work.md`도 같이 고친다.
- 환경 변수를 추가하면 `src/config.rs`, `deploy/evoiceover.env.example`, `CLAUDE.md`, [deploy.md](deploy.md)를 함께 고친다.

## 6. DB 보호 훅 (`.claude/`)

- `.claude/settings.json`과 `.claude/hooks/db-guard.py`: Claude Code가 DB를 지우거나 덮어쓰는 명령을 실행하려 하면 막고, 대신 `.claude/db-pending/<시각>.sh`를 만든다. 걸리는 규칙은 `db-guard.py` 맨 위 설명에 있다.
- 사용자가 그 스크립트를 터미널에서 직접 실행하면, DB를 `~/.local/share/evoiceover/db-backup/`(저장소 밖, 권한 700)에 백업하고 확인(`y`)을 받은 뒤 원래 명령을 실행한다.
- 막는 쪽으로 판단하므로, 명령 문자열에 해당 표현이 들어가기만 해도 막힌다 (예: 문서를 고치는 셸 명령에 `.db`가 들어간 경우). 오탐이면 생성된 스크립트를 지우면 된다. 그런 파일은 셸 명령 대신 편집 도구로 고친다.

## 7. 원격 저장소에 올리기

```bash
git remote add origin <저장소 주소>
git push -u origin main
```

- **비공개 저장소**로 만든다.
- 올리기 전에 4장의 점검을 저장소 전체에 대해 한 번 더 한다 (`git ls-files -z | xargs -0 grep …`).
- 문서에는 도메인, 내부 IP, 계정 이름, 이메일을 적지 않고 `<도메인>`, `<검색기 IP>`, `<계정>`처럼 쓴다. 공개로 바꾸기 전에는 이 원칙을 다시 확인한다.
- 다른 PC에서 받을 때는 1장대로 `eAIWebSearch`도 나란히 받고, [deploy.md](deploy.md) 3장 절차를 따른다.
