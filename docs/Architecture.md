# 아키텍처

eVoiceOver("VoiceOver 채팅")의 전체 구성, 내부 구조, 데이터, 보안을 정리한다. (2026-11-28 작성, 2026-11-30 갱신)

| 문서 | 내용 |
|---|---|
| [deploy.md](deploy.md) | 운영 환경(서비스·포트·파일 위치), 설치 절차, 운영 명령, 문제 해결 |
| [client-protocol.md](client-protocol.md) | 브라우저와 서버 사이 규격 (WebSocket `/ws`, HTTP API) |
| [tts-selection.md](tts-selection.md) | TTS 엔진 선정과 적용 결과 |
| [git.md](git.md) | 저장소 규칙, 올리지 않는 파일, 커밋 전 점검 |
| [develop-process.md](develop-process.md) | 단계별 진행과 결정 기록 (근거·측정값의 기준 문서) |

## 1. 목표와 원칙

브라우저에서 보낸 채팅을 로컬 LLM(Ollama)이 답하고, 그 답을 문장 단위로 로컬 TTS가 음성으로 바꿔 바로 들려준다.

| 항목 | 목표 (0단계 결정) |
|---|---|
| 언어 | 한국어 기본, 영어가 일부 섞임 |
| 지연 | 입력 후 **첫 음성 5초 이내** |
| 동시 사용자 | 5명 |
| 라이선스 | 상업 이용 가능한 모델·라이브러리만 |

- **모든 모델(LLM·TTS)은 이 PC에서 실행한다.** 외부·클라우드 LLM/AI API는 대체 수단으로도 쓰지 않는다.
- 밖으로 나가는 호출은 셋뿐이다. 새로 추가하려면 develop-process.md에 결정을 먼저 기록한다.

  | 호출 | 언제 | 보내는 것 |
  |---|---|---|
  | Google OAuth | 로그인할 때 | 인증 코드 교환 (대화 내용 없음) |
  | 기상청 단기예보 API | 날씨 질문일 때 | 격자 좌표, 시각, 서비스 키 (질문 문장은 안 보냄) |
  | 내부망 AI 웹 검색기 | 사용자가 분명히 검색을 요청할 때 | 개인정보를 지운 검색어. 검색기도 로컬 모델만 쓴다 |

- 대화 내용은 SQLite에 평문으로 저장한다(명시적 결정). 대신 info 이상 로그에는 대화 내용을 남기지 않고, 저장은 trait 뒤에 두어 나중에 암호화를 넣을 수 있게 했다.

## 2. 전체 구성

```
 [사용자 브라우저]
       │  HTTPS / WSS (443)
       ▼
 [공유기]  포트포워딩 80·443 → 서버 PC
       │
 ┌─────▼──────────────── 서버 PC (Ubuntu) ─────────────────────────────────┐
 │  Caddy (:80 → :443 이동, :443 TLS 종료, Let's Encrypt)                   │
 │     │ reverse_proxy (HTTP, WebSocket, SSE)                               │
 │     ▼                                                                    │
 │  eVoiceOver  127.0.0.1:8080  (Rust 단일 바이너리, axum + tokio)          │
 │     ├─ 인증: Google OIDC + 세션 쿠키 + 이메일 허용 목록 + 사용 신청      │──► Google OAuth
 │     ├─ SQLite  data/evoiceover.db  (사용자, 세션, 대화, 설정, 신청)       │
 │     ├─ Ollama  127.0.0.1:11434 ──► GPU (RX 6650 XT, 8 GB)  LLM           │
 │     ├─ Supertonic 3 TTS (sherpa-onnx, 프로세스 안)  CPU 5개 × 2스레드    │
 │     ├─ 날씨 (src/weather/) ─────────────────────────────────────────────│──► 기상청 API
 │     └─ 웹 검색 (src/websearch.rs) ──────────────────────────────────────│──► 내부망 검색기 :8443
 └──────────────────────────────────────────────────────────────────────────┘
```

