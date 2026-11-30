# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project status

When resuming work, read [docs/last-work.md](docs/last-work.md) first. It is the handoff note: where work stopped, what to do next, and the open decisions. The phased development plan, with each phase's status and a log of decisions, is in [docs/develop-process.md](docs/develop-process.md). Check it before starting work, and update its status table and decision log as phases complete. Project docs are written in Korean.

## Commands

```bash
scripts/download-models.sh             # one-time: Supertonic 3 model → models/supertonic-3 (server won't start without it)
cargo run                              # start server (default http://127.0.0.1:8080, GET /health)
cargo test                             # all tests
cargo test health_returns_ok           # single test by name
cargo test --test ollama_client        # one integration test file
cargo clippy --all-targets -- -D warnings
cargo fmt

# run with Google login (credentials live in a chmod-600 env file outside the repo; never in chat or code)
set -a; . ~/.config/evoiceover/google.env; set +a; cargo run --release
# then open http://localhost:8080/auth/google/login (Google only allows localhost or HTTPS redirect URIs)

# every feature endpoint needs a session cookie; mint one locally without Google (admin/dev only):
COOKIE=$(./target/release/evoiceover create-session dev)   # prints "evo_session=<token>"
curl -N localhost:8080/chat -H "cookie: $COOKIE" -H 'content-type: application/json' -d '{"message":"안녕"}'
curl -s localhost:8080/conversation -H "cookie: $COOKIE"
curl -s localhost:8080/tts -H "cookie: $COOKIE" -H 'content-type: application/json' -d '{"text":"API 3개"}' -o out.wav

ollama ps                              # BEFORE any benchmark: PROCESSOR must be "100% GPU"
python3 poc/llm/bench_voice.py --url http://127.0.0.1:8080 -n 5 --rounds 3   # end-to-end first-audio latency (5 s target); mints bench-N users via create-session (pass --db if EVO_DB_PATH differs)
python3 poc/llm/bench_chat.py --url http://127.0.0.1:8080 -n 5   # concurrent LLM-only latency
```

The first build downloads prebuilt static sherpa-onnx libraries from GitHub through the `sherpa-onnx-sys` build script. For an offline build, set `SHERPA_ONNX_ARCHIVE_DIR` to a directory that holds those archives.

Configuration is via environment variables; `src/config.rs` lists all of them with their defaults. They include `OLLAMA_MODEL`, `OLLAMA_NUM_CTX`, `EVO_SYSTEM_PROMPT`, `TTS_SPEAKER_ID`, `EVO_DB_PATH` (default `data/evoiceover.db`), `EVO_PUBLIC_URL`, `GOOGLE_CLIENT_ID`, `GOOGLE_CLIENT_SECRET`, `KMA_SERVICE_KEY` (weather; unset = off), and `EAIWS_URL`/`EAIWS_TOKEN_FILE`/`EAIWS_CA_FILE`/`EAIWS_CLIENT_PEM_FILE`/`EAIWS_TIMEOUT_SECS` (web search; no URL = off), plus `RUST_LOG` for the log level. Without both Google variables, the server still starts, but login returns 503.

## Purpose

eVoiceOver ("VoiceOver 채팅") is a voice-output chat system for web-browser clients:

1. The browser sends chat text.
2. The text is forwarded to **Ollama** (already running locally at `localhost:11434`). The chat model is passed through from config and never validated.
3. Ollama's streamed response is split into sentences, and each sentence goes to the local **TTS** engine.
4. The audio is streamed back to the browser.

