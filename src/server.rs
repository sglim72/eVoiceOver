//! HTTP 엔드포인트.
//!
//! `/`(테스트 Client 화면)와 `/health`를 뺀 모든 기능 엔드포인트는 로그인이 필요하다 ([`CurrentUser`]).
//! 브라우저용 음성 채팅은 WebSocket `/ws`([`crate::ws`])로 한다.
//! 대화는 사용자당 하나이며, 로그인한 사용자 본인의 대화만 읽고 쓸 수 있다.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex, OnceLock};

use axum::http::header;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures_util::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::OwnedMutexGuard;

use crate::access::AdminUser;
use crate::auth::{self, AuthState, CurrentUser};
use crate::db::{ConversationStore, Db, UserId, UserSettings};
use crate::llm::{ChatMessage, LlmClient, Role, TokenStream};
use crate::pipeline::{self, PipelineEvent, PipelineOptions};
use crate::textnorm;
use crate::tts::{Priority, TtsPool, Voice};
use crate::weather::Weather;
use crate::websearch::{self, Plan, WebSearch};

/// `/tts` 입력 최대 글자 수
const TTS_MAX_CHARS: usize = 1000;
/// 채팅 메시지 최대 글자 수
const CHAT_MAX_CHARS: usize = 2000;
/// 사용자가 고를 수 있는 말하기 속도 범위
pub const SPEED_MIN: f32 = 0.7;
pub const SPEED_MAX: f32 = 1.5;

#[derive(Clone)]
pub struct AppState {
    pub llm: Arc<dyn LlmClient>,
    pub tts: Arc<TtsPool>,
    pub pipeline: PipelineOptions,
    /// 사용자·로그인 세션
    pub db: Arc<Db>,
    /// 대화 메시지 (암호화 등을 나중에 넣을 수 있도록 trait 뒤에 둠)
    pub store: Arc<dyn ConversationStore>,
    pub auth: Arc<AuthState>,
    pub user_locks: Arc<UserLocks>,
    pub system_prompt: Arc<str>,
    /// LLM에 보낼 최근 메시지 수
    pub history_limit: usize,
    /// 모든 사용자가 쓰는 답변 모델. 관리자가 `/admin`에서 바꾼다.
    pub chat_model: Arc<ChatModel>,
    /// 날씨 질문에 붙일 기상청 자료 (서비스 키가 없으면 꺼짐)
    pub weather: Arc<Weather>,
    /// 내부망 웹 검색기 (명시적 검색 요청 시에만)
    pub web_search: Arc<WebSearch>,
}

/// `app_settings`에 답변 모델을 저장하는 키
pub const CHAT_MODEL_KEY: &str = "chat_model";

/// 모든 사용자가 쓰는 답변 모델 (9단계부터 사용자별 선택 대신 관리자가 정한다).
/// 처음 값은 `OLLAMA_MODEL`, 관리자가 바꾸면 DB(`app_settings`)에 저장되어 재시작 후에도 유지된다.
pub struct ChatModel {
    server_default: Arc<str>,
    current: std::sync::RwLock<Arc<str>>,
}

impl ChatModel {
    pub fn new(server_default: &str) -> Self {
        Self {
            server_default: server_default.into(),
            current: std::sync::RwLock::new(server_default.into()),
        }
    }

    /// 지금 쓰는 모델
    pub fn get(&self) -> Arc<str> {
        self.current.read().unwrap().clone()
    }

    pub fn set(&self, model: &str) {
        *self.current.write().unwrap() = model.into();
    }

