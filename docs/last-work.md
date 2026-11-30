# 작업 이어가기 메모 (2026-11-30 갱신)

다음 작업을 시작할 때 이 문서를 먼저 읽는다. 상세 근거와 측정값은 [develop-process.md](develop-process.md)의 단계별 결과와 결정 기록에 있다.

## 1. 현재 위치

| 단계 | 상태 |
|---|---|
| 0~5 | 완료 (요구사항, TTS 선정, 골격, Ollama 연동, TTS 연동, 파이프라인) |
| 6 | 완료 (2026-11-25 실제 Google 로그인 확인) |
| **7** | **구현 완료, 브라우저 실사용 확인·사용자 반응 수집 중** ← 여기서 멈춤 |
| 8 | 테스트·품질 정비 — 미착수 |
| 9 | 배포·운영 (HTTPS, Google 동의 화면 게시 등) — 미착수 |

- 빌드·테스트: `cargo test` 132건 통과 (2026-11-30), `cargo clippy --all-targets -- -D warnings` 경고 없음
- 동작 구성: 브라우저 → Rust 서버(axum) → 로컬 Ollama `gemma4:e4b`(GPU) → 문장 분할 → 텍스트 전처리 → Supertonic 3 TTS(CPU, sherpa-onnx) → 문장 순서대로 음성 전달
- 로그인: Google OpenID Connect, 사용자당 대화 하나를 SQLite(`data/evoiceover.db`)에 저장

## 2. 내일 바로 할 일

### (1) ~~Google OAuth 클라이언트 준비 → 실제 로그인 확인~~ (2026-11-25 완료, 아래는 다른 PC에 다시 설정할 때의 절차)
1. Google Cloud Console → API 및 서비스 → 사용자 인증 정보 → **OAuth 클라이언트 ID (웹 애플리케이션)** 생성
   - 승인된 리디렉션 URI: `http://localhost:8080/auth/google/callback`
   - 동의 화면이 "테스트" 상태면 본인 계정을 **테스트 사용자**로 추가
2. 서버 PC에서 저장소 밖에 자격 증명 파일을 만든다. **채팅·코드·문서에 붙여 넣지 않는다.**
   ```bash
   mkdir -p ~/.config/evoiceover && touch ~/.config/evoiceover/google.env && chmod 600 ~/.config/evoiceover/google.env
   nano ~/.config/evoiceover/google.env
   #   GOOGLE_CLIENT_ID=...
   #   GOOGLE_CLIENT_SECRET=...
   ```
3. 실행과 확인
   ```bash
   cd ~/workspace/eVoiceOver
   set -a; . ~/.config/evoiceover/google.env; set +a; cargo run --release
   ```
   - 브라우저: `http://localhost:8080/auth/google/login` → 로그인 → `/`로 이동(화면이 없어 404, 정상) → `http://localhost:8080/me`에서 `{"logged_in":true}` 확인
   - 다른 PC에서 SSH로 작업 중이면 `ssh -L 8080:localhost:8080 서버주소`로 포트를 연결한 뒤, 그 PC 브라우저에서 연다.
4. 확인이 끝나면 6단계를 "완료"로 표시한다.

### (2) 성능 개선 (둘 다 적용. 5초 여유는 여전히 부족 → 후속 결정 필요)
6단계 회귀 측정(동시 5명, 대화 이력이 쌓인 상태, 모델이 이미 올라와 있는 30건)에서 최악 4.95초가 나왔고 **1건은 5.05초**였다. 5초 목표의 여유가 거의 없다.