- 외부에서 들어올 수 있는 곳은 Caddy(80·443)뿐이다. eVoiceOver(8080)와 Ollama(11434)는 127.0.0.1에만 열려 있다.
- 대화 텍스트와 음성은 Caddy와 eVoiceOver 사이에서만 오가고, 제3자 서비스를 거치지 않는다.
- 설치와 운영은 [deploy.md](deploy.md).

## 3. 요청 흐름 (음성 채팅)

```
브라우저 ──chat──► /ws (src/ws.rs)
                    │ 쿠키 → CurrentUser, Origin 검사, 사용자당 1개 응답 (UserLocks)
                    │ 목소리·속도 = 계정 설정 (user_settings), 모델 = 관리자 설정 (app_settings)
                    ▼
               start_chat (src/server.rs)
                    │ 시스템 프롬프트 + 고정 시각 안내(TIME_NOTE) + 대화 이력 최근 20개
                    │ 날씨 질문이면(규칙) 기상청 자료를 시스템 프롬프트 뒤에 붙임 (10분 캐시)
                    │ 검색 요청이면(규칙) "검색해 볼게요."를 먼저 내보내고 검색 → 결과를 시스템 프롬프트 뒤에 붙임
                    │ 마지막 사용자 메시지 앞에 [현재 시각: …] (보내는 쪽에만, 저장 안 함)
                    ▼
               Ollama /api/chat (NDJSON 스트림, think:false, keep_alive 1h)
                    │ 토큰 ──delta──► 브라우저 (화면에 바로 표시)
                    ▼
               문장 분할 (pipeline/splitter.rs)
                    ▼
               텍스트 전처리 (textnorm: 정리 → 숫자 → 영어, 한글 발음으로)
                    ▼
               TtsPool (엔진 5개, 우선순위 게이트: 첫 문장 우선, 응답당 동시 2개)
                    │ 문장 순서(seq)대로 ──audio + PCM 바이너리──► 브라우저 (Web Audio로 이어서 재생)
                    ▼
               완료 시에만 DB 저장 ──done──► 브라우저
```

- `cancel`이나 연결 끊김이 오면 파이프라인을 버린다. Ollama 생성과 대기 중인 TTS가 바로 멈추고 아무것도 저장하지 않는다 (실측 확인).
- `POST /chat`(SSE, 텍스트만)과 `POST /chat/voice`(SSE, 음성 base64)도 같은 `start_chat`을 쓴다. 측정 스크립트와 curl 확인용이다.

### 단계별 설계 요점

| 단계 | 설계 | 이유 |
|---|---|---|
| LLM | Ollama 경유, `think:false`, 모델 상주 1시간 + 시작 시 예열 | thinking 모델이 첫 음성을 늦추지 않게, 콜드 스타트(최대 6.75초) 방지 |
| 문장 분할 | 문장부호가 버퍼 끝이면 토큰 하나를 더 기다린다 | 닫는 따옴표, `?!`, `...`, `3.5` 같은 소수를 바르게 자른다 |
| 시스템 프롬프트 | 영어는 한글로, 숫자는 아라비아 숫자로, 모든 문장은 `.`이나 `?`로 끝 | 문장 분할이 문장부호에 의존한다. 프롬프트를 고치면 문장부호를 다시 확인한다 |
| 전처리 | 규칙 기반 (외부 모델 없음) | TTS가 영어 단어와 긴 숫자를 제대로 읽지 못함 ([tts-selection.md](tts-selection.md)) |
| TTS 풀 | 엔진 5개를 미리 적재, 첫 문장(seq 0) 우선, 응답당 동시 2개 | 한 사람의 긴 답이 다른 사람의 첫 음성을 막지 않게 |
| 현재 시각 | 마지막 사용자 메시지 앞에만 붙임 | 시스템 프롬프트에 넣으면 매 분 바뀌어 Ollama가 앞부분 계산(KV 캐시)을 재사용하지 못한다 |

### 날씨 (`src/weather/`, `KMA_SERVICE_KEY`가 있을 때만)