    /// 서버 설정의 기본 모델 (`OLLAMA_MODEL`)
    pub fn server_default(&self) -> &str {
        &self.server_default
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/health", get(health))
        .route("/ws", get(crate::ws::ws_handler))
        .route("/conversation", get(conversation))
        .route("/models", get(models))
        .route("/select-voice", get(select_voice_page))
        .route("/settings", get(get_settings).put(put_settings))
        .route("/chat", post(chat))
        .route("/chat/voice", post(chat_voice))
        .route("/tts", post(tts))
        .route("/tts/normalize", post(tts_normalize))
        .merge(auth::routes())
        .merge(crate::access::routes())
        .with_state(state)
}

/// 사용자별 동시 요청 제한. 대화가 사용자당 하나이므로, 같은 사용자의 요청이 겹치면
/// (예: 브라우저 탭 두 개) 이력 저장 순서가 꼬인다. 진행 중이면 409로 거절한다.
#[derive(Default)]
pub struct UserLocks {
    locks: Mutex<HashMap<UserId, Arc<tokio::sync::Mutex<()>>>>,
}

impl UserLocks {
    pub fn try_acquire(&self, user_id: UserId) -> Option<OwnedMutexGuard<()>> {
        let lock = self
            .locks
            .lock()
            .unwrap()
            .entry(user_id)
            .or_default()
            .clone();
        lock.try_lock_owned().ok()
    }
}

type ApiError = (StatusCode, String);

#[derive(Serialize)]
struct Health {
    status: &'static str,
    version: &'static str,
}

/// 테스트 Client (7단계). 로그인하지 않아도 열리며, 화면에서 로그인 여부를 확인한다.
async fn index() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        include_str!("../static/index.html"),
    )
}

/// 목소리(화자·속도) 선택 화면.
async fn select_voice_page() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        include_str!("../static/select-voice.html"),
    )
}

async fn health() -> Json<Health> {
    Json(Health {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
    })
}

fn internal(e: anyhow::Error) -> ApiError {
    tracing::error!(error = %e, "내부 오류");
    (StatusCode::INTERNAL_SERVER_ERROR, "내부 오류".into())
}

/// 이전 대화 전체 (화면 복원용): `{"messages": [{"role","content","created_at"}]}`
async fn conversation(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<serde_json::Value>, ApiError> {
    let messages = state.store.all(user.user_id).await.map_err(internal)?;
    Ok(Json(json!({ "messages": messages })))
}

/// 관리자가 고를 수 있는 모델 = Ollama에 지금 설치된 모델 (`ollama list`). 관리자만.
///
/// 응답: `{"default", "available", "models":[{"name","installed"}]}`
/// - `default`는 지금 쓰는 모델. 맨 앞, 나머지는 이름순. 설치되지 않았어도 목록에 넣는다 (`installed:false`).
/// - Ollama에 물어볼 수 없으면 `available:false`이고 지금 모델만 담는다.
async fn models(State(state): State<AppState>, _admin: AdminUser) -> Json<serde_json::Value> {
    let current = state.chat_model.get();
    let default = &*current;
    let installed = state.llm.installed_models().await;
    let available = installed.is_some();
    let mut names = installed.unwrap_or_default();
    names.sort();
    names.dedup();
    let default_installed = names.iter().any(|n| n == default);
    let mut list = vec![json!({ "name": default, "installed": default_installed || !available })];
    list.extend(
        names
            .iter()
            .filter(|n| *n != default)
            .map(|n| json!({ "name": n, "installed": true })),
    );
    Json(json!({ "default": default, "available": available, "models": list }))
}

/// 모델 이름을 확인한다: 지금 모델이거나 Ollama에 설치된 모델이어야 한다.
/// 설치 목록에 없는 이름은 Ollama에 보내지 않는다.
pub(crate) async fn check_model(state: &AppState, m: &str) -> Result<String, ApiError> {
    let m = m.trim();
    if m == &*state.chat_model.get() {
        return Ok(m.to_string());
    }
    match state.llm.installed_models().await {
        Some(names) if names.iter().any(|n| n == m) => Ok(m.to_string()),
        Some(_) => Err((StatusCode::BAD_REQUEST, "설치되지 않은 모델".into())),
        None => Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "모델 목록을 확인할 수 없음".into(),
        )),
    }
}

fn check_voice(state: &AppState, v: i64) -> Result<i32, ApiError> {
    let n = state.tts.num_speakers();
    if (0..n as i64).contains(&v) {
        Ok(v as i32)
    } else {
        Err((
            StatusCode::BAD_REQUEST,
            format!("voice는 0~{}이어야 함", n - 1),
        ))
    }
}