| # | 개선안 | 해결하는 원인 | 영향 |
|---|---|---|---|
| 1 | ~~첫 문장 TTS 우선 처리~~ → **2026-11-25 적용, 효과 없음** | 측정해 보니 대기가 아니라 합성 시간 자체가 원인 (긴 첫 문장 × 5개 동시 CPU 합성, 71자 기준 1.07 → 2.77초) | 안전장치로 유지. 다음 후보: 첫 문장 짧게 유도(프롬프트), 쉼표 분할 재측정, `num_steps` 낮춤 — develop-process.md 6단계 기록 참고 |
| 2 | ~~모델 상주 정책~~ → **2026-11-25 적용 완료**: 상주 1시간(`OLLAMA_KEEP_ALIVE=1h`) + 서버 시작 시 예열(`OLLAMA_WARMUP=true`) | 콜드 스타트 (첫 음성 최대 6.75초) | 예열 후 첫 토큰 0.29초 확인. 1시간 넘게 요청이 없으면 여전히 콜드 스타트 |

- 그 밖의 원인: 대화 이력이 프롬프트에 들어가 첫 토큰이 0.1초에서 0.3~0.5초로 늦어짐 → 8단계 부하 측정에서 `EVO_HISTORY_MAX_MESSAGES`(현재 20)를 조정할지 검토한다.

### (3) 7단계 Client — 구현 완료 (2026-11-25)
- 브라우저에서 `http://localhost:8080/` 을 연다 (주소는 `EVO_PUBLIC_URL`과 같아야 함. `127.0.0.1`로 열면 WebSocket이 403).
- 규격: [client-protocol.md](client-protocol.md). 서버 `src/ws.rs`, 화면 `static/index.html`.
- 연결이 끊기면 Ollama 생성이 멈추는 것을 실제로 확인했다 (3.21초짜리 답변을 1.5초에 끊자 Ollama도 1.5초에 종료).
- 모델 선택 (2026-11-26): 별도 페이지 `http://localhost:8080/select-model`. 목록은 Ollama 설치 모델 전체(들어올 때마다 새로 읽음), 기본은 `gemma4:e4b`. `gemma4:26b` 설치 완료·목록에 표시됨 (1명 첫 음성 2.2~2.9초, 동시 5명 5.1~10.5초로 목표 미달, e4b에서 전환 시 18초). **결정 필요**: magnum·nemomix 등 다른 작업용 모델도 모든 사용자에게 보이는데 제외할지. 12b는 동시 5명에서 첫 음성 5.8~8.2초로 목표 미달. 사용자마다 다른 모델을 고르면 GPU에서 모델을 계속 바꿔 올려 모두 느려진다 → 시험·비교용.
- 사용자별 목소리·속도 (2026-11-26): `/select-voice`에서 화자 0~9 미리 듣기, 속도 0.7~1.5배. 모델·목소리·속도는 모두 계정 설정으로 DB(`user_settings`)에 저장된다 (다른 기기에서도 유지).
- 남은 일: 브라우저 실사용 확인(음성 끊김, 새로고침 후 복원), 사용자 반응을 듣고 개선 (반응을 모으는 기능이 필요한지 결정).
- 보류한 성능 후속: 첫 문장 짧게 유도 / 쉼표 분할 재측정 / `num_steps` 낮춤 — 사용자 반응을 보고 정한다.

### (4) 외부 접속 — 운영 중, 사용 신청 기능 추가 (2026-11-29)
- 방식: 도메인 + Caddy(HTTPS) + 공유기 포트포워딩, 이메일 허용 목록(`EVO_ALLOWED_EMAILS`). 절차는 [deploy.md](deploy.md) 3장.
- 설치 완료 (2026-11-28): systemd `evoiceover`(서비스 계정)·`caddy` 실행·자동 시작. Let's Encrypt 인증서(2027-02-26 만료, 자동 갱신), HTTP→HTTPS 308, 보안 헤더, 쿠키 없는 `/ws`·`/me`는 401. 허용 목록 1개 입력·재시작 확인(scope `openid email`). 시작 로그의 클라이언트 ID 평문 노출을 고침(`<redacted>` 확인).
- 사용 신청 (2026-11-29, 코드 완료·배포 전): 목록 밖 계정 → `/apply`에서 메모와 함께 신청, 관리자(`EVO_ADMIN_EMAILS`)가 `/admin`에서 승인·거절. 신청자 이메일·메모는 `access_requests`에 저장(결정 기록). 테스트 99개 통과.
- 관리 화면 확장 (2026-11-29, 코드 완료·배포 전): 첫 화면 버튼 "Admin"(관리자에게만 보임), `/admin`에서 최대 승인 인원·답변 모델 설정(`app_settings`, 마이그레이션 0004). 사용자별 모델 선택 폐지. 테스트 102개 통과.
- **남은 일**: `evoiceover.env`에 `EVO_ADMIN_EMAILS` 입력 → `sudo systemctl restart evoiceover`(DB 마이그레이션 0003 자동 적용) → 관리자는 다시 로그인해야 관리자 세션이 된다. 외부 회선(LTE)으로 신청·승인 흐름 확인.