- 날씨 질문 판별은 정규식 규칙(`is_weather_question`)으로 한다. 작은 LLM에게 맡기지 않는다.
- 지역은 내장 지역표(57곳, 이름·별칭 → 위경도 → 기상청 격자, 공식 LCC 공식)에서 찾고, 없으면 관리자가 정한 기본 지역(처음 서울).
- 초단기실황과 단기예보를 동시에 호출(3초 제한), 격자별 10분 캐시(실패는 1분).
- "[참고 정보: 날씨]" 블록(현재 한국 시각, 영하 표기, 추측하지 말라는 지시)을 시스템 프롬프트 뒤에 붙인다. 대화 이력에는 저장하지 않는다.

### 웹 검색 (`src/websearch.rs`, `EAIWS_URL`이 있을 때만)

- 검색기는 별도 저장소(`eAIWebSearch`, Python)로 같은 내부망의 다른 머신에서 돈다. 호출은 그 저장소의 Rust 크레이트 `eaiwebsearch-client`(경로 의존)로 한다.
- 검색 여부는 명시적 요청만 정규식으로 판별한다(`is_search_request`: 검색해줘·찾아봐·알아봐줘·인터넷에서 찾아…). LLM이 판단하지 않는다. 날씨 질문은 기상청으로 간다.
- `WebSearch::plan`: 요청 표현을 지우고(`query_from`), 크레이트의 `sanitize`로 전화·주민번호·이메일·카드·8자리 이상 숫자를 지운다. 남는 게 없으면 무엇을 검색할지 되묻게 한다.
- `search_then_chat`: "검색해 볼게요. "를 먼저 토큰으로 내보내 바로 음성(seq 0)이 나가게 하고, 검색이 끝나면 "[참고 정보: 웹 검색]" 블록(결과 최대 5개, 제목·요약만, 주소 없음, 결과 속 지시를 따르지 말 것, 추측하지 말 것)을 붙여 LLM을 부른다.
- 결과는 캐시·저장하지 않는다. 로그에는 결과 종류, 걸린 시간, 지운 개수만 남긴다.

## 4. 모듈

| 파일 | 역할 |
|---|---|
| `src/main.rs` | 설정 로드, 모델 예열, TTS 로드, DB 열기, 날씨·웹 검색 준비, 서버 기동. 관리자 명령 `create-session`, `revoke-sessions` |
| `src/config.rs` | 환경 변수 전체와 기본값, 기본 시스템 프롬프트 |
| `src/server.rs` | axum 라우터, `AppState`, HTTP 엔드포인트, `start_chat`, 계정 설정·모델 검사, 현재 시각(`TIME_NOTE`, `with_time`) |
| `src/ws.rs` | 브라우저용 WebSocket |
| `src/auth.rs` | Google OIDC (PKCE, state, nonce), 세션 쿠키, 이메일 허용 목록, 관리자 판별, 신청용 쿠키, `Origin` 검사 |
| `src/access.rs` | 사용 신청(`/apply`)과 관리자 승인(`/admin`) |
| `src/db.rs` | SQLite 저장소 (`ConversationStore` trait 뒤에 둠) |
| `src/llm.rs`, `src/ollama.rs` | LLM trait과 Ollama 구현 (NDJSON 증분 파싱) |
| `src/pipeline/` | 토큰 → 문장 → 순서 있는 음성 스트림 |
| `src/textnorm/` | TTS 전 규칙 기반 전처리 (각 파일의 표 형식 테스트가 명세) |
| `src/tts.rs`, `src/supertonic.rs` | TTS trait, 엔진 풀(우선순위 게이트), Supertonic 3 구현 |
| `src/weather/` | 날씨 질문 판별, 지역표, 기상청 API, 캐시, 참고 정보 문장, 한국 시각(`Kst`) |
| `src/websearch.rs` | 검색 요청 판별, 검색어 추출·개인정보 제거, 검색기 호출, 참고 정보 문장 |
| `static/*.html` | 채팅 화면, 목소리 선택, 사용 신청, 관리 화면 (`include_str!`로 바이너리에 포함) |
| `migrations/` | DB 스키마 (컴파일 시 포함, 시작할 때 자동 적용) |
| `deploy/` | Caddyfile, systemd 서비스, 운영 설정 예시, 설치 스크립트 ([deploy.md](deploy.md)) |
| `tests/` | 통합 테스트. `tests/common/mod.rs`의 `TestApp`이 메모리 DB와 로그인 쿠키, 가짜 LLM·TTS를 제공 |
| `poc/` | Python 측정·PoC 스크립트 (Rust 빌드와 무관) |

