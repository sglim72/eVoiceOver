# Client 프로토콜 명세 (WebSocket `/ws`)

브라우저와 서버가 음성 채팅을 주고받는 규격이다. 구현은 `src/ws.rs`, 테스트 Client는 `static/index.html`(서버의 `/`)에 있다. (2026-11-25 작성, 2026-11-30 갱신)

- 이 규격을 바꾸면 `src/ws.rs`와 이 문서를 같은 커밋에서 함께 바꾼다.
- 전체 구조는 [Architecture.md](Architecture.md), 운영 주소·설정은 [deploy.md](deploy.md).

## 1. 접속

- 주소: `ws://<호스트>/ws` (HTTPS로 서비스하면 `wss://`)
- 인증: 로그인 세션 쿠키(`evo_session`). 브라우저는 같은 사이트의 쿠키를 자동으로 보낸다.
  - 쿠키가 없거나 만료되면 업그레이드 요청이 **401**로 거절된다. 이때는 `/auth/google/login`으로 다시 로그인한다.
- `Origin` 검사: 요청에 `Origin`이 있으면 `EVO_PUBLIC_URL`의 origin(scheme://host:port)과 같아야 한다. 다르면 **403**.
  - 다른 사이트의 페이지가 사용자의 로그인 쿠키로 접속하는 공격(CSWSH)을 막기 위함이다.
  - 그래서 브라우저 주소는 `EVO_PUBLIC_URL`과 같아야 한다. 기본값은 `http://localhost:8080`이며, `http://127.0.0.1:8080`으로 열면 거절된다.
- Client가 보내는 메시지는 16 KB 이하여야 한다.
- 서버는 25초마다 ping을 보낸다 (브라우저가 자동 응답).

## 2. Client → 서버 (텍스트, JSON)

| type | 필드 | 설명 |
|---|---|---|
| `chat` | `message` (1~2000자), `model` (선택, 관리자 세션만) | 질문을 보낸다. 연결당, 그리고 사용자당 한 번에 하나만 진행된다. 모델은 관리자가 `/admin`에서 정한 것, 목소리는 계정 설정(`/settings`)을 쓴다. `model`을 보내면 이번 질문만 그 모델을 쓴다(측정용, `create-session` 세션은 관리자 세션). 일반 사용자가 보내면 `forbidden`, 설치되지 않은 모델이면 `bad_request`. |
| `cancel` | 없음 | 진행 중인 응답을 멈춘다. Ollama 생성과 대기 중인 TTS가 바로 중단된다. 진행 중인 응답이 없으면 무시한다. |

## 3. 서버 → Client

### 텍스트 (JSON)

| type | 필드 | 설명 |
|---|---|---|
| `delta` | `text` | 답변 텍스트 조각. 받는 즉시 화면에 이어 붙인다. |
| `audio` | `seq`, `text`, `sample_rate`, `duration_ms` | 문장 하나의 음성 정보. **바로 다음 메시지가 같은 `seq`의 바이너리 음성**이다. |
| `audio_error` | `seq`, `message` | 그 문장의 음성 생성 실패. 텍스트는 이미 전달되었고 응답은 계속된다. |
| `done` | `model`, `timings`, `weather_ms`, `search_ms` | 응답 완료. 이 시점에 대화가 저장된다. `model`은 실제로 쓴 모델. `timings`: `first_token_ms`, `first_sentence_ms`, `first_audio_ms`, `total_ms`, `sentences` (LLM 요청 시작 기준). `weather_ms`: 날씨 질문이라 기상청 자료를 붙였으면 그 준비 시간(ms, `timings`보다 앞에 걸린 시간), 아니면 `null`. `search_ms`: 웹 검색을 했으면 검색에 걸린 시간(ms), 아니면 `null`. 검색 턴의 `timings`는 "검색해 볼게요." 문장 기준이라 첫 토큰·첫 음성이 빠르게 나온다 |
| `cancelled` | 없음 | `cancel` 처리 완료. 이 응답은 저장되지 않는다. |
| `error` | `code`, `message` | 아래 표 참고. 진행 중이던 응답은 끝난다. |

| `code` | 의미 | Client 처리 |
|---|---|---|
| `busy` | 이 사용자의 다른 응답이 진행 중 (다른 탭 등) | 끝난 뒤 다시 보내도록 안내 |
| `bad_request` | 메시지 형식 오류, 빈 메시지, 2000자 초과, 설치되지 않은 모델 | 입력 확인 안내 |
| `forbidden` | 권한 없음 (일반 사용자가 `model`을 보냄) | `model` 없이 다시 보냄 |
| `llm` | LLM 오류 (Ollama 연결 실패, 모델 목록 확인 불가, 대화용이 아닌 모델 등) | 잠시 뒤 다시 시도 안내 |
| `internal` | 그 밖의 서버 오류 | 잠시 뒤 다시 시도 안내 |

### 바이너리 (문장 음성)

```
[0..4)  seq          u32 little-endian
[4..8)  sample_rate  u32 little-endian (Supertonic 3: 44100)
[8.. )  samples      i16 little-endian, 모노 PCM
```

- 음성은 **`seq` 순서대로** 도착한다. Client는 받은 순서대로 이어서 재생하면 된다.
- 재생: Web Audio API로 `AudioBuffer`를 만들어, 앞 문장이 끝나는 시각에 다음 문장을 예약한다 (`static/index.html`의 `playPcm`).
- 크기: 44.1 kHz × 16-bit = 초당 약 88 KB. 음성 10초 문장이면 약 0.9 MB다. 인터넷으로 서비스할 때 압축(Opus 등)을 9단계에서 검토한다.

## 4. 흐름 예

```
C → {"type":"chat","message":"주말 여행지 추천해줘"}
S → {"type":"delta","text":"서울"} … (여러 번)
S → {"type":"audio","seq":0,"text":"서울 근교로는 ….","sample_rate":44100,"duration_ms":7450}
S → <binary seq=0>
S → {"type":"delta","text":" …"} …
S → {"type":"audio","seq":1,…}
S → <binary seq=1>
S → {"type":"done","timings":{…}}
```

## 5. 중단과 저장 규칙

- 응답 도중 `cancel`을 보내거나 연결이 끊기면(탭 닫기, 네트워크 끊김) 서버는 Ollama 요청과 TTS를 바로 멈춘다.
  - 실측(2026-11-25): 전체 생성에 3.21초 걸리는 답변을 1.5초에 끊자, Ollama 처리도 1.5초에 끝났다.
- **끝까지 완료된 대화만 저장한다.** 중단된 답변은 화면에는 남지만, 새로고침하면 보이지 않는다.
- 이전 대화는 `GET /conversation`으로 받아 화면을 복원한다 (`{"messages":[{"role","content","created_at"}]}`).

### 날씨 질문

질문이 날씨를 묻는 것이면(서버 규칙으로 판별) 서버가 기상청 자료를 가져와 답변에 반영한다. Client는 따로 할 일이 없다.
지역을 말하지 않으면 관리자가 정한 기본 지역 기준이다. 자료를 못 가져오면 모델이 "확인할 수 없다"고 답한다.
기상청 자료는 대화 이력에 저장되지 않는다 (질문과 답만 저장).

### 웹 검색 요청

사용자가 "검색해줘·찾아봐·알아봐줘"처럼 분명히 검색을 요청하면(서버 규칙으로 판별) 서버가 내부망 검색기로 검색해 답변에 반영한다. Client는 따로 할 일이 없다.
- 답의 첫 문장은 항상 "검색해 볼게요."이고 바로 `delta`와 `audio`(seq 0)로 온다. 검색이 끝나면 이어서 답이 온다 (보통 1~3초, 최대 약 12초).
- 검색 결과는 대화 이력에 저장되지 않는다 ("검색해 볼게요."를 포함한 답만 저장).
- 날씨 질문은 검색하지 않고 기상청 자료로 답한다. 검색할 내용이 없으면("검색해줘"만) 무엇을 검색할지 되묻는다.

### 날짜·시간 질문

서버는 LLM에 보내는 마지막 질문 앞에 지금의 한국 시각을 붙인다(`[현재 시각: 2026년 11월 30일 월요일 오전 6시 52분]`). 그래서 "지금 몇 시야?", "올해가 몇 년이지?"에 바르게 답한다. Client는 따로 할 일이 없고, 이 시각은 대화 이력에 저장되지 않는다 (사용자가 쓴 원문만 저장).

## 6. 그 밖의 엔드포인트 (Client가 쓰는 것)

| 메서드·경로 | 설명 |
|---|---|
| `GET /` | 테스트 Client 화면 (로그인 불필요) |
| `GET /me` | 로그인 상태 확인. 로그인했으면 200 `{"logged_in":true,"admin":false}`(`admin`: 관리자 세션이면 true), 아니면 401 |
| `GET /auth/google/login` | Google 로그인 시작. 허용 목록(`EVO_ALLOWED_EMAILS`)·관리자(`EVO_ADMIN_EMAILS`)가 있으면 목록 밖 계정은 콜백에서 관리자가 없으면 **403**, 있으면 신청용 쿠키(`evo_apply`, 30분)와 함께 `/apply`로 이동(로그인 세션은 없음) |
| `GET /apply` | 사용 신청 화면 |
| `GET /apply/status` | 신청용 쿠키 필요(없으면 401). `{"email","status","note","full"}`, `status`: `none`·`pending`·`approved`·`rejected`, `full`: 최대 승인 인원이 참(신청은 대기로 받음) |
| `POST /apply` | 신청용 쿠키 필요. `{"note"}`(500자 이하) → `{"status"}`. 대기 중이면 메모만 고치고, 승인·거절된 신청은 바뀌지 않는다 |
| `GET /admin` | 관리 화면 (데이터는 아래 API로, 관리자만) |
| `GET /admin/requests` | 관리자 세션 필요(로그인 안 함 401, 관리자 아님 403). `{"requests":[{"id","email","note","status","created_at","decided_at"}]}`, 대기 중인 것 먼저 |
| `POST /admin/requests/{id}/approve`, `…/reject` | 관리자 세션 필요. 승인·거절(승인된 것을 거절하면 그 계정의 세션 삭제). 204, 없는 id면 404, 최대 승인 인원이 찼는데 새로 승인하면 409 |
| `GET /admin/settings` | 관리자 세션 필요. `{"model","server_default_model","max_approved_users","approved_users","pending_requests","weather":{"enabled","region","regions"}}`. `max_approved_users`가 `null`이면 제한 없음. `weather.enabled`: 서버에 기상청 서비스 키가 있는지, `region`: 날씨 기본 지역, `regions`: 고를 수 있는 지역 이름 |
| `PUT /admin/settings` | 관리자 세션 필요. 보낸 항목만 변경, 결과는 GET과 같은 형식. `{"model":"gemma4:12b"}`(설치된 모델, `null`이면 `OLLAMA_MODEL`, 모든 사용자에게 바로 적용되고 새 모델 적재 시작), `{"max_approved_users":5}`(0~100000, `null`이면 제한 없음), `{"weather_region":"부산"}`(`regions` 중 하나). 잘못된 값 400 |
| `POST /auth/logout` | 로그아웃 (204) |
| `GET /conversation` | 이전 대화 전체 |
| `GET /models` | 관리자 세션 필요. 고를 수 있는 모델 = Ollama 설치 목록: `{"default":"gemma4:e4b","available":true,"models":[{"name":"gemma4:e4b","installed":true},…]}`. `default`(지금 쓰는 모델)가 맨 앞, 나머지는 이름순. Ollama에 물어볼 수 없으면 `available:false`이고 지금 모델만 담는다 |
| `GET /select-voice` | 목소리·말하기 속도 선택 화면 (미리 듣기 포함) |
| `GET /settings` | 계정 설정: `{"voice","speed"}`(저장 안 한 값은 `null`), `effective`(실제 적용값, 관리자가 정한 `model` 포함), `defaults`, `voices`(화자 수), `speed_min`, `speed_max` |
| `PUT /settings` | 설정 일부 변경. 보낸 항목만 바꾸고 `null`은 기본값으로. 예: `{"voice":3,"speed":1.1}`. 모델은 관리자가 정하므로 `model`을 보내면 400. 잘못된 값이면 400 |
| `POST /tts` | `{"text","voice"?,"speed"?}` → `audio/wav`. 미리 듣기용 |
| `GET /health` | 상태 확인 (로그인 불필요, 200) |

## 7. SSE·확인용 엔드포인트

브라우저는 `/ws`를 쓴다. 아래 둘은 curl과 측정 스크립트(`poc/llm/bench_*.py`)용이며, 인증·잠금·저장 규칙은 `/ws`와 같다. 같은 사용자의 다른 응답이 진행 중이면 409, 일반 사용자가 `model`을 보내면 403.

| 메서드·경로 | 요청 | 이벤트 |
|---|---|---|
| `POST /chat` | `{"message","model"?}` | `delta` `{"text"}` 반복 → `done` `{}` 또는 `error` `{"message"}` (텍스트만) |
| `POST /chat/voice` | `{"message","model"?}` | `delta`, `audio` `{"seq","text","sample_rate","duration_ms","wav_base64"}`, `audio_error` `{"seq","message"}`, `done` `{"timings","weather_ms","search_ms"}` 또는 `error` |
| `POST /tts/normalize` | `{"text"}` | SSE 아님. JSON `{"text"}`로 TTS 전처리 결과를 돌려준다 (전처리 규칙 확인용) |

```bash
COOKIE=$(./target/release/evoiceover create-session dev)    # 관리자 세션 쿠키 (Google 없이, 이 PC에서만)
curl -N localhost:8080/chat/voice -H "cookie: $COOKIE" -H 'content-type: application/json' -d '{"message":"안녕"}'
cargo run --example ws_client -- ws://127.0.0.1:8080/ws "$COOKIE" "안녕"   # /ws 확인용 명령줄 Client
```