### (5) 날씨 답변 — 코드 완료·배포 전 (2026-11-29)
- 날씨를 물으면 기상청 단기예보 자료를 붙여 답한다 (`src/weather/`). 일반 웹검색은 하지 않기로 함 (결정 기록).
- **남은 일**: 공공데이터포털에서 "기상청_단기예보 조회서비스" 서비스 키 발급 → `~/.config/evoiceover/evoiceover.env`에 `KMA_SERVICE_KEY=` 입력(채팅에 올리지 않음) → `cargo build --release` 후 `sudo systemctl restart evoiceover` → 로그 "날씨 기능 활성" 확인 → 실제 질문으로 확인. Admin에서 기본 지역 선택.
- 실제 기상청 응답으로는 아직 확인하지 않았다 (키 없음). 응답 형식은 공식 문서 기준으로 만들고 단위 테스트로 확인.

### (7) 현재 시각 전달 — 코드 완료, 재시작 필요 (2026-11-30)
- 시간을 물으면 2025년으로 답하던 문제 수정: LLM에 보내는 마지막 사용자 메시지 앞에 한국 시각을 붙임 (결정 기록).

### (6) 웹 검색 (내부망 AI 웹 검색기) — 운영 중 (2026-11-30 실제 검색 확인)
- 사용자가 분명히 검색을 요청할 때만 "검색해 볼게요."를 먼저 말하고, 개인정보를 지운 검색어로 내부망 검색기(`../eAIWebSearch`, 다른 머신)를 불러 결과를 붙여 답한다 (`src/websearch.rs`, 크레이트 `eaiwebsearch-client` 경로 의존).
- 확인: 가짜 검색기로 단위·통합 테스트, `gemma4:26b`에 예시 결과를 넣어 답변 확인(결과 근거 답변, 결과 속 지시 무시, 주소 안 읽음, 실패·결과 없음·검색어 없음 처리).
- 운영 적용 (2026-11-30): 토큰 파일·`ca.crt`를 `~/.config/evoiceover/`(600)에 두고 `EAIWS_*` 설정 후 재시작. 처음에는 검색기가 옛 자체 서명 인증서를 내보내 TLS 실패 → 검색기 쪽에서 인증서 교체(SAN에 검색기 IP) 후 정상. 실제 검색: 첫 음성 0.26초, 검색 0.67초, 전체 4.9초, 로그 `웹 검색 kind="ok"`.
- 남은 일: 크레이트의 실서버 통합 테스트(`cargo test -- --ignored`, `EAIWS_IT_*`)를 이 PC에서 돌려 보기. 검색기 쪽 운영 검색 제공자는 미정(지금은 SearXNG).

## 3. 아직 열려 있는 결정·확인 사항