fn check_speed(v: f64) -> Result<f32, ApiError> {
    let v = v as f32;
    if v.is_finite() && (SPEED_MIN..=SPEED_MAX).contains(&v) {
        Ok(v)
    } else {
        Err((
            StatusCode::BAD_REQUEST,
            format!("speed는 {SPEED_MIN}~{SPEED_MAX}이어야 함"),
        ))
    }
}

/// 사용자 설정을 적용한 목소리 (저장하지 않은 값은 서버 기본값)
fn voice_of(state: &AppState, s: &UserSettings) -> Voice {
    let d = state.tts.default_voice();
    Voice {
        speaker_id: s
            .voice
            .filter(|v| (0..state.tts.num_speakers()).contains(v))
            .unwrap_or(d.speaker_id),
        speed: s.speed.unwrap_or(d.speed),
    }
}

/// 이번 질문에 쓸 모델: 관리자가 정한 모델.
/// 요청에 `model`이 있으면 그것을 쓰지만 관리자 세션만 된다 (측정 스크립트용, 설치되어 있어야 함).
async fn model_for(
    state: &AppState,
    user: CurrentUser,
    requested: Option<&str>,
) -> Result<String, ApiError> {
    match requested.map(str::trim).filter(|m| !m.is_empty()) {
        Some(_) if !user.is_admin => {
            Err((StatusCode::FORBIDDEN, "모델은 관리자가 정합니다".into()))
        }
        Some(m) => check_model(state, m).await,
        None => Ok(state.chat_model.get().to_string()),
    }
}

/// f32 속도를 JSON에 소수 둘째 자리로 낸다 (1.2f32 → 1.2, 1.2000000476837158 아님)
fn round2(v: f32) -> f64 {
    (f64::from(v) * 100.0).round() / 100.0
}

fn settings_json(state: &AppState, s: &UserSettings) -> serde_json::Value {
    let d = state.tts.default_voice();
    let v = voice_of(state, s);
    let model = state.chat_model.get();
    json!({
        "voice": s.voice,
        "speed": s.speed.map(round2),
        "effective": {
            "model": &*model,
            "voice": v.speaker_id,
            "speed": round2(v.speed),
        },
        "defaults": { "voice": d.speaker_id, "speed": round2(d.speed) },
        "voices": state.tts.num_speakers(),
        "speed_min": SPEED_MIN,
        "speed_max": SPEED_MAX,
    })
}

/// 사용자 설정: `{"voice","speed"}` (저장 안 한 값은 null), `effective`(실제 적용값, 관리자가 정한 `model` 포함), `defaults`, 고를 수 있는 범위.
async fn get_settings(
    State(state): State<AppState>,
    user: CurrentUser,
) -> Result<Json<serde_json::Value>, ApiError> {
    let s = state.db.settings(user.user_id).await.map_err(internal)?;
    Ok(Json(settings_json(&state, &s)))
}

/// 사용자 설정 일부 변경. 보낸 항목만 바꾸고, `null`을 보내면 기본값으로 되돌린다.
/// 예: `{"voice":3,"speed":1.1}`, `{"voice":null}`. 모델은 관리자가 정하므로 `model`은 400.
async fn put_settings(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(body): Json<serde_json::Map<String, serde_json::Value>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let bad = |m: &str| (StatusCode::BAD_REQUEST, m.to_string());
    let mut s = state.db.settings(user.user_id).await.map_err(internal)?;
    // 예전에 사용자가 고른 모델은 더 이상 쓰지 않으므로 저장할 때 지운다.
    s.model = None;
    for (key, value) in &body {
        match (key.as_str(), value) {
            ("model", _) => return Err(bad("모델은 관리자가 정합니다")),
            ("voice", serde_json::Value::Null) => s.voice = None,
            ("voice", v) => {
                s.voice = Some(check_voice(
                    &state,
                    v.as_i64().ok_or_else(|| bad("voice는 정수"))?,
                )?)
            }
            ("speed", serde_json::Value::Null) => s.speed = None,
            ("speed", v) => {
                s.speed = Some(check_speed(v.as_f64().ok_or_else(|| bad("speed는 숫자"))?)?)
            }
            _ => return Err(bad(&format!("알 수 없는 설정: {key}"))),
        }
    }
    state
        .db
        .save_settings(user.user_id, &s)
        .await
        .map_err(internal)?;
    Ok(Json(settings_json(&state, &s)))
}