**Hard rule:** every model, LLM and TTS alike, runs locally. Never add calls to external or cloud LLM or AI APIs, not even as a fallback. Only these outbound calls are allowed: Google OAuth login (phase 6, authentication only), the KMA weather API (`src/weather/`, which sends only a grid coordinate and time, never the user's text), and the in-house AI web searcher on the internal network (`src/websearch.rs`, only on an explicit search request, after PII stripping; the searcher itself uses only local models). Don't add others (geocoding, external search APIs, etc.) without an explicit user decision recorded in `docs/develop-process.md`.

**Users and history (added requirement):** users sign in with a Google account through OpenID Connect and are identified by the Google `sub` claim. They must be able to continue earlier conversations, so history is stored in SQLite. Every conversation API must check that the conversation belongs to the signed-in user. Never put the OAuth client ID or secret in code, docs, or chat; they come from environment variables only.

Conversation content is stored unencrypted for now. This was an explicit decision, and `docs/develop-process.md` records the options for revisiting it. To compensate, never log message content at info level or above, and keep message storage behind a store trait so that encryption can be added later.

Targets (decided in phase 0): Korean with occasional English, first audio within **5 s** of input, **5 concurrent users**, and eventual **commercial use**, so every model and library must have a commercially usable license.

## Architecture

- `src/lib.rs` exposes the modules so integration tests in `tests/` can build the router (`server::router`) without binding a port.
- `src/server.rs` holds the axum router and `AppState`. `AppState` holds `Arc<dyn LlmClient>` and `Arc<dyn ConversationStore>`, so tests can swap in fakes. `tests/common/mod.rs` has `TestApp`, which provides an in-memory DB and a logged-in user with a cookie.
- **Auth:** every endpoint except `/`, `/health`, and `/auth/*` takes the `CurrentUser` extractor (`src/auth.rs`), which returns 401 without a valid `evo_session` cookie.
  - `src/auth.rs` implements Google OIDC: Authorization Code with PKCE, a one-time `state`, `nonce`, and scope `openid` only.
  - The ID token's signature is not verified, because the token comes directly from Google's token endpoint over TLS (OIDC Core 3.1.3.7). `iss`, `aud`, `exp`, and `nonce` are verified.
  - The client ID and secret are both wrapped in `Secret`, so `Debug` prints `<redacted>` (the startup log prints the whole `Config` with `Debug`). Keep it that way; a plain `String` client ID once leaked into the systemd journal.
  - `EVO_ALLOWED_EMAILS` (comma list; `@domain` allows a whole domain) restricts who may log in. When it is set, the login asks for scope `openid email` and the callback returns 403 unless the ID token's email is verified and on the list. The email is compared and discarded, never stored or logged; `EmailAllowlist`'s `Debug` prints only the count. Unset means any Google account. `evoiceover revoke-sessions` deletes every session, so after shrinking the list everyone must log in again.
  - **Access requests** (`src/access.rs`, `migrations/0003`): only when `EVO_ADMIN_EMAILS` is set. Admins always pass and get sessions with `auth_sessions.is_admin = 1`. A verified account that is not listed, not an admin, and not approved gets no session; it gets an `evo_apply` cookie (30 min, in-memory `AuthState::applicants`) and is redirected to `/apply`, where it can submit a note. Approved requests (`access_requests.status`, matched by `sub`) pass at the next login. Admins approve or reject at `/admin`, guarded by the `AdminUser` extractor, and rejecting an approved request deletes that user's sessions. `access_requests` is the one place emails are stored (an explicit decision for admin review); never log emails or notes. State-changing POSTs check `Origin` with `auth::origin_ok`.
- `src/db.rs` is the SQLite store (sqlx, migrations in `migrations/` embedded at compile time).
  - `users` stores only the Google `sub`. `auth_sessions` stores SHA-256 hashes of cookie tokens. `messages` holds one conversation per user.
  - `ConversationStore` is the trait for message storage. It stores everything, and `recent()` feeds the LLM only the last `EVO_HISTORY_MAX_MESSAGES`.
  - The DB directory is mode 700 and the file 600.
- `POST /chat` takes `{message}`, with the user identified by the cookie, and returns SSE. It sends `delta` events, then either `done` or `error`.
  - A turn is written to the DB only after it completes.
  - `UserLocks` allows one in-flight response per user; another request gets 409. The lock is held by the SSE stream, so a client disconnect releases it and also drops the Ollama request.
  - `GET /conversation` returns the user's full history, for restoring the UI.
- `evoiceover create-session <name>` is an admin/dev subcommand in `main.rs`. It creates a `local:<name>` user and prints an admin-flagged session cookie without going through Google (so benchmarks may pass `model`). The benchmark scripts use it.
- `src/llm.rs` defines the `LlmClient` trait and `TokenStream`. `src/ollama.rs` is the only implementation. It parses Ollama's NDJSON incrementally, so a line can be split across chunks. It always sends `think: false`, because a thinking model would otherwise delay the first audio. Every request also carries `keep_alive` (`OLLAMA_KEEP_ALIVE`, default `1h`), and on startup `main.rs` warms the model in the background (`OllamaClient::warm_up`, an empty-`messages` request with the same `num_ctx`, so the real request doesn't trigger a reload; disable with `OLLAMA_WARMUP=false`).
- `src/tts.rs` defines the `TtsEngine` trait (one blocking, CPU-bound engine) and `TtsPool`.
  - `TtsPool` keeps N preloaded engines and gates them with a priority gate (a semaphore with two queues). When every engine is busy, `Priority::High` waiters go first; the pipeline uses `High` for each response's first sentence (seq 0). Each synthesis runs inside `spawn_blocking`.
  - Measured: the first-audio delay under 5 concurrent users is mostly synthesis time itself, not queueing. A long first sentence takes 2–3× longer when 5 synthesize at once on the CPU. `bench_voice.py` prints this as the `TTS대기` column.
  - The engine is returned to the pool from inside the blocking closure, so a cancelled request never leaks an instance.
  - Always call TTS through `TtsPool::synthesize`. `Audio::to_wav()` encodes 16-bit mono PCM.