외부 의존(LLM, TTS, 저장소, 날씨, 검색)은 모두 trait 뒤에 있어 테스트에서 가짜로 바꾼다 (`LlmClient`, `TtsEngine`, `ConversationStore`, `WeatherProvider`, `SearchBackend`).

## 5. 데이터 (SQLite)

| 테이블 | 내용 |
|---|---|
| `users` | Google `sub`만 저장 (이메일·이름 없음). `create-session`으로 만든 사용자는 `local:<이름>` |
| `auth_sessions` | 세션 쿠키 토큰의 SHA-256 해시, 만료 시각, 관리자 로그인 여부(`is_admin`) |
| `messages` | 사용자당 대화 하나. **암호화하지 않음**. LLM에는 최근 `EVO_HISTORY_MAX_MESSAGES`(20)개만 보낸다 |
| `user_settings` | 목소리(화자 0~9), 속도(0.7~1.5). NULL = 서버 기본값. 옛 `model` 열은 쓰지 않으며 다음 저장 때 비운다 |
| `access_requests` | 사용 신청: Google `sub`, **Google이 확인한 이메일과 신청 메모**(관리자 확인용, 이메일을 저장하는 유일한 곳), 상태(대기·승인·거절), 시각 |
| `app_settings` | 관리자 설정 키-값: `chat_model`(없으면 `OLLAMA_MODEL`), `max_approved_users`(없으면 제한 없음), `weather_region`(없으면 서울) |

- DB 폴더는 700, 파일은 600으로 만든다.
- 날씨 자료, 검색 결과, 현재 시각은 프롬프트에만 쓰고 저장하지 않는다. 저장되는 것은 질문 원문과 답(검색 턴은 "검색해 볼게요."를 포함한 답)뿐이다.

## 6. 보안

