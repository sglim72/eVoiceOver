//! 사용 신청과 관리자 승인.
//!
//! - 허용 목록 밖의 사람이 Google로 로그인하면 [`crate::auth`]가 신청용 쿠키(`evo_apply`)를 주고 `/apply`로 보낸다.
//!   신청용 쿠키는 로그인 세션이 아니므로 채팅 등 다른 기능은 쓸 수 없다.
//! - `/apply`에서 메모를 적어 신청하면 Google이 확인한 이메일과 메모가 `access_requests`에 저장된다.
//! - 관리자(`EVO_ADMIN_EMAILS`로 로그인한 세션)는 `/admin`에서 승인·거절한다.
//!   승인된 사람은 다음 로그인부터 통과한다 (`sub` 기준). 거절(승인 취소 포함)하면 그 계정의 세션을 모두 지운다.
//! - 관리자는 `/admin`에서 최대 승인 인원(`max_approved_users`), 모든 사용자가 쓰는 답변 모델,
//!   날씨 기본 지역도 정한다 (`app_settings`).
//! - 이메일·메모는 개인정보이므로 로그에 남기지 않는다. 화면에는 `textContent`로만 넣는다.

use axum::extract::{FromRequestParts, Path, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;

use crate::auth::{CurrentUser, origin_ok};
use crate::db::AccessStatus;
use crate::server::{AppState, CHAT_MODEL_KEY};

/// 신청 메모 최대 글자 수
pub const NOTE_MAX_CHARS: usize = 500;
/// 대기 중인 신청이 이만큼 쌓이면 새 신청을 받지 않는다 (아무 Google 계정이나 신청할 수 있으므로).
const MAX_PENDING_REQUESTS: i64 = 1000;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/apply", get(apply_page).post(submit))
        .route("/apply/status", get(apply_status))
        .route("/admin", get(admin_page))
        .route("/admin/requests", get(list_requests))
        .route(
            "/admin/settings",
            get(get_admin_settings).put(put_admin_settings),
        )
        .route("/admin/requests/{id}/approve", post(approve))
        .route("/admin/requests/{id}/reject", post(reject))
}

fn html(body: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
}

fn error(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({ "error": msg }))).into_response()
}

fn internal(e: anyhow::Error, what: &str) -> Response {
    tracing::error!(error = %e, "{what}");
    error(StatusCode::INTERNAL_SERVER_ERROR, "서버 오류")
}

// ---------- 신청 (신청용 쿠키) ----------

async fn apply_page() -> Response {
    html(include_str!("../static/apply.html"))
}

/// 신청 화면 상태: `{email, status, note, full}`. `full`: 최대 승인 인원이 참. status는 `none|pending|approved|rejected`.
/// 신청용 쿠키가 없거나 만료되었으면 401 (화면은 다시 로그인하라고 안내한다).
async fn apply_status(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let Some(a) = state.auth.applicant(&headers) else {
        return error(StatusCode::UNAUTHORIZED, "신청 정보 없음");
    };
    let status = match state.db.access_status(&a.sub).await {
        Ok(s) => s,
        Err(e) => return internal(e, "신청 상태 조회 실패"),
    };
    let note = match state.db.access_note(&a.sub).await {
        Ok(n) => n.unwrap_or_default(),
        Err(e) => return internal(e, "신청 메모 조회 실패"),
    };
    // 최대 인원이 찼으면 화면에 안내한다 (신청은 대기로 받는다).
    let full = match capacity(&state).await {
        Ok(c) => c.full(),
        Err(e) => return internal(e, "승인 인원 조회 실패"),
    };
    Json(json!({ "email": a.email, "status": status_name(status), "note": note, "full": full }))
        .into_response()
}

fn status_name(s: Option<AccessStatus>) -> &'static str {
    match s {
        None => "none",
        Some(AccessStatus::Pending) => "pending",
        Some(AccessStatus::Approved) => "approved",
        Some(AccessStatus::Rejected) => "rejected",
    }
}

#[derive(Deserialize)]
struct SubmitBody {
    #[serde(default)]
    note: String,
}

/// 신청 (`{note}`). 대기 중이면 메모를 고친다. 승인·거절된 신청은 바뀌지 않는다. → `{status}`
async fn submit(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<SubmitBody>,
) -> Response {
    if !origin_ok(&headers, &state.auth.config) {
        return error(StatusCode::FORBIDDEN, "허용되지 않은 Origin");
    }
    let Some(a) = state.auth.applicant(&headers) else {
        return error(
            StatusCode::UNAUTHORIZED,
            "신청 정보 없음 (다시 로그인해 주세요)",
        );
    };
    let note = body.note.trim();
    if note.chars().count() > NOTE_MAX_CHARS {
        return error(
            StatusCode::BAD_REQUEST,
            &format!("메모는 {NOTE_MAX_CHARS}자 이하로 써 주세요"),
        );
    }
    let existing = match state.db.access_status(&a.sub).await {
        Ok(s) => s,
        Err(e) => return internal(e, "신청 상태 조회 실패"),
    };
    if existing.is_none() {
        match state.db.pending_access_requests().await {
            Ok(n) if n >= MAX_PENDING_REQUESTS => {
                return error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "신청이 많이 밀려 있습니다. 나중에 다시 시도해 주세요",
                );
            }
            Ok(_) => {}
            Err(e) => return internal(e, "대기 신청 수 조회 실패"),
        }
    }
    match state.db.submit_access_request(&a.sub, &a.email, note).await {
        Ok(status) => {
            if existing.is_none() {
                tracing::info!("사용 신청 접수");
            }
            Json(json!({ "status": status_name(Some(status)) })).into_response()
        }
        Err(e) => internal(e, "사용 신청 저장 실패"),
    }
}