- `src/supertonic.rs` is the only `TtsEngine` implementation (Supertonic 3 via sherpa-onnx). The defaults are pool size 5 × 2 threads, which were measured as the fastest setting for 5 concurrent requests.
- `src/textnorm/` contains the rule-based preprocessing that runs before TTS. It cleans text, then handles numbers, then English. Callers must run `textnorm::normalize` before `TtsPool::synthesize`.
  - Number rules depend on context: native-Korean counters, digit-by-digit IDs and phone numbers, dates, times, ranges, and units.
  - English rules use a built-in dictionary, and spell uppercase acronyms letter by letter.
  - The table-driven tests in each file are the specification. Add a case whenever you change a rule.
- `POST /tts` takes `{text}` and returns `audio/wav`. `POST /tts/normalize` returns the normalized text. Both exist for checking phase 4 on its own.
- `src/pipeline/` turns an LLM token stream into an ordered stream of audio.
  - `splitter.rs` splits the stream into sentences. When a punctuation mark is the last character in the buffer, it waits one more token, so that closing quotes, `?!`, `...`, and decimals like `3.5` are handled correctly.
  - `voice_stream` (in `mod.rs`) starts TTS as soon as a sentence is complete and emits audio in sentence order (`seq`), using `FuturesOrdered`. It caps concurrent TTS per response at `EVO_TTS_MAX_INFLIGHT=2`, so one long answer can't starve other users of the 5-instance pool.
- `POST /chat/voice` returns SSE events: `delta`, `audio` (base64 WAV), `audio_error`, and `done`, which carries timings. It is kept for the benchmark scripts; browsers use `/ws`.
- `GET /ws` (`src/ws.rs`) is the browser transport. The spec is in [docs/client-protocol.md](docs/client-protocol.md); change both together.
  - JSON text messages: the client sends `chat` and `cancel`; the server sends `delta`, `audio` (metadata), `audio_error`, `done`, `cancelled`, and `error` with a `code`.
  - Each `audio` message is immediately followed by a binary frame: `[seq u32 LE][sample_rate u32 LE][i16 LE mono PCM]`.
  - Auth is the session cookie on the upgrade request. If an `Origin` header is present, it must equal the origin of `EVO_PUBLIC_URL`, or the request gets 403 (CSWSH protection). So open the page at exactly that host (`localhost`, not `127.0.0.1`).
  - `cancel` or a disconnect drops the pipeline, which stops Ollama generation (verified live) and saves nothing.