#[derive(Deserialize)]
pub struct ChatRequest {
    pub message: String,
    /// 사용할 모델 (관리자 세션만, 측정용). 없으면 관리자가 정한 모델. 설치되지 않은 모델이면 400.
    #[serde(default)]
    pub model: Option<String>,
}

/// 시스템 프롬프트 뒤에 항상 붙이는 안내. LLM은 지금 시각을 모르므로(학습 시점으로 추측함)
/// 서버가 사용자 메시지 앞에 현재 시각을 붙여 보낸다. 이 문장은 바뀌지 않으므로 Ollama가
/// 시스템 프롬프트와 이전 대화의 계산 결과를 재사용할 수 있다 (시각이 시스템 프롬프트에 있으면 매번 다시 계산).
pub const TIME_NOTE: &str = "사용자 메시지 맨 앞의 [현재 시각: …]은 서버가 붙인 지금의 한국 시각이다. \
날짜, 요일, 시간, 올해가 몇 년인지 같은 질문에는 이 정보로 답하고, 그 밖에는 언급하지 마라.";

/// LLM에 보내는 사용자 메시지: 앞에 현재 한국 시각을 붙인다 (저장하는 원문에는 붙이지 않는다).
pub fn with_time(now: crate::weather::Kst, message: &str) -> String {
    format!("[현재 시각: {}]\n{}", now.spoken(), message)
}

/// 진행 중인 대화 한 턴: 완료 후 저장에 필요한 정보와 사용자 잠금 (drop 시 해제).
pub(crate) struct ChatTurn {
    pub(crate) user_id: UserId,
    pub(crate) model: String,
    /// 이 사용자의 목소리 설정
    pub(crate) voice: Voice,
    /// 날씨 자료를 붙였으면 그 준비에 걸린 시간 (ms). 파이프라인 측정값(`timings`)에는 들어가지 않는다.
    pub(crate) weather_ms: Option<u64>,
    /// 웹 검색을 했으면 그 시간 (ms). 검색은 스트림 안에서 하므로 끝난 뒤에 채워진다.
    pub(crate) search_ms: Arc<OnceLock<u64>>,
    message: String,
    _guard: OwnedMutexGuard<()>,
}

/// 요청을 검증하고, 시스템 프롬프트 + 최근 이력 + 새 메시지로 LLM 스트림을 시작한다.
/// 날씨 질문이면 기상청 자료를 시스템 프롬프트 뒤에 붙인다 (대화 이력에는 저장하지 않는다).
pub(crate) async fn start_chat(
    state: &AppState,
    user: CurrentUser,
    req: ChatRequest,
) -> Result<(TokenStream, ChatTurn), ApiError> {
    let message = req.message.trim().to_string();
    if message.is_empty() || message.chars().count() > CHAT_MAX_CHARS {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("message는 1~{CHAT_MAX_CHARS}자여야 함"),
        ));
    }
    let settings = state.db.settings(user.user_id).await.map_err(internal)?;
    let model = model_for(state, user, req.model.as_deref()).await?;
    let voice = voice_of(state, &settings);
    let guard = state
        .user_locks
        .try_acquire(user.user_id)
        .ok_or((StatusCode::CONFLICT, "이전 응답이 아직 진행 중".to_string()))?;
    let history = state
        .store
        .recent(user.user_id, state.history_limit)
        .await
        .map_err(internal)?;

    let started = std::time::Instant::now();
    let mut system = format!("{}\n\n{TIME_NOTE}", state.system_prompt);
    let weather_ms = match state.weather.context_for(&message).await {
        Some(ctx) => {
            system.push_str("\n\n");
            system.push_str(&ctx);
            Some(started.elapsed().as_millis() as u64)
        }
        None => None,
    };
    // 날씨 질문이면 기상청 자료로 충분하므로 웹 검색은 하지 않는다
    let plan = if weather_ms.is_none() {
        state.web_search.plan(&message)
    } else {
        Plan::None
    };
    if plan == Plan::AskWhat {
        system.push_str(
            "\n\n[참고 정보: 웹 검색] 사용자가 검색을 요청했지만 무엇을 검색할지 말하지 않았다. \
             무엇을 검색할지 짧게 되물어라.",
        );
    }
    let mut messages = vec![ChatMessage::new(Role::System, system)];
    messages.extend(history);
    messages.push(ChatMessage::new(
        Role::User,
        with_time(crate::weather::Kst::now(), &message),
    ));
    let search_ms = Arc::new(OnceLock::new());
    let tokens = match plan {
        Plan::Search(query) => {
            search_then_chat(state, model.clone(), messages, query, search_ms.clone())
        }
        Plan::None | Plan::AskWhat => state.llm.chat_stream(&model, messages),
    };
    let turn = ChatTurn {
        user_id: user.user_id,
        model,
        voice,
        weather_ms,
        search_ms,
        message,
        _guard: guard,
    };
    Ok((tokens, turn))
}

