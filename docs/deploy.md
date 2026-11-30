# 배포·운영

eVoiceOver를 서버 PC에 설치해 외부(HTTPS)로 서비스하고 운영하는 방법을 정리한다. (2026-11-28 작성, 2026-11-30 갱신)
내부 구조는 [Architecture.md](Architecture.md), 결정의 근거는 [develop-process.md](develop-process.md) 결정 기록에 있다.

## 1. 운영 환경

### 하드웨어·OS

| 항목 | 값 |
|---|---|
| OS | Ubuntu 26.04.1 LTS |
| CPU | Intel i7-11700, 16 스레드 (TTS 합성 담당) |
| 메모리 | 30 GiB |
| GPU | AMD Radeon RX 6650 XT, VRAM 8 GB (Ollama 담당. CUDA 없음) |
| 네트워크 | 공유기 안쪽 고정 내부 IP. 같은 내부망에 웹 검색기 머신이 있다 |

### 서비스

| 서비스 | 실행 | 주소 | 비고 |
|---|---|---|---|
| Caddy | systemd `caddy` (apt 패키지) | `:80`, `:443` | HTTPS 인증서 자동 발급·갱신. 설정 `/etc/caddy/Caddyfile` ← `deploy/Caddyfile` |
| eVoiceOver | systemd `evoiceover` | `127.0.0.1:8080` | `deploy/evoiceover.service`. Ollama 다음에 시작 |
| Ollama | systemd `ollama` | `127.0.0.1:11434` | v0.40.17. 다른 작업과 **공유**한다 |
| AI 웹 검색기 (선택) | 다른 머신 (`eAIWebSearch` 저장소) | `https://<검색기 IP>:8443` | 내부망 전용. 설치는 그 저장소의 `deploy/README.md` |

### Ollama 설정 (`/etc/systemd/system/ollama.service.d/`)

| 설정 | 값 | 이유 |
|---|---|---|
| `OLLAMA_NUM_PARALLEL` (`evoiceover.conf`) | 5 | 동시 5명. 설정 전에는 요청이 순서대로 처리되어 5초 목표 미달 |
| `HSA_OVERRIDE_GFX_VERSION` | 10.3.0 | RX 6650 XT(gfx1032)를 ROCm이 지원하는 gfx1030으로 인식 |
| `OLLAMA_FLASH_ATTENTION`, `OLLAMA_KV_CACHE_TYPE` | 1, q8_0 | VRAM 절약 |
| `evoiceover-gpu-wait.conf` | `rocminfo`에 `Device Type: GPU`가 보일 때까지 최대 60초 대기 | 부팅 직후 GPU 준비 전에 시작하면 CPU로 동작해 3~5배 느려짐. 칩 이름(gfx1032)으로 찾으면 안 된다 (위 설정 때문에 gfx1030으로 보임) |

### 포트와 방화벽

| 포트 | 열린 곳 | 용도 |
|---|---|---|
| 443/tcp | 인터넷 | HTTPS, WebSocket (`wss://…/ws`) |
| 80/tcp | 인터넷 | Let's Encrypt 인증서 발급(HTTP-01), HTTPS로 이동 |
| 8080/tcp | 127.0.0.1만 | eVoiceOver. Caddy만 접근 |
| 11434/tcp | 127.0.0.1만 | Ollama |

- 인터넷 회선이 80번 포트를 막아 두었어도 Caddy는 443번으로 인증서를 받을 수 있다(TLS-ALPN-01).
- 공인 IP가 바뀌는 회선이면 DDNS로 도메인의 A 레코드를 갱신해야 한다.

### 파일 위치