// ---------- 관리자 ----------

/// 관리자. 관리자 로그인으로 만든 세션이고, 지금도 관리자(`EVO_ADMIN_EMAILS`)가 설정되어 있어야 한다.
/// 로그인하지 않았으면 401, 관리자가 아니면 403.
pub struct AdminUser;

impl FromRequestParts<AppState> for AdminUser {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Response> {
        let user = CurrentUser::from_request_parts(parts, state).await?;
        if user.is_admin && state.auth.config.admin_emails.is_some() {
            Ok(AdminUser)
        } else {
            Err(error(StatusCode::FORBIDDEN, "관리자만 쓸 수 있습니다"))
        }
    }
}

/// 관리 화면. 화면 자체는 누구나 받지만, 데이터는 관리자만 받는다 (화면이 로그인·권한을 안내).
async fn admin_page() -> Response {
    html(include_str!("../static/admin.html"))
}

async fn list_requests(State(state): State<AppState>, _admin: AdminUser) -> Response {
    match state.db.list_access_requests().await {
        Ok(list) => Json(json!({ "requests": list })).into_response(),
        Err(e) => internal(e, "신청 목록 조회 실패"),
    }
}

async fn approve(
    State(state): State<AppState>,
    _admin: AdminUser,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    decide(state, headers, id, true).await
}

