# 작업 이어가기 메모 (2026-11-30 갱신, 다른 서버로 이어가기 전)

다음 작업을 시작할 때 이 문서를 먼저 읽는다. 상세 근거와 측정값은 [develop-process.md](develop-process.md)의 단계별 결과와 결정 기록에 있다.
작업을 다른 서버에서 이어간다. 새 서버에서 할 일은 2장, 이어서 할 개발은 3장에 있다.

## 1. 현재 위치

| 단계 | 상태 |
|---|---|
| 0~6 | 완료 (요구사항, TTS 선정, 골격, Ollama·TTS 연동, 파이프라인, SQLite + Google 로그인) |
| 7 | 구현 완료. 브라우저 실사용 확인·사용자 반응 수집 중 |
| 8 | 테스트·품질 정비: 미착수 (부하 측정 기록이 완료 조건) |
| 9 | 배포·운영: 진행 중. 외부 접속(HTTPS) 운영 중. 남은 일은 rate limit, DB 백업, Google 동의 화면 게시 |

- 코드: 커밋 `673379e`가 최신이며, 작업 트리는 깨끗하다. `cargo test` 132개 통과, clippy 경고 없음 (2026-11-30).
- 원격: `origin`을 GitHub 비공개 저장소로 추가했지만 **아직 푸시하지 않았다**. 새 서버로 옮기기 전에 `git push -u origin main`을 해야 한다.
- 동작 구성: 브라우저 → Caddy(HTTPS) → Rust 서버(axum) → 로컬 Ollama(GPU) → 문장 분할 → 텍스트 전처리 → Supertonic 3 TTS(CPU) → 문장 순서대로 음성 전달.

### 지금 운영 서버(기존 PC)의 상태