| 경로 | 내용 | 권한 | 저장소 |
|---|---|---|---|
| `<저장소>/target/release/evoiceover` | 서버 바이너리 (`static/*.html` 포함) | | 제외 |
| `<저장소>/models/supertonic-3/` | TTS 모델 (`scripts/download-models.sh`) | | 제외 |
| `<저장소>/data/evoiceover.db` | SQLite DB | 폴더 700, 파일 600 | **절대 제외** |
| `~/.config/evoiceover/google.env` | `GOOGLE_CLIENT_ID`, `GOOGLE_CLIENT_SECRET` | 600 | 저장소 밖 |
| `~/.config/evoiceover/evoiceover.env` | 운영 설정 (`EVO_PUBLIC_URL`, 허용·관리자 이메일, `KMA_SERVICE_KEY`, `EAIWS_*`) | 600 | 저장소 밖 (이메일·키 = 비공개). 예시는 `deploy/evoiceover.env.example` |
| `~/.config/evoiceover/<토큰 파일>`, `ca.crt` | 웹 검색기 접근 토큰, 검색기 인증서의 CA | 600 | 저장소 밖 |
| `~/.local/share/evoiceover/db-backup/` | DB 보호 훅이 만든 백업 | 700 | 저장소 밖 |
| `/etc/caddy/Caddyfile` | 리버스 프록시 설정 | | 원본 `deploy/Caddyfile` |
| `/etc/systemd/system/evoiceover.service` | 서비스 정의 | | 원본 `deploy/evoiceover.service` |

## 2. 외부 접속 방식 (2026-11-28 결정)

| 항목 | 결정 | 이유 |
|---|---|---|
| 외부 노출 | 도메인 + Caddy(HTTPS) + 공유기 포트포워딩 | Google 로그인은 `localhost`가 아니면 HTTPS 도메인 리디렉션 URI만 허용한다(IP·http 불가). 대화 내용이 제3자를 거치지 않는다 (Cloudflare Tunnel 같은 중계 서비스를 쓰지 않은 이유) |
| 접근 제한 | 이메일 허용 목록 `EVO_ALLOWED_EMAILS` + 사용 신청·관리자 승인 | 외부에 열면 Google 계정이 있는 누구나 로그인해 GPU를 쓸 수 있으므로 |
| eVoiceOver 주소 | `127.0.0.1:8080` 유지 | 프록시를 거치지 않는 접속을 막는다 |
| 실행 형태 | 단일 바이너리 + systemd (컨테이너 안 씀) | 모델 파일과 GPU를 쓰는 Ollama가 이미 호스트에서 돈다 |

## 3. 처음 설치

### 3.1 준비

```bash
mkdir -p ~/workspace && cd ~/workspace
git clone <eVoiceOver 저장소 주소> eVoiceOver
git clone <eAIWebSearch 저장소 주소> eAIWebSearch   # 빌드에 필요 (아래 참고)
cd eVoiceOver
scripts/download-models.sh        # Supertonic 3 모델 → models/supertonic-3 (없으면 서버가 시작하지 않음)
cargo build --release
```

- `Cargo.toml`이 웹 검색기 클라이언트 크레이트를 `../eAIWebSearch/clients/rust/eaiwebsearch-client` 경로로 참조한다. 웹 검색을 쓰지 않더라도 **두 저장소를 같은 폴더에 나란히** 받아야 빌드된다.
- 첫 빌드는 `sherpa-onnx-sys`가 미리 빌드된 정적 라이브러리를 GitHub에서 받는다. 인터넷이 없는 곳에서는 `SHERPA_ONNX_ARCHIVE_DIR`에 그 압축 파일을 둔 폴더를 지정한다.
- Ollama는 미리 설치해 두고, 쓸 모델을 받아 둔다 (`ollama pull gemma4:e4b`). 1장의 Ollama 설정을 적용한다.

### 3.2 설치 절차