async fn reject(
    State(state): State<AppState>,
    _admin: AdminUser,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Response {
    decide(state, headers, id, false).await
}

async fn decide(state: AppState, headers: HeaderMap, id: i64, approve: bool) -> Response {
    if !origin_ok(&headers, &state.auth.config) {
        return error(StatusCode::FORBIDDEN, "허용되지 않은 Origin");
    }
    if approve {
        // 최대 인원에 도달했으면 새로 승인하지 않는다 (이미 승인된 신청은 그대로).
        let current = match state.db.access_request_status(id).await {
            Ok(Some(s)) => s,
            Ok(None) => return error(StatusCode::NOT_FOUND, "신청 없음"),
            Err(e) => return internal(e, "신청 상태 조회 실패"),
        };
        if current != AccessStatus::Approved {
            match capacity(&state).await {
                Ok(c) if c.full() => {
                    return error(
                        StatusCode::CONFLICT,
                        &format!(
                            "최대 승인 인원({}명)에 도달했습니다. 최대 인원을 늘리거나 다른 승인을 취소해 주세요",
                            c.max.unwrap_or_default()
                        ),
                    );
                }
                Ok(_) => {}
                Err(e) => return internal(e, "승인 인원 조회 실패"),
            }
        }
    }
    match state.db.decide_access_request(id, approve).await {
        Ok(true) => {
            tracing::info!(id, approve, "사용 신청 처리");
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(false) => error(StatusCode::NOT_FOUND, "신청 없음"),
        Err(e) => internal(e, "사용 신청 처리 실패"),
    }
}

// ---------- 관리자 설정: 최대 승인 인원, 답변 모델 ----------

/// `app_settings`에 최대 승인 인원을 저장하는 키
pub const MAX_APPROVED_KEY: &str = "max_approved_users";
/// 관리자가 정할 수 있는 최대 승인 인원의 상한
pub const MAX_APPROVED_LIMIT: i64 = 100_000;

/// 사용 신청으로 승인된 인원과 최대 인원
struct Capacity {
    approved: i64,
    /// None = 제한 없음
    max: Option<i64>,
}

impl Capacity {
    fn full(&self) -> bool {
        self.max.is_some_and(|m| self.approved >= m)
    }
}

async fn capacity(state: &AppState) -> anyhow::Result<Capacity> {
    let max = state
        .db
        .app_setting(MAX_APPROVED_KEY)
        .await?
        .and_then(|v| v.parse::<i64>().ok());
    let approved = state
        .db
        .count_access_requests(AccessStatus::Approved)
        .await?;
    Ok(Capacity { approved, max })
}

/// 관리자 설정: `{model, server_default_model, max_approved_users, approved_users, pending_requests}`
async fn get_admin_settings(State(state): State<AppState>, _admin: AdminUser) -> Response {
    let cap = match capacity(&state).await {
        Ok(c) => c,
        Err(e) => return internal(e, "승인 인원 조회 실패"),
    };
    let pending = match state.db.pending_access_requests().await {
        Ok(n) => n,
        Err(e) => return internal(e, "대기 신청 수 조회 실패"),
    };
    Json(json!({
        "model": &*state.chat_model.get(),
        "server_default_model": state.chat_model.server_default(),
        "max_approved_users": cap.max,
        "approved_users": cap.approved,
        "pending_requests": pending,
        "weather": {
            "enabled": state.weather.enabled(),
            "region": state.weather.default_region().name,
            "regions": crate::weather::regions::REGIONS.iter().map(|r| r.name).collect::<Vec<_>>(),
        },
    }))
    .into_response()
}

/// 관리자 설정 변경. 보낸 항목만 바꾼다.
/// - `model`: Ollama에 설치된 모델 이름. `null`이면 서버 기본(`OLLAMA_MODEL`). 바꾸면 바로 적재를 시작한다.
/// - `max_approved_users`: 0 이상 정수. `null`이면 제한 없음. 줄여도 이미 승인된 사람은 그대로다.
/// - `weather_region`: 날씨 질문에 지역이 없을 때 쓰는 기본 지역 (내장 지역표의 이름).
async fn put_admin_settings(
    State(state): State<AppState>,
    _admin: AdminUser,
    headers: HeaderMap,
    Json(body): Json<serde_json::Map<String, serde_json::Value>>,
) -> Response {
    use serde_json::Value;
    if !origin_ok(&headers, &state.auth.config) {
        return error(StatusCode::FORBIDDEN, "허용되지 않은 Origin");
    }
    // 먼저 모두 검사하고, 문제가 없을 때만 저장한다.
    let mut new_model: Option<Option<String>> = None;
    let mut new_max: Option<Option<i64>> = None;
    let mut new_region: Option<&'static str> = None;
    for (key, value) in &body {
        match (key.as_str(), value) {
            ("model", Value::Null) => new_model = Some(None),
            ("model", Value::String(m)) => {
                let m = m.trim();
                if m == state.chat_model.server_default() {
                    new_model = Some(None);
                    continue;
                }
                match state.llm.installed_models().await {
                    Some(names) if names.iter().any(|n| n == m) => {
                        new_model = Some(Some(m.to_string()))
                    }
                    Some(_) => return error(StatusCode::BAD_REQUEST, "설치되지 않은 모델"),
                    None => {
                        return error(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "모델 목록을 확인할 수 없음 (Ollama 확인)",
                        );
                    }
                }
            }
            ("max_approved_users", Value::Null) => new_max = Some(None),
            ("max_approved_users", v) => match v.as_i64() {
                Some(n) if (0..=MAX_APPROVED_LIMIT).contains(&n) => new_max = Some(Some(n)),
                _ => {
                    return error(
                        StatusCode::BAD_REQUEST,
                        &format!("최대 인원은 0~{MAX_APPROVED_LIMIT} 사이의 정수"),
                    );
                }
            },
            ("weather_region", Value::String(r)) => {
                match crate::weather::regions::by_name(r.trim()) {
                    Some(region) => new_region = Some(region.name),
                    None => return error(StatusCode::BAD_REQUEST, "지역표에 없는 지역"),
                }
            }
            ("weather_region", _) => return error(StatusCode::BAD_REQUEST, "지역 이름은 문자열"),
            _ => return error(StatusCode::BAD_REQUEST, &format!("알 수 없는 설정: {key}")),
        }
    }

    if let Some(max) = new_max {
        let v = max.map(|n| n.to_string());
        if let Err(e) = state
            .db
            .set_app_setting(MAX_APPROVED_KEY, v.as_deref())
            .await
        {
            return internal(e, "최대 인원 저장 실패");
        }
        tracing::info!(max = ?max, "최대 승인 인원 변경");
    }
    if let Some(region) = new_region {
        if let Err(e) = state
            .db
            .set_app_setting(crate::weather::REGION_KEY, Some(region))
            .await
        {
            return internal(e, "날씨 기본 지역 저장 실패");
        }
        state.weather.set_default_region(region);
        tracing::info!(region, "날씨 기본 지역 변경");
    }
    if let Some(model) = new_model {
        if let Err(e) = state
            .db
            .set_app_setting(CHAT_MODEL_KEY, model.as_deref())
            .await
        {
            return internal(e, "모델 저장 실패");
        }
        let model = model.unwrap_or_else(|| state.chat_model.server_default().to_string());
        let changed = *state.chat_model.get() != *model;
        state.chat_model.set(&model);
        tracing::info!(%model, "답변 모델 변경");
        if changed {
            // 다음 질문이 모델 적재를 기다리지 않도록 미리 올린다.
            let warm = state.llm.warm_up(&model);
            tokio::spawn(async move {
                let started = std::time::Instant::now();
                match warm.await {
                    Ok(()) => tracing::info!(
                        %model,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "새 모델 예열 완료"
                    ),
                    Err(e) => {
                        tracing::warn!(%model, error = %e, "새 모델 예열 실패 (첫 질문 때 적재됨)")
                    }
                }
            });
        }
    }
    get_admin_settings(State(state), AdminUser).await
}