| 기능 | 상태 |
|---|---|
| 외부 접속 | 운영 중 (Caddy + Let's Encrypt, 인증서는 자동 갱신) |
| 로그인·사용 신청 | 운영 중. 허용 목록 1개, 관리자 설정됨. 신청 승인을 실제로 해 봄 |
| 답변 모델 | 관리자가 `gemma4:26b`로 정함. 이 PC(8 GB VRAM)에서는 **17% CPU / 83% GPU로 일부가 CPU에서 돈다.** 동시 5명이면 5초 목표를 넘는다(측정 5.1~10.5초). 기본값은 `gemma4:e4b` |
| 웹 검색 | 운영 중 (2026-11-30 실제 검색 확인: 첫 음성 0.26초, 검색 0.67초) |
| 현재 시각 | 2026-11-30 22:18 재시작으로 반영됨 |
| 날씨 | 코드는 완료, **꺼져 있음** (`KMA_SERVICE_KEY` 없음) |

## 2. 새 서버(macOS)로 옮기기

다음 서버는 **macOS**다. DB와 설정을 그대로 가져가는 절차와 스크립트를 만들어 두었다. 자세한 내용은 [deploy.md](deploy.md) 5장에 있다.

```bash
# 옛 서버 (Linux): DB + ~/.config/evoiceover 를 한 파일로 (연습은 옵션 없이, 실제 이전은 --final)
deploy/export-for-migration.sh --final
scp ~/evoiceover-migration-<시각>.tar.gz <계정>@<맥>:~/

# 새 서버 (macOS): Xcode CLT, Homebrew 설치 후. 두 저장소를 ~/workspace에 나란히 받고
cd ~/workspace/eVoiceOver
deploy/macos/install.sh <도메인> --import ~/evoiceover-migration-<시각>.tar.gz
```

- `install.sh`가 하는 일:
  - Caddy·Ollama·Rust 설치, 묶음 가져오기(DB 검사, 경로 변환)
  - 모델 받기(관리자가 정한 `gemma4:26b` 포함), 빌드
  - launchd 서비스 3개(`local.evoiceover.{ollama,server,caddy}`) 기동, 방화벽·잠자기 설정
- 사람이 직접 할 일:
  - 공유기 포트포워딩(80·443)을 맥으로 바꾸기
  - 검색기 서버의 `EAIWS_ALLOWED_CLIENTS`에 맥 IP 추가
  - Ollama.app이 있으면 끄기
  - 끝난 뒤 양쪽의 묶음 파일 지우기 (비밀 정보·개인정보가 들어 있음)
- **실제 맥에서는 아직 돌려 보지 않았다.** 문법·plist 형식·설정 읽기만 시험했다. 처음 실행할 때 출력을 확인하고, 문제가 생기면 이 문서와 스크립트를 고친다.
- 맥에서 확인할 것:
  - `ollama ps`가 `100% GPU`인지 (LaunchDaemon에서 Metal을 쓰는지)
  - `bench_voice.py`로 첫 음성 지연 재측정
  - TTS 풀 설정(5 × 2스레드)이 맥 코어 수에 맞는지
- 개발만 할 때는 `install.sh` 없이 `scripts/download-models.sh && cargo test && cargo run --release`로 충분하다. Ollama는 따로 띄워 둔다.
- 기존 PC의 AMD 전용 설정(`HSA_OVERRIDE_GFX_VERSION`, GPU 대기 drop-in)은 맥에서 필요 없다.
- macOS에서 서비스 관리:
  - 재시작 `sudo launchctl kickstart -k system/local.evoiceover.server`
  - 로그 `~/Library/Logs/evoiceover/server.log`

## 3. 이어서 할 일 (우선순위 순)

1. **푸시하고 macOS로 이전** (2장). 이전 후 외부 회선으로 로그인·음성·검색을 확인한다
2. **답변 모델 결정**: 지금 운영 중인 `gemma4:26b`는 옛 PC에서 일부가 CPU로 돌아 느렸다. 맥에서 `bench_voice.py -n 5`로 재고, 목표(첫 음성 5초, 동시 5명)에 맞는 모델을 `/admin`에서 정한다.
3. **날씨 켜기 (선택)**: 공공데이터포털에서 "기상청_단기예보 조회서비스" 키를 받아 `evoiceover.env`에 `KMA_SERVICE_KEY`를 넣는다. 아직 실제 기상청 응답으로 확인한 적이 없다 (단위 테스트만 함). 절차는 deploy.md 3.3.
4. **웹 검색 남은 확인**: 크레이트의 실서버 통합 테스트(`eAIWebSearch/clients/rust/eaiwebsearch-client`에서 `EAIWS_IT_*` 환경 변수와 함께 `cargo test -- --ignored`). 검색기 쪽의 운영 검색 제공자는 미정이다 (지금은 SearXNG).
5. **8단계 테스트·품질**: 실환경 E2E, 동시 5명 부하 측정과 기록. 대화 이력 때문에 첫 토큰이 0.3~0.5초로 늦어졌으므로 `EVO_HISTORY_MAX_MESSAGES`(20)를 조정할지 검토한다.
6. **9단계 남은 일**: 요청 횟수 제한(rate limit), DB 정기 백업, Google 동의 화면 게시와 개인정보처리방침, 음성 압축(Opus) 검토.
7. **성능 후속 (보류, 사용자 반응을 보고)**: 첫 문장을 짧게 유도하는 프롬프트, 쉼표 분할 재측정, `TTS_NUM_STEPS` 낮춤. 첫 음성 지연의 주원인은 긴 첫 문장 × CPU 동시 합성이다 ([tts-selection.md](tts-selection.md) 7장).

## 4. 아직 열려 있는 결정·확인 사항

| 항목 | 상태 |
|---|---|
| TTS 기본 화자 | 미정, 기본 0. 사용자는 `/select-voice`에서 각자 고른다. 샘플 `poc/tts/out/`은 저장소에 없으므로 `poc/tts/bench_supertonic.py`로 다시 만든다 |
| "에이피아이"의 "피"가 약하게 들림 | 청취 확인 필요 |
| 대화 삭제 정책·삭제 기능 | 기획이 확정될 때까지 보관, 추후 결정 |
| 대화 내용 암호화 | 이번 범위에서 제외 (재검토 선택지는 결정 기록에 있음) |
| 목소리 복제 | **보류** (2026-11-29). 결과와 재개 조건은 [tts-selection.md](tts-selection.md) 9장. 참조 녹음은 개인정보라 기존 PC의 저장소 밖(`~/.local/share/evoiceover/voice-refs/`)에만 있다. 옮기지 않는다 |
| Ollama를 다른 작업과 공유 | 기존 PC에서는 다른 작업의 모델(magnum 등)과 VRAM을 나눠 쓴다. 새 서버에서는 공유 여부를 확인한다 |
| 사용자 반응 수집 | 반응을 모으는 기능이 필요한지 결정 |

## 5. 자주 쓰는 명령

```bash
cargo test                                           # 전체 테스트 (132개)
cargo clippy --all-targets -- -D warnings
cargo build --release
COOKIE=$(./target/release/evoiceover create-session dev)   # Google 없이 관리자 세션 쿠키 (로컬 전용)
curl -N localhost:8080/chat/voice -H "cookie: $COOKIE" -H 'content-type: application/json' -d '{"message":"지금 몇 시야?"}'
ollama ps                                            # 측정 전 100% GPU 확인
python3 poc/llm/bench_voice.py --url http://127.0.0.1:8080 -n 5 --rounds 3   # 첫 음성 지연 측정

# 운영 (macOS)
sudo launchctl kickstart -k system/local.evoiceover.server && tail -30 ~/Library/Logs/evoiceover/server.log
# 운영 (옛 Linux)
sudo systemctl restart evoiceover && journalctl -u evoiceover -n 30
```

- 운영 서버(`EVO_PUBLIC_URL=https://<도메인>`)와 개발 서버는 포트·DB를 나눈다: `EVO_BIND=127.0.0.1:18080 EVO_PUBLIC_URL=http://localhost:18080 EVO_DB_PATH=data/dev.db cargo run --release`
- `systemctl restart` 때 "daemon-reload" 경고는 서비스 파일을 고치지 않았다면 무시해도 된다 (deploy.md 4장).

## 6. 작업 원칙 (잊기 쉬운 것)

- 모든 모델은 로컬에서 실행한다. 외부 호출은 Google 로그인, 기상청, 내부망 검색기뿐이다. 늘리려면 develop-process.md 결정 기록에 먼저 남긴다.
- 비밀 값(OAuth, 기상청 키, 검색기 토큰)과 이메일은 채팅·코드·문서·로그에 남기지 않는다. 파일(600)로만 두고 설정에는 경로를 적는다.
- 대화 내용은 info 이상 로그에 남기지 않는다.
- 시스템 프롬프트를 고치면 문장부호(`.` `?`)가 유지되는지 다시 확인한다 (문장 분할이 의존).
- 커밋 전에 git.md 4장의 비밀 정보 점검을 한다. 문서에는 도메인·IP·계정 이름 대신 `<도메인>` 같은 자리표시를 쓴다.

## 7. 주요 파일

| 경로 | 내용 |
|---|---|
| [develop-process.md](develop-process.md) | 단계별 계획, 결과, 결정 기록 (기준 문서) |
| [Architecture.md](Architecture.md) | 전체 구성, 요청 흐름, 모듈, 데이터, 보안, 용량 |
| [deploy.md](deploy.md) | 운영 환경, 설치 절차, 운영 명령, 문제 해결 |
| [client-protocol.md](client-protocol.md) | 브라우저 WebSocket 프로토콜과 HTTP API |
| [tts-selection.md](tts-selection.md) | TTS 선정 PoC와 적용 결과 (풀, 전처리, 목소리, 목소리 복제 보류) |
| [git.md](git.md) | Git 설정, 올리지 않는 파일, 커밋·배포 전 점검 |
| `CLAUDE.md` | 구조와 명령 요약 (Claude Code용) |
| `src/server.rs` | 라우터, `start_chat`(날씨·검색·현재 시각을 붙이는 곳) |
| `src/websearch.rs`, `src/weather/` | 웹 검색, 날씨 |
| `src/auth.rs`, `src/access.rs`, `src/db.rs` | 로그인, 사용 신청·관리, SQLite |
| `src/pipeline/`, `src/textnorm/`, `src/tts.rs`, `src/supertonic.rs` | 음성 파이프라인, 전처리, TTS |
| `migrations/` | DB 스키마 0001~0004 |
| `deploy/` | 설치 원본: Linux(Caddyfile, systemd, `install.sh`), macOS(`macos/install.sh`, launchd plist, `run.sh`), 이전용 `export-for-migration.sh` |
| `poc/` | Python PoC·측정 스크립트 (Rust 빌드와 무관) |