1. **도메인**: DNS A 레코드를 공유기의 공인 IP로 지정한다.
2. **공유기**: 서버 PC에 고정 내부 IP를 할당하고, TCP 80·443을 이 PC로 포워딩한다.
3. **Google Cloud 콘솔** → 사용자 인증 정보 → OAuth 클라이언트 ID (웹 애플리케이션)
   - 승인된 리디렉션 URI에 `https://<도메인>/auth/google/callback` 추가 (개발용 `http://localhost:8080/…`는 남겨 둬도 된다)
   - OAuth 동의 화면이 "테스트" 상태면 테스트 사용자로 등록된 계정만 로그인할 수 있다 (최대 100명). 그 이상이거나 일반 공개하려면 "게시"가 필요하다.
   - 허용 목록을 쓰면 scope에 `email`이 추가된다. 민감하지 않은 scope라 별도 심사는 필요 없다.
   - 받은 ID·보안 비밀번호는 **채팅·코드·문서에 붙여 넣지 않고** 서버에서 직접 파일로 만든다.
     ```bash
     mkdir -p ~/.config/evoiceover && touch ~/.config/evoiceover/google.env && chmod 600 ~/.config/evoiceover/google.env
     nano ~/.config/evoiceover/google.env      # GOOGLE_CLIENT_ID=… / GOOGLE_CLIENT_SECRET=…
     ```
4. **설치 스크립트** (저장소 루트에서, 서비스를 돌릴 일반 계정으로)
   ```bash
   deploy/install.sh <도메인>     # 필요한 단계에서만 sudo 비밀번호를 묻는다
   ```
   - `sudo deploy/install.sh <도메인>`으로 실행해도 된다. 이때도 root가 아니라 `SUDO_USER`(원래 계정)의 홈에서 `~/.config/evoiceover/`를 찾고, 서비스 계정과 파일 소유자도 그 계정으로 한다. root로 직접 로그인해 실행하면 거부한다.
   - 시작할 때 `서비스 계정: …, 설정 폴더: …`를 출력하므로 맞는지 확인한다.

   `install.sh`가 하는 일:
   - 바이너리·TTS 모델·`google.env`가 있는지 확인 (`google.env` 내용은 읽지 않는다)
   - `~/.config/evoiceover/evoiceover.env`가 없으면 예시로 만든다 (권한 600, 이미 있으면 그대로 둔다)
   - systemd 서비스 설치, Caddy 설치(`apt`)와 `Caddyfile` 설치(기존 파일은 `.bak.<시각>`으로 백업), 설정 검사
   - ufw가 켜져 있으면 80·443 허용
   - 서비스 활성화와 기동. 수동으로 켠 서버가 8080을 쓰고 있으면 멈추고 알려 준다
5. **허용 목록 입력**: `evoiceover.env`의 `EVO_ALLOWED_EMAILS`를 직접 편집한다 (채팅·문서에 이메일을 적지 않는다).
   ```bash
   nano ~/.config/evoiceover/evoiceover.env    # 예: EVO_ALLOWED_EMAILS=a@example.com,@회사도메인
   sudo systemctl restart evoiceover
   ```
6. **확인**
   ```bash
   systemctl status evoiceover caddy
   curl -sI https://<도메인>/health                 # 200
   journalctl -u evoiceover | grep "허용 목록"       # "로그인 허용 목록 사용 entries=N"
   ```
   외부 회선(휴대폰 LTE 등)으로 `https://<도메인>/`에 접속해 로그인, 음성 재생을 확인한다. 목록에 없는 계정은 403(관리자 미설정) 또는 사용 신청 화면(관리자 설정)이 나와야 한다.

### 3.3 선택 기능

**사용 신청과 관리 화면**: `evoiceover.env`에 `EVO_ADMIN_EMAILS`(관리자 이메일, 허용 목록과 같은 형식)를 넣고 재시작한다.
- 허용 목록 밖의 사람이 Google로 로그인하면 403 대신 `/apply`(사용 신청)로 간다. 메모(이름·소속·목적)를 적어 신청한다.
- 관리자는 첫 화면의 "Admin" 버튼(관리자에게만 보임) 또는 `https://<도메인>/admin`에서 승인·거절한다. 새 신청 알림은 없으므로 가끔 확인한다.
- 같은 화면에서 **최대 승인 인원**(비우면 제한 없음), 모든 사용자가 쓰는 **답변 모델**, **날씨 기본 지역**을 정한다. 모두 DB(`app_settings`)에 저장되어 재시작 후에도 유지된다. 정원이 차면 승인 버튼이 막히고 신청은 대기로 받는다. 모델을 바꾸면 새 모델을 GPU에 올리는 동안 답변이 잠시 늦어진다.
- 승인된 사람은 다시 로그인하면 바로 쓸 수 있다. "승인 취소"하면 그 사람의 세션이 바로 지워진다.
- 관리자는 허용 목록에 없어도 항상 로그인된다. 관리자를 목록에서 빼도 이미 로그인한 관리자 세션은 남으므로 `revoke-sessions`로 끊는다. 관리자로 지정한 직후에는 다시 로그인해야 관리자 세션이 된다.