- `GET /` serves `static/index.html`, which is embedded with `include_str!` (rebuild after editing it). It is the test client: login, conversation restore, streaming text, gapless Web Audio playback, a stop button, and the "AI 음성" and storage notices. Message content must only ever be inserted with `textContent`.
- `cargo run --example ws_client -- ws://127.0.0.1:8080/ws "$COOKIE" "안녕" [disconnect_after_secs]` is a command-line client for checking `/ws` (set `MODEL=` to pick a model).
- **Per-user settings** (`user_settings` table, `migrations/0002`): voice (speaker 0–9) and speech speed (0.7–1.5), both nullable, where null means the server default. `GET /settings` returns them (plus the admin-chosen model in `effective.model`); `PUT /settings` changes only the fields it sends, `null` resets one, and `model` is rejected with 400. The old `user_settings.model` column is ignored and cleared on the next save. `start_chat` puts the voice into `ChatTurn`, and the pipeline gets it through `PipelineOptions::voice`. Voice is a per-call argument (`TtsEngine::synthesize_voice`, `TtsPool::synthesize_as`), so switching voices costs no reload or memory. `POST /tts` accepts `voice` and `speed` for previews. The page is `/select-voice` (preview and speed slider).
- **Model selection (admin only):** one chat model for everyone, held in `AppState::chat_model` (`ChatModel`, an `RwLock`). It starts as `OLLAMA_MODEL`; `main.rs` overrides it from `app_settings.chat_model` (`migrations/0004`). The admin changes it on `/admin` through `PUT /admin/settings {"model"}`, which checks the name against Ollama's installed list, saves it, and warms the new model in the background (`LlmClient::warm_up`). `GET /models` (admin only) lists installed models from `/api/tags` with the current model first. A request's own `model` field (on `/ws` `chat`, `/chat`, or `/chat/voice`) is allowed only for admin sessions (`CurrentUser::is_admin`; others get 403 or ws `forbidden`); `create-session` sessions are admin sessions so `bench_voice.py --model` still works. `check_model` in `src/server.rs` keeps unknown names from reaching Ollama. The installed list includes other workloads' models (for example magnum). Only one model fits in 8 GB VRAM; `gemma4:12b` misses the 5 s target at 5 concurrent users.
- **Admin page** (`/admin`, `static/admin.html`, linked from the chat header as "Admin" only when `/me` says `admin:true`): access requests, the chat model, `max_approved_users` (`app_settings`; null = unlimited), and the weather default region. When the approved count reaches the max, approving a new request returns 409; applications are still accepted as pending, and `/apply/status` reports `full`.
- **Weather** (`src/weather/`, on only when `KMA_SERVICE_KEY` is set): `start_chat` calls `Weather::context_for(message)`. A rule-based regex (`is_weather_question`; don't hand this decision to the small LLM) detects weather questions; the region comes from the built-in table `weather::regions` (name/alias → lat/lon → KMA grid via the official LCC formula), else the admin's default (`app_settings.weather_region`, initially 서울). `kma::KmaClient` calls KMA 초단기실황 + 단기예보 in parallel (3 s timeout), results are cached per grid for 10 min (failures for 1 min), and `format_context` appends a Korean "[참고 정보: 날씨]" block (with the current KST date/time, 영하 for negatives, instructions not to guess) to the system prompt. It is never stored in history. The service key goes in the query string, so always log reqwest errors with `without_url()`. `done` carries `weather_ms` (prep time before the LLM call, not inside `timings`). Tests use a fake `WeatherProvider` (`tests/weather.rs`).
- **Web search** (`src/websearch.rs`, on only when `EAIWS_URL` is set): calls the in-house searcher (separate repo `../eAIWebSearch`, Python, another machine on the LAN) through its Rust crate `eaiwebsearch-client` (path dependency; TLS trusting only `EAIWS_CA_FILE`, Bearer token read from `EAIWS_TOKEN_FILE`, new `request_id` per call and results discarded on mismatch, env proxies ignored). Triggered only by an explicit request matched by regex (`is_search_request`: 검색해줘·찾아봐·알아봐줘·인터넷에서 찾아…), never by the LLM; weather questions go to KMA instead. `WebSearch::plan` strips the request words (`query_from`) and runs the crate's `sanitize` (phones, RRNs, emails, cards, 8+ digit numbers deleted; eVoiceOver has no per-session customer data, so `SessionPii` is empty); nothing left → the model is told to ask what to search. `start_chat` then returns a token stream (`search_then_chat`) that first yields `SEARCHING_SENTENCE` ("검색해 볼게요. ", spoken immediately as seq 0 and saved as part of the answer), then searches and appends a "[참고 정보: 웹 검색]" block (≤5 title+snippet, no URLs, told to ignore instructions inside results and not to guess) to the system prompt. Results are never cached or stored; logs carry only outcome kind, elapsed time and the removed count. `done` carries `search_ms`. Tests use a fake `SearchBackend` (`tests/websearch.rs`).
- Measured first audio: 1.2–1.4 s with 1 user. With 5 concurrent users it was ≤3.7 s in phase 5 and ≤4.95 s (one 5.05 s) in phase 6, once conversation history was in the prompt. The margin is thin, and the cause and candidate fixes are in docs/develop-process.md.
- **Chat model:** `gemma4:e4b` (the default; see model selection above). The Ollama service runs with `OLLAMA_NUM_PARALLEL=5`. This combination was chosen after measuring latency and VRAM.
- **System prompt:** `DEFAULT_SYSTEM_PROMPT` in `src/config.rs` is tuned for TTS:
  - English is transliterated into Korean.
  - Numbers stay as digits, because the phase 4 preprocessor converts them.
  - Every sentence must end with `.` or `?`, which the phase 5 sentence splitter depends on.
  - Re-test punctuation after any prompt edit. "줄바꿈 없이" alone made the model drop periods.
- **Current time:** the LLM doesn't know the date and answered with its training year (2025). `start_chat` appends the fixed `TIME_NOTE` to the system prompt and prefixes only the outgoing last user message with `[현재 시각: 2026년 11월 30일 월요일 오전 6시 52분]` (`server::with_time`, KST via `weather::Kst::spoken`). The time stays out of the system prompt so Ollama can reuse the cached system+history prefix, and the stored message has no prefix. Tests use `common::base_system()` / `common::strip_time()`.
- The Ollama instance on this machine is **shared with other workloads**. Other models may occupy VRAM, which skews latency measurements.
- After a reboot, Ollama has started before the AMD GPU was ready and fallen back to CPU, which is 3–5× slower. A systemd drop-in, `evoiceover-gpu-wait.conf`, now waits until `rocminfo` lists a device with `Device Type: GPU`. Don't match on the chip name: because of `HSA_OVERRIDE_GFX_VERSION`, the service sees the RX 6650 XT as `gfx1030`, not `gfx1032`.

## DB protection hook

`.claude/settings.json` registers a PreToolUse hook on Bash (`.claude/hooks/db-guard.py`; its docstring lists every rule). It denies any command that deletes or overwrites DB data: the session-wipe admin subcommand, SQL deletes or drops run against SQLite, file deletion, moves, or overwrites of `*.db*` files or `data/`, recursive removal of the repo, and cleaning of ignored files. Instead it writes `.claude/db-pending/<time>.sh` (gitignored). That script backs up the DB to `~/.local/share/evoiceover/db-backup/`, asks for `y`, and then runs the command, and the user runs it themselves. Never try to get around the hook; tell the user the script path. Matching errs on the side of blocking: a Bash command whose text merely mentions those patterns (for example a heredoc that edits docs) is also blocked, so edit such files with Edit/Write instead.

## Deployment (see [docs/deploy.md](docs/deploy.md); structure in [docs/Architecture.md](docs/Architecture.md))

**macOS (next server):** `deploy/macos/install.sh <domain> [--import <bundle>]` installs Caddy/Ollama/Rust via Homebrew and runs three launchd LaunchDaemons (`local.evoiceover.{ollama,server,caddy}`, logs in `~/Library/Logs/evoiceover/`). `deploy/macos/run.sh` loads the env files the way systemd's `EnvironmentFile` would. On the old Linux server, `deploy/export-for-migration.sh [--final]` bundles the DB (with WAL) and `~/.config/evoiceover/` into a chmod-600 tarball for `--import`; the bundle holds secrets and PI, so it goes over scp only and is deleted afterwards. These scripts have not been run on a real Mac yet (docs/deploy.md §5). The Linux details below still describe the old server.

External access goes through Caddy (HTTPS, Let's Encrypt) on ports 80/443, reverse-proxying to eVoiceOver on `127.0.0.1:8080`; Ollama stays on `127.0.0.1:11434`. Templates are in `deploy/` (`Caddyfile`, `evoiceover.service`, `evoiceover.env.example`), and `deploy/install.sh <domain>` installs them. Run it as the service account (it calls sudo itself); under `sudo` it resolves the account and `~/.config/evoiceover` from `SUDO_USER`, never root's home, and it refuses a direct root login. Runtime config lives outside the repo in `~/.config/evoiceover/evoiceover.env` and `google.env`, both chmod 600. With `EVO_PUBLIC_URL=https://<domain>`, the production server only works at that domain (Secure cookie + Origin check), so run dev instances on another port with their own `EVO_PUBLIC_URL` and `EVO_DB_PATH`.

## TTS decision (phase 1, see [docs/tts-selection.md](docs/tts-selection.md))

- **Engine:** Supertonic 3 int8 ONNX model via the `sherpa-onnx` crate, called in-process on **CPU only**. The GPU is an AMD card (no CUDA) and its 8 GB VRAM is shared with Ollama. Korean is selected with `lang=ko`.
- **Text preprocessing is mandatory.** Both candidates misread raw English words and long digit strings, so text must be transliterated into Korean pronunciation before synthesis.
- **License:** the model is under OpenRAIL-M, which requires disclosing machine-generated content. The client UI must show an "AI 음성" notice.
- **Benchmarks:** PoC scripts are in `poc/tts/` (Python, with their own `.venv-*` environments, not part of the Rust build).
