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

Configuration is via environment variables; `src/config.rs` lists all of them with their defaults. They include `OLLAMA_MODEL`, `OLLAMA_NUM_CTX`, `EVO_SYSTEM_PROMPT`, `TTS_SPEAKER_ID`, `EVO_DB_PATH` (default `data/evoiceover.db`), `EVO_PUBLIC_URL`, `GOOGLE_CLIENT_ID`, and `GOOGLE_CLIENT_SECRET`, plus `RUST_LOG` for the log level. Without both Google variables, the server still starts, but login returns 503.

## Purpose

eVoiceOver ("VoiceOver 채팅") is a voice-output chat system for web-browser clients:

1. The browser sends chat text.
2. The text is forwarded to **Ollama** (already running locally at `localhost:11434`). The chat model is passed through from config and never validated.
3. Ollama's streamed response is split into sentences, and each sentence goes to the local **TTS** engine.
4. The audio is streamed back to the browser.

**Hard rule:** every model, LLM and TTS alike, runs locally. Never add calls to external or cloud LLM or AI APIs, not even as a fallback. Google OAuth login (phase 6) is the one allowed external call, and it is for authentication only.

**Users and history (added requirement):** users sign in with a Google account through OpenID Connect and are identified by the Google `sub` claim. They must be able to continue earlier conversations, so history is stored in SQLite. Every conversation API must check that the conversation belongs to the signed-in user. Never put the OAuth client ID or secret in code, docs, or chat; they come from environment variables only.

Conversation content is stored unencrypted for now. This was an explicit decision, and `docs/develop-process.md` records the options for revisiting it. To compensate, never log message content at info level or above, and keep message storage behind a store trait so that encryption can be added later.

Targets (decided in phase 0): Korean with occasional English, first audio within **5 s** of input, **5 concurrent users**, and eventual **commercial use**, so every model and library must have a commercially usable license.

## Architecture

- `src/lib.rs` exposes the modules so integration tests in `tests/` can build the router (`server::router`) without binding a port.
- `src/server.rs` holds the axum router and `AppState`. `AppState` holds `Arc<dyn LlmClient>` and `Arc<dyn ConversationStore>`, so tests can swap in fakes. `tests/common/mod.rs` has `TestApp`, which provides an in-memory DB and a logged-in user with a cookie.
- **Auth:** every endpoint except `/`, `/health`, and `/auth/*` takes the `CurrentUser` extractor (`src/auth.rs`), which returns 401 without a valid `evo_session` cookie.
  - `src/auth.rs` implements Google OIDC: Authorization Code with PKCE, a one-time `state`, `nonce`, and scope `openid` only.
  - The ID token's signature is not verified, because the token comes directly from Google's token endpoint over TLS (OIDC Core 3.1.3.7). `iss`, `aud`, `exp`, and `nonce` are verified.
  - The client secret is wrapped in `Secret`, so `Debug` prints `<redacted>`. Keep it that way.
- `src/db.rs` is the SQLite store (sqlx, migrations in `migrations/` embedded at compile time).
  - `users` stores only the Google `sub`. `auth_sessions` stores SHA-256 hashes of cookie tokens. `messages` holds one conversation per user.
  - `ConversationStore` is the trait for message storage. It stores everything, and `recent()` feeds the LLM only the last `EVO_HISTORY_MAX_MESSAGES`.
  - The DB directory is mode 700 and the file 600.
- `POST /chat` takes `{message}`, with the user identified by the cookie, and returns SSE. It sends `delta` events, then either `done` or `error`.
  - A turn is written to the DB only after it completes.
  - `UserLocks` allows one in-flight response per user; another request gets 409. The lock is held by the SSE stream, so a client disconnect releases it and also drops the Ollama request.
  - `GET /conversation` returns the user's full history, for restoring the UI.