**날씨 답변**: 공공데이터포털(data.go.kr)에서 "기상청_단기예보 조회서비스"를 활용 신청해 서비스 키를 받는다 (승인 후 실제로 동작하기까지 1~2시간 걸릴 수 있음).
- `evoiceover.env`(600)에 `KMA_SERVICE_KEY=<키>`를 넣고 재시작한다. 포털의 Encoding·Decoding 키 어느 쪽이든 된다. 키는 채팅·문서·저장소에 남기지 않는다.
- 확인: `journalctl -u evoiceover | grep 날씨` → "날씨 기능 활성 (기상청)". 날씨 질문 후 "날씨 조회 region=…" 또는 "날씨 조회 실패 error=…"(키 미등록이면 `SERVICE_KEY_IS_NOT_REGISTERED_ERROR`).

**웹 검색**: 같은 내부망의 AI 웹 검색기(`eAIWebSearch`)를 쓴다.
- 검색기 쪽: 그 저장소의 `deploy/README.md`대로 설치하고, `EAIWS_ALLOWED_CLIENTS`에 이 PC의 내부 IP를 넣는다. 검색기 인증서의 SAN에 검색기 IP가 들어 있어야 한다.
- 검색기 쪽에서 받은 파일을 `~/.config/evoiceover/`에 둔다(모두 600): 접근 토큰 파일(32자 이상), 검색기 인증서의 CA(`ca.crt`), mTLS를 켰다면 클라이언트 인증서+키 PEM. 토큰 값은 채팅·문서·저장소에 남기지 않는다.
- `evoiceover.env`에 경로만 적고 재시작한다.
  ```
  EAIWS_URL=https://<검색기 IP>:8443
  EAIWS_TOKEN_FILE=/home/<계정>/.config/evoiceover/api.token
  EAIWS_CA_FILE=/home/<계정>/.config/evoiceover/ca.crt
  # EAIWS_CLIENT_PEM_FILE=…   (mTLS일 때만)
  # EAIWS_TIMEOUT_SECS=12
  ```
- 확인: `journalctl -u evoiceover | grep 웹` → "웹 검색 활성 (내부망 검색기, 명시 요청 시에만)". 채팅에서 "요즘 기준금리 검색해줘" → 로그 "웹 검색 kind=\"ok\" elapsed_ms=…" (실패면 `kind="failed"`와 "웹 검색 실패 kind=transport|unauthorized|…").

### 3.4 운영 서버로 바뀌는 점

- `EVO_PUBLIC_URL`이 `https://<도메인>`이 되면, 세션 쿠키에 `Secure`가 붙고 WebSocket `Origin`도 그 도메인이어야 한다. 따라서 운영 서버는 **도메인 주소로만** 쓸 수 있다 (`http://localhost:8080`에서는 로그인·WebSocket이 동작하지 않음).
- 개발·측정은 별도 인스턴스로 한다.
  ```bash
  EVO_BIND=127.0.0.1:18080 EVO_PUBLIC_URL=http://localhost:18080 EVO_DB_PATH=data/dev.db cargo run --release
  ```
  `bench_voice.py`는 쿠키를 직접 만들어 쓰므로 운영 서버(`--url http://127.0.0.1:8080`)에도 그대로 쓸 수 있다.
- 허용 목록을 줄여도 이미 로그인한 세션(최대 30일)은 남는다. 바로 끊으려면 `./target/release/evoiceover revoke-sessions` (모든 세션 삭제 → 모두 다시 로그인).

## 4. 운영