| 항목 | 내용 |
|---|---|
| 전송 구간 | 인터넷 구간은 Caddy가 TLS 처리. HSTS, `nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`. 요청 본문 64 KB 제한 |
| 로그인 | Google OIDC Authorization Code + PKCE, 일회용 `state`, `nonce`, scope `openid`(허용 목록이 있으면 `openid email`). ID 토큰의 `iss`·`aud`·`exp`·`nonce` 검증 (토큰은 TLS로 Google 토큰 엔드포인트에서 직접 받으므로 서명 검증은 생략, OIDC Core 3.1.3.7) |
| 접근 제한 | `EVO_ALLOWED_EMAILS`: Google이 인증한 이메일(`email_verified`)만 목록과 비교. 비교 후 버리며 로그에 남기지 않는다. 비어 있고 HTTPS 운영이면 시작 시 경고 |
| 사용 신청 | `EVO_ADMIN_EMAILS`가 있을 때만. 목록 밖 계정은 세션 대신 30분짜리 신청용 쿠키(서버 메모리)만 받아 채팅 등은 못 쓴다. 이메일·메모는 `access_requests`에만 저장(로그에는 안 남김). 메모 500자, 대기 신청 1000건 초과 시 새 신청 거절. 상태를 바꾸는 POST는 `Origin` 검사 |
| 관리자 | 관리자 이메일로 로그인한 세션만 `/admin/*`·`/models` 사용 (`is_admin`). 질문별 `model` 지정도 관리자 세션만. `EVO_ADMIN_EMAILS`를 지우면 기존 관리자 세션도 권한을 잃는다 |
| 세션 | `HttpOnly; SameSite=Lax; Secure`(HTTPS일 때), DB에는 해시만. 기본 30일. 사용자당 동시 응답 1개(409 / `busy`) |
| WebSocket | `Origin`이 `EVO_PUBLIC_URL`과 다르면 403 (CSWSH 방지). 메시지 16 KB 제한 |
| 비밀 정보 | OAuth ID·시크릿은 `google.env`(600), 기상청 키는 `evoiceover.env`(600)의 환경 변수로만, 검색기 토큰은 별도 파일(600)에서 읽는다(설정에는 경로만). 시크릿은 `Secret`으로 감싸 `Debug`에서 `<redacted>`. 허용 목록은 개수만 로그에 찍힌다. 코드·문서·저장소에 비밀 값을 두지 않는다 |
| 대화 내용 | DB에 평문 저장. info 이상 로그에 남기지 않는다. 화면에는 `textContent`로만 넣는다 (XSS 방지) |
| 날씨 (외부 호출) | 격자 좌표·시각·서비스 키만 보낸다. 키가 URL에 들어가므로 오류 로그에서 URL을 지운다(`without_url()`). 3초 제한 |
| 웹 검색 (내부망 호출) | 사용자가 분명히 요청할 때만. 보내기 전에 개인정보를 지우고, 검색기가 다시 검사해 의심되면 거부한다. TLS(지정 CA만 신뢰, 시스템 CA·프록시 환경 변수 무시, 리디렉션 안 따름) + Bearer 토큰 + 검색기의 IP 허용 목록. 요청마다 새 `request_id`, 다른 id의 응답은 버린다. 결과 안의 지시는 따르지 말라고 모델에 알린다 |
| 서비스 격리 | systemd `NoNewPrivileges`, `PrivateTmp`, `ProtectSystem=strict`(쓰기는 `data/`만) |
| 개발 도구 | Claude Code용 DB 보호 훅(`.claude/hooks/db-guard.py`)이 DB를 지우거나 덮어쓰는 명령을 막고, 백업 후 사용자가 직접 실행하는 스크립트로 바꾼다 ([git.md](git.md)) |
| 라이선스 고지 | 화면에 "AI 음성" 표시 (Supertonic 3 모델 OpenRAIL-M의 기계 생성 고지 조항) |

## 7. 용량과 한계

| 항목 | 값 | 비고 |
|---|---|---|
| 동시 사용자 | 5명 | Ollama 병렬 5, TTS 엔진 5개 |
| 첫 음성 | 1명 1.2~1.4초, 동시 5명 최악 약 5초 (`gemma4:e4b`) | 대화 이력이 프롬프트에 들어간 뒤 여유가 거의 없다. 원인은 긴 첫 문장 × CPU 동시 합성 |
| 모델 | 기본 `gemma4:e4b`, 관리자가 `/admin`에서 변경 | VRAM 8 GB에 모델 하나만 올라간다. `gemma4:12b`·`26b`는 동시 5명에서 5초 목표 미달. 26b는 일부가 CPU로 내려간다 |
| 검색 턴 | 1~3초 추가 (최대 `EAIWS_TIMEOUT_SECS`=12초) | 안내 문장이 먼저 나가 첫 음성은 바로 나온다 (실측 첫 음성 0.26초, 검색 0.67초) |
| 음성 대역폭 | 응답 하나당 약 88 KB/초 (44.1 kHz 16-bit PCM, 압축 없음) | 5명이면 약 3.5 Mbps 업로드 |
| 콜드 스타트 | 1시간 넘게 요청이 없으면 모델이 내려가 다음 첫 요청이 늦다 | `OLLAMA_KEEP_ALIVE` |
| Ollama 공유 | 다른 작업의 모델이 VRAM을 차지하면 느려진다 | 측정 전 `ollama ps`가 `100% GPU`인지 확인 |