- `evoiceover create-session <name>` is an admin/dev subcommand in `main.rs`. It creates a `local:<name>` user and prints a session cookie without going through Google. The benchmark scripts use it.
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
- **Per-user settings** (`user_settings` table, `migrations/0002`): model, voice (speaker 0–9), and speech speed (0.7–1.5), all nullable, where null means the server default. `GET /settings` returns them; `PUT /settings` changes only the fields it sends, and `null` resets one. `start_chat` reads them into `ChatTurn` (`model`, `voice`), and the pipeline gets the voice through `PipelineOptions::voice`. Voice is a per-call argument (`TtsEngine::synthesize_voice`, `TtsPool::synthesize_as`), so switching voices costs no reload or memory. `POST /tts` accepts `voice` and `speed` for previews. The pages are `/select-voice` (preview and speed slider) and `/select-model`.
- **Model selection:** the user picks a chat model on `GET /select-model` (`static/select-model.html`), and it is saved in their settings. A request's own `model` field (on `/ws` `chat`, `/chat`, or `/chat/voice`) overrides it for that one question; the benchmarks use this. If the saved model was removed from Ollama, `model_for` falls back to the default. The choices are every model installed in Ollama, read fresh from `/api/tags` (`LlmClient::installed_models`) whenever the page loads; `GET /models` returns them with `OLLAMA_MODEL` (`AppState::default_model`) first. `check_model` in `src/server.rs` checks every requested or saved model against the installed list, so unknown names get 400 and never reach Ollama. The list includes other workloads' models (for example magnum), and nothing filters them yet. Only one model fits in 8 GB VRAM, so mixing models across users forces reloads for everyone; `gemma4:12b` misses the 5 s target at 5 concurrent users. `bench_voice.py --model` measures a specific model.
- Measured first audio: 1.2–1.4 s with 1 user. With 5 concurrent users it was ≤3.7 s in phase 5 and ≤4.95 s (one 5.05 s) in phase 6, once conversation history was in the prompt. The margin is thin, and the cause and candidate fixes are in docs/develop-process.md.
- **Chat model:** `gemma4:e4b` (the default; see model selection above). The Ollama service runs with `OLLAMA_NUM_PARALLEL=5`. This combination was chosen after measuring latency and VRAM.
- **System prompt:** `DEFAULT_SYSTEM_PROMPT` in `src/config.rs` is tuned for TTS:
  - English is transliterated into Korean.
  - Numbers stay as digits, because the phase 4 preprocessor converts them.
  - Every sentence must end with `.` or `?`, which the phase 5 sentence splitter depends on.
  - Re-test punctuation after any prompt edit. "줄바꿈 없이" alone made the model drop periods.
- The Ollama instance on this machine is **shared with other workloads**. Other models may occupy VRAM, which skews latency measurements.
- After a reboot, Ollama has started before the AMD GPU was ready and fallen back to CPU, which is 3–5× slower. A systemd drop-in, `evoiceover-gpu-wait.conf`, now waits until `rocminfo` lists a device with `Device Type: GPU`. Don't match on the chip name: because of `HSA_OVERRIDE_GFX_VERSION`, the service sees the RX 6650 XT as `gfx1030`, not `gfx1032`.

## TTS decision (phase 1, see [docs/tts-selection.md](docs/tts-selection.md))

- **Engine:** Supertonic 3 int8 ONNX model via the `sherpa-onnx` crate, called in-process on **CPU only**. The GPU is an AMD card (no CUDA) and its 8 GB VRAM is shared with Ollama. Korean is selected with `lang=ko`.
- **Text preprocessing is mandatory.** Both candidates misread raw English words and long digit strings, so text must be transliterated into Korean pronunciation before synthesis.
- **License:** the model is under OpenRAIL-M, which requires disclosing machine-generated content. The client UI must show an "AI 음성" notice.
- **Benchmarks:** PoC scripts are in `poc/tts/` (Python, with their own `.venv-*` environments, not part of the Rust build).