### 자주 쓰는 명령

```bash
sudo systemctl status|restart|stop evoiceover     # 서버
journalctl -u evoiceover -f                       # 서버 로그 (대화 내용은 남지 않는다)
journalctl -u caddy -f                            # 접속·인증서 로그
ollama ps                                         # 모델이 100% GPU인지 확인

# 설정 변경: ~/.config/evoiceover/evoiceover.env 편집 후
sudo systemctl restart evoiceover
```

### 업데이트 배포

```bash
cd ~/workspace/eVoiceOver && git pull
(cd ../eAIWebSearch && git pull)                  # 검색기 클라이언트 크레이트가 바뀌었을 때
cargo test && cargo build --release
sudo systemctl restart evoiceover                 # DB 마이그레이션은 시작할 때 자동 적용
journalctl -u evoiceover -n 30                    # 아래 "시작 로그" 확인
```

- `static/*.html`도 바이너리에 들어가므로 화면만 바꿔도 다시 빌드하고 재시작한다.
- 마이그레이션이 있는 업데이트 전에는 서비스를 멈춘 상태에서 DB를 저장소 밖으로 복사해 둔다 (`data/evoiceover.db`와 `-wal`·`-shm` 파일, 권한 600 유지).

### 시작 로그로 확인할 것

| 로그 | 뜻 |
|---|---|
| `listening on http://127.0.0.1:8080` | 서버 기동 완료 |
| `로그인 허용 목록 사용 entries=N` | 허용 목록 적용 (이메일은 찍히지 않는다) |
| `날씨 기능 활성 (기상청)` | `KMA_SERVICE_KEY` 있음 |
| `웹 검색 활성 … url=…` | `EAIWS_URL`·토큰·CA 읽음. CA가 없으면 경고 |
| `LLM 모델 예열 …` (실패 시 경고) | Ollama 연결 상태. 실패해도 첫 요청 때 적재된다 |

### 문제 해결

| 증상 | 원인·조치 |
|---|---|
| 첫 음성이 3~5배 느림 | `ollama ps`가 `100% GPU`가 아님. 재부팅 직후 GPU 준비 전에 Ollama가 시작된 경우 → `sudo systemctl restart ollama`. 다른 작업의 모델이 VRAM을 차지해도 일부가 CPU로 내려간다 |
| 1시간 넘게 쉰 뒤 첫 답이 늦음 | 모델이 내려간 콜드 스타트 (`OLLAMA_KEEP_ALIVE=1h`). 정상 |
| `systemctl restart` 때 "unit file … changed on disk. Run 'systemctl daemon-reload'" 경고 | systemd 259에서 SSH 접속 등으로 `/run/systemd/transient`가 바뀌면 모든 유닛에 이 표시가 뜬다. 서비스 파일을 고치지 않았다면 무시해도 된다. 고쳤다면 `sudo systemctl daemon-reload` 후 재시작 |
| 시간을 물으면 엉뚱한 연도 | 서버 시계 확인 (`timedatectl`: KST, 동기화). 서버는 매 질문에 현재 한국 시각을 붙인다 |
| 웹 검색이 항상 "지금은 검색할 수 없다" | 로그 `웹 검색 실패 kind=…`: `transport`(TLS·연결. 검색기 인증서 SAN에 IP가 있는지, `EAIWS_CA_FILE`이 맞는 CA인지), `unauthorized`(토큰), 그 밖에 검색기 IP 허용 목록 |
| 로그인 후 WebSocket 403 | 브라우저 주소가 `EVO_PUBLIC_URL`과 다름 (예: IP로 접속) |
| 날씨 답이 "확인할 수 없다" | 로그 `날씨 조회 실패 error=…`. 키 미등록·만료 확인 |

## 5. 남은 운영 과제

- 요청 횟수 제한(rate limit)
- DB 정기 백업 자동화
- Google 동의 화면 게시와 개인정보처리방침
- 음성 전송 압축(Opus) 검토: 지금은 응답 하나당 약 88 KB/초, 5명이면 약 3.5 Mbps 업로드