| 항목 | 상태 |
|---|---|
| TTS 화자 번호 | 미정. 기본 0. 샘플: `poc/tts/out/supertonic_voices/voice_sid0~9.wav` |
| "에이피아이"의 "피"가 약하게 들림 | 청취 확인 필요. `poc/tts/out/rust/`, `poc/tts/out/variants/` |
| 실제 응답 음성 품질 (문장이 이어지는 자연스러움) | 청취 확인 필요. `poc/llm/out/voice/` |
| 대화 삭제 정책·삭제 기능 | 기획이 확정될 때까지 보관, 추후 결정 |
| 대화 내용 암호화 | 이번 범위에서 제외 (재검토 선택지는 결정 기록에 있음) |
| 목소리 복제(참조 음성으로 목소리 추가) | **보류** (2026-11-29). PoC 결과·재개 조건은 develop-process.md 결정 기록. 측정 스크립트 `poc/tts_clone/`(`setup.sh`, `bench_clone.py`, `prep_ref.py`, `asr.py`), 참조 녹음은 `~/.local/share/evoiceover/voice-refs/`(chmod 700, 저장소 밖) |
| magnum 등 다른 작업의 Ollama 공유 여부 | 답변 대기. 상주 1시간 동안 gemma4:e4b가 VRAM 약 5.5 GB를 차지하므로, 공유 작업이 있으면 VRAM 부족 여부를 확인 |

## 4. 서버 환경 메모 (이 PC 기준)

- GPU: AMD Radeon RX 6650 XT (실제 칩 `gfx1032`, 서비스 환경에서는 `HSA_OVERRIDE_GFX_VERSION=10.3.0` 때문에 `gfx1030`으로 보임), VRAM 8 GB
- Ollama 서비스에 추가한 설정 (`/etc/systemd/system/ollama.service.d/`)
  - `evoiceover.conf`: `OLLAMA_NUM_PARALLEL=5`
  - `evoiceover-gpu-wait.conf`: 부팅 직후 `rocminfo`에 GPU가 보일 때까지 최대 60초 대기 (14:05 적용, 정상 동작 확인)
- **측정 전 필수 확인**: `ollama ps`의 PROCESSOR가 `100% GPU`인지 본다. 오늘 재부팅 직후 CPU로 동작해 측정이 무효가 된 적이 있다.

## 5. 자주 쓰는 명령

```bash
cargo test                                           # 전체 테스트
cargo clippy --all-targets -- -D warnings
cargo build --release
COOKIE=$(./target/release/evoiceover create-session dev)   # Google 없이 테스트용 로그인 쿠키 생성 (관리자용)
curl -N localhost:8080/chat/voice -H "cookie: $COOKIE" -H 'content-type: application/json' -d '{"message":"안녕"}'
ollama ps                                            # 측정 전 100% GPU 확인
python3 poc/llm/bench_voice.py --url http://127.0.0.1:8080 -n 5 --rounds 3   # 첫 음성 지연 측정
```

## 6. 주요 파일

| 경로 | 내용 |
|---|---|
| [develop-process.md](develop-process.md) | 단계별 계획, 결과, 결정 기록 (기준 문서) |
| [Architecture.md](Architecture.md) | 전체 구성, 요청 흐름, 모듈, 데이터, 보안, 용량 |
| [deploy.md](deploy.md) | 운영 환경(서비스·포트·파일 위치), 설치 절차, 운영 명령, 문제 해결 |
| [client-protocol.md](client-protocol.md) | 브라우저 WebSocket 프로토콜과 HTTP API |
| [tts-selection.md](tts-selection.md) | TTS 선정 PoC와 적용 결과(풀, 전처리, 목소리, 목소리 복제 보류) |
| [git.md](git.md) | Git 설정, 올리지 않는 파일 기준, 커밋·배포 전 점검 |
| `CLAUDE.md` | 구조와 명령 요약 (Claude Code용) |
| `src/server.rs`, `src/auth.rs`, `src/db.rs` | HTTP 엔드포인트, Google 로그인, SQLite |
| `src/pipeline/`, `src/textnorm/`, `src/tts.rs`, `src/supertonic.rs` | 음성 파이프라인, 전처리, TTS |
| `migrations/0001_init.sql` | DB 스키마 |
| `poc/` | Python PoC·측정 스크립트 (Rust 빌드와 무관) |