/// 웹 검색 턴: "검색해 볼게요."를 먼저 내보내 바로 음성으로 나가게 하고, 검색 결과를 시스템 프롬프트에
/// 붙여 LLM을 부른다. 클라이언트가 끊거나 취소하면 스트림이 drop 되어 검색 요청도 함께 취소된다.
fn search_then_chat(
    state: &AppState,
    model: String,
    mut messages: Vec<ChatMessage>,
    query: String,
    search_ms: Arc<OnceLock<u64>>,
) -> TokenStream {
    let web_search = state.web_search.clone();
    let llm = state.llm.clone();
    Box::pin(async_stream::stream! {
        yield Ok(websearch::SEARCHING_SENTENCE.to_string());
        let started = std::time::Instant::now();
        let ctx = web_search.context_for(&query).await;
        let _ = search_ms.set(started.elapsed().as_millis() as u64);
        messages[0].content.push_str("\n\n");
        messages[0].content.push_str(&ctx);
        let mut answer = llm.chat_stream(&model, messages);
        while let Some(item) = answer.next().await {
            yield item;
        }
    })
}

/// 완료된 대화 한 턴을 저장한다. 실패해도 응답은 이미 전달되었으므로 로그만 남긴다.
pub(crate) async fn save_turn(store: &dyn ConversationStore, turn: &ChatTurn, answer: &str) {
    if let Err(e) = store.append_turn(turn.user_id, &turn.message, answer).await {
        tracing::error!(user_id = turn.user_id, error = %e, "대화 저장 실패");
    }
}

fn sse_json(event: &str, data: serde_json::Value) -> Result<Event, Infallible> {
    Ok(Event::default().event(event).json_data(data).unwrap())
}

