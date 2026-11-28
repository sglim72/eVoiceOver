# Client 프로토콜 명세 (WebSocket `/ws`)

브라우저와 서버가 음성 채팅을 주고받는 규격이다. 구현은 `src/ws.rs`, 테스트 Client는 `static/index.html`(서버의 `/`)에 있다.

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
| `chat` | `message` (1~2000자), `model` (선택) | 질문을 보낸다. 연결당, 그리고 사용자당 한 번에 하나만 진행된다. 모델과 목소리는 계정 설정(`/settings`)을 쓴다. `model`을 보내면 이번 질문만 그 모델을 쓴다(측정용). Ollama에 설치되지 않은 모델이면 `bad_request`. |
| `cancel` | 없음 | 진행 중인 응답을 멈춘다. Ollama 생성과 대기 중인 TTS가 바로 중단된다. 진행 중인 응답이 없으면 무시한다. |

## 3. 서버 → Client

### 텍스트 (JSON)

| type | 필드 | 설명 |
|---|---|---|
| `delta` | `text` | 답변 텍스트 조각. 받는 즉시 화면에 이어 붙인다. |
| `audio` | `seq`, `text`, `sample_rate`, `duration_ms` | 문장 하나의 음성 정보. **바로 다음 메시지가 같은 `seq`의 바이너리 음성**이다. |
| `audio_error` | `seq`, `message` | 그 문장의 음성 생성 실패. 텍스트는 이미 전달되었고 응답은 계속된다. |
| `done` | `model`, `timings` | 응답 완료. 이 시점에 대화가 저장된다. `model`은 실제로 쓴 모델. `timings`: `first_token_ms`, `first_sentence_ms`, `first_audio_ms`, `total_ms`, `sentences` |
| `cancelled` | 없음 | `cancel` 처리 완료. 이 응답은 저장되지 않는다. |
| `error` | `code`, `message` | 아래 표 참고. 진행 중이던 응답은 끝난다. |

| `code` | 의미 | Client 처리 |
|---|---|---|
| `busy` | 이 사용자의 다른 응답이 진행 중 (다른 탭 등) | 끝난 뒤 다시 보내도록 안내 |
| `bad_request` | 메시지 형식 오류, 빈 메시지, 2000자 초과, 설치되지 않은 모델 | 입력 확인 안내 |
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

## 6. 그 밖의 엔드포인트 (Client가 쓰는 것)

| 메서드·경로 | 설명 |
|---|---|
| `GET /` | 테스트 Client 화면 (로그인 불필요) |
| `GET /me` | 로그인 상태 확인. 로그인했으면 200 `{"logged_in":true}`, 아니면 401 |
| `GET /auth/google/login` | Google 로그인 시작 |
| `POST /auth/logout` | 로그아웃 (204) |
| `GET /conversation` | 이전 대화 전체 |
| `GET /models` | 고를 수 있는 모델 = Ollama 설치 목록: `{"default":"gemma4:e4b","available":true,"models":[{"name":"gemma4:e4b","installed":true},…]}`. 기본 모델이 맨 앞, 나머지는 이름순. Ollama에 물어볼 수 없으면 `available:false`이고 기본 모델만 담는다 |
| `GET /select-model` | 모델 선택 화면 |
| `GET /select-voice` | 목소리·말하기 속도 선택 화면 (미리 듣기 포함) |
| `GET /settings` | 계정 설정: `{"model","voice","speed"}`(저장 안 한 값은 `null`), `effective`(실제 적용값), `defaults`, `voices`(화자 수), `speed_min`, `speed_max` |
| `PUT /settings` | 설정 일부 변경. 보낸 항목만 바꾸고 `null`은 기본값으로. 예: `{"voice":3,"speed":1.1}`, `{"model":"gemma4:12b"}`. 잘못된 값이면 400 |
| `POST /tts` | `{"text","voice"?,"speed"?}` → `audio/wav`. 미리 듣기용 |