/// 텍스트 전용 채팅 (3단계). 응답을 SSE로 스트리밍한다.
///
/// 이벤트: `delta` `{"text": "..."}` 반복 → `done` `{}` | `error` `{"message": "..."}`
/// Client 연결이 끊기면 스트림이 drop 되어 Ollama 요청도 중단되고, 이력에는 기록하지 않는다.
async fn chat(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(req): Json<ChatRequest>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let (mut tokens, turn) = start_chat(&state, user, req).await?;
    let store = state.store.clone();

    let stream = async_stream::stream! {
        let mut answer = String::new();
        while let Some(item) = tokens.next().await {
            match item {
                Ok(t) => {
                    answer.push_str(&t);
                    yield sse_json("delta", json!({ "text": t }));
                }
                Err(e) => {
                    tracing::warn!(user_id = turn.user_id, error = %e, "LLM 스트림 오류");
                    yield sse_json("error", json!({ "message": e.to_string() }));
                    return;
                }
            }
        }
        save_turn(&*store, &turn, &answer).await;
        yield sse_json("done", json!({}));
    };

    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

/// 음성 채팅 (5단계). 텍스트와 문장별 음성을 SSE로 스트리밍한다.
///
/// 이벤트
/// - `delta` `{"text"}`: LLM 텍스트 조각
/// - `audio` `{"seq","text","sample_rate","duration_ms","wav_base64"}`: 문장 음성 (seq 순서대로 도착)
/// - `audio_error` `{"seq","message"}`: 해당 문장 음성 실패 (응답은 계속)
/// - `done` `{"timings"}` | `error` `{"message"}`
///
/// SSE와 base64는 측정 스크립트용이다. 브라우저는 WebSocket `/ws`를 쓴다.
async fn chat_voice(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(req): Json<ChatRequest>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let (tokens, turn) = start_chat(&state, user, req).await?;
    let store = state.store.clone();
    let opts = PipelineOptions {
        voice: Some(turn.voice),
        ..state.pipeline.clone()
    };
    let mut events = Box::pin(pipeline::voice_stream(tokens, state.tts.clone(), opts));

    let stream = async_stream::stream! {
        while let Some(ev) = events.next().await {
            match ev {
                PipelineEvent::TextDelta(t) => yield sse_json("delta", json!({ "text": t })),
                PipelineEvent::Audio { seq, text, audio } => {
                    yield sse_json("audio", json!({
                        "seq": seq,
                        "text": text,
                        "sample_rate": audio.sample_rate,
                        "duration_ms": (audio.duration_secs() * 1000.0) as u64,
                        "wav_base64": BASE64.encode(audio.to_wav()),
                    }));
                }
                PipelineEvent::AudioError { seq, message } => {
                    yield sse_json("audio_error", json!({ "seq": seq, "message": message }));
                }
                PipelineEvent::Error(message) => {
                    tracing::warn!(user_id = turn.user_id, error = %message, "음성 채팅 LLM 오류");
                    yield sse_json("error", json!({ "message": message }));
                    return;
                }
                PipelineEvent::Done { text, timings } => {
                    tracing::info!(user_id = turn.user_id, ?timings, "음성 응답 완료");
                    save_turn(&*store, &turn, &text).await;
                    yield sse_json("done", json!({
                        "timings": timings,
                        "weather_ms": turn.weather_ms,
                        "search_ms": turn.search_ms.get(),
                    }));
                }
            }
        }
    };

    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

#[derive(Deserialize)]
pub struct TtsRequest {
    pub text: String,
    /// 미리 듣기용 화자·속도. 없으면 사용자 설정, 그것도 없으면 서버 기본값.
    #[serde(default)]
    pub voice: Option<i64>,
    #[serde(default)]
    pub speed: Option<f64>,
}

fn check_tts_text(text: &str) -> Result<(), ApiError> {
    if text.trim().is_empty() {
        return Err((StatusCode::BAD_REQUEST, "text는 비어 있을 수 없음".into()));
    }
    if text.chars().count() > TTS_MAX_CHARS {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("text는 {TTS_MAX_CHARS}자 이하여야 함"),
        ));
    }
    Ok(())
}

/// 텍스트 → 전처리 → 음성 (4단계 단독 확인용). 응답: `audio/wav` (16-bit PCM 모노)
async fn tts(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(req): Json<TtsRequest>,
) -> Result<Response, ApiError> {
    check_tts_text(&req.text)?;
    let saved = state.db.settings(user.user_id).await.map_err(internal)?;
    let mut voice = voice_of(&state, &saved);
    if let Some(v) = req.voice {
        voice.speaker_id = check_voice(&state, v)?;
    }
    if let Some(sp) = req.speed {
        voice.speed = check_speed(sp)?;
    }
    let normalized = textnorm::normalize(&req.text);
    let audio = state
        .tts
        .synthesize_as(normalized, Priority::Normal, Some(voice))
        .await
        .map_err(internal)?;
    Ok(([(header::CONTENT_TYPE, "audio/wav")], audio.to_wav()).into_response())
}

/// 전처리 결과만 확인한다: `{"text": "..."}`
async fn tts_normalize(
    _user: CurrentUser,
    Json(req): Json<TtsRequest>,
) -> Result<Json<serde_json::Value>, ApiError> {
    check_tts_text(&req.text)?;
    Ok(Json(json!({ "text": textnorm::normalize(&req.text) })))
}
