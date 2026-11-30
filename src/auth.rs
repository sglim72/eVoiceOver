//! Google 계정 로그인 (OpenID Connect, Authorization Code + PKCE) 과 로그인 세션.
//!
//! 흐름
//! 1. `GET /auth/google/login`: state·nonce·PKCE verifier를 만들어 서버 메모리에 보관하고 Google로 리디렉션한다.
//! 2. `GET /auth/google/callback?code&state`: state를 확인하고, code를 Google 토큰 엔드포인트에서 ID 토큰으로 교환한다.
//!    ID 토큰의 iss·aud·exp·nonce를 검증한 뒤 `sub`로 사용자를 찾거나 만들고, 세션 쿠키를 발급한다.
//! 3. 이후 요청은 [`CurrentUser`] 추출기가 세션 쿠키로 사용자를 확인한다 (없거나 만료면 401).
//!
//! ID 토큰 서명 검증에 대해: ID 토큰을 브라우저를 거치지 않고 Google 토큰 엔드포인트에서 TLS로 직접 받으므로,
//! OpenID Connect Core 3.1.3.7 (6)에 따라 TLS 서버 검증으로 발급자 검증을 대신하고 서명 검증은 생략한다.
//! 대신 iss·aud·exp·nonce는 반드시 검증한다.
//!
//! 저장 정보: 사용자(`users`)는 Google `sub`만 저장한다. 이메일·이름은 저장하지 않는다.
//! - 허용 목록(`EVO_ALLOWED_EMAILS`)도 관리자(`EVO_ADMIN_EMAILS`)도 없으면 scope `openid`만 요청한다 (이메일도 받지 않음).
//! - 둘 중 하나라도 있으면 scope `openid email`을 요청해, 로그인 순간에 이메일(인증된 것만)을 목록과 비교하고 버린다.
//!   통과 조건: 허용 목록에 있음, 관리자임, 또는 관리자가 승인한 사용 신청이 있음 (`sub` 기준).
//! - 통과하지 못했고 관리자가 설정되어 있으면, 세션 대신 30분짜리 신청용 쿠키(`evo_apply`, 서버 메모리)를 주고
//!   `/apply`(사용 신청 화면, [`crate::access`])로 보낸다. 신청하면 그때만 이메일과 메모를 `access_requests`에 저장한다.
//! - 이메일은 로그에 남기지 않는다.
//!
//! OAuth 클라이언트 ID·시크릿은 환경 변수로만 받고, 로그에 남기지 않는다.

use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::extract::{FromRequestParts, Query, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::db::{AccessStatus, UserId, now_secs, random_token};
use crate::server::AppState;

pub const SESSION_COOKIE: &str = "evo_session";
/// 사용 신청 화면용 쿠키. 로그인 세션이 아니라 신청할 권한만 있다.
pub const APPLY_COOKIE: &str = "evo_apply";
const LOGIN_TTL: Duration = Duration::from_secs(600);
const MAX_PENDING_LOGINS: usize = 10_000;
/// 신청용 쿠키 유효 시간
pub const APPLY_TTL: Duration = Duration::from_secs(1800);
const MAX_APPLICANTS: usize = 10_000;
const GOOGLE_ISSUERS: [&str; 2] = ["https://accounts.google.com", "accounts.google.com"];

/// 로그에 값이 찍히지 않는 문자열 (시크릿 보관용)
#[derive(Clone)]
pub struct Secret(pub String);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

#[derive(Clone, Debug)]
pub struct GoogleConfig {
    /// 로그에 남지 않도록 Secret으로 감싼다 (프로젝트 규칙: ID도 로그·문서에 남기지 않음)
    pub client_id: Secret,
    pub client_secret: Secret,
    /// Google 콘솔에 등록한 리디렉션 URI와 정확히 같아야 한다.
    pub redirect_uri: String,
    pub auth_url: String,
    pub token_url: String,
}

impl GoogleConfig {
    pub const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
    pub const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
}

/// 로그인을 허용할 이메일 목록 (`EVO_ALLOWED_EMAILS`, 쉼표 구분).
/// 항목이 `@`로 시작하면 그 도메인 전체를 허용한다 (예: `@example.com`). 대소문자는 구분하지 않는다.
/// 이메일은 개인정보이므로 `Debug`에는 개수만 찍힌다.
#[derive(Clone, PartialEq, Eq)]
pub struct EmailAllowlist(Vec<String>);

impl EmailAllowlist {
    /// 빈 항목은 무시한다. 남는 항목이 없으면 None.
    pub fn parse(list: &str) -> Option<Self> {
        let entries: Vec<String> = list
            .split(',')
            .map(|e| e.trim().to_ascii_lowercase())
            .filter(|e| !e.is_empty())
            .collect();
        (!entries.is_empty()).then_some(Self(entries))
    }

    pub fn allows(&self, email: &str) -> bool {
        let email = email.trim().to_ascii_lowercase();
        let Some((local, domain)) = email.rsplit_once('@') else {
            return false;
        };
        if local.is_empty() || domain.is_empty() {
            return false;
        }
        self.0.iter().any(|entry| match entry.strip_prefix('@') {
            Some(d) => d == domain,
            None => *entry == email,
        })
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for EmailAllowlist {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "EmailAllowlist({}개)", self.0.len())
    }
}

#[derive(Clone, Debug)]
pub struct AuthConfig {
    /// None 이면 Google 로그인이 설정되지 않은 상태 (로그인 엔드포인트가 503)
    pub google: Option<GoogleConfig>,
    /// 쿠키 `Secure` 속성 (HTTPS 운영 시 true)
    pub cookie_secure: bool,
    pub session_ttl: Duration,
    /// 로그인 성공 후 이동할 경로
    pub post_login_redirect: String,
    /// 브라우저가 접속하는 origin (`EVO_PUBLIC_URL`의 scheme://host:port). WebSocket Origin 검사용
    pub public_origin: String,
    /// None 이면 (관리자도 없을 때) Google 계정이 있는 누구나 로그인할 수 있다.
    pub allowed_emails: Option<EmailAllowlist>,
    /// 관리자 (`EVO_ADMIN_EMAILS`). 항상 로그인할 수 있고, 사용 신청을 승인한다.
    /// 설정되어 있을 때만 허용 목록 밖의 사람이 사용 신청을 할 수 있다.
    pub admin_emails: Option<EmailAllowlist>,
}

impl AuthConfig {
    /// 로그인할 수 있는 계정이 제한되어 있는지 (허용 목록이나 관리자가 설정됨).
    pub fn restricted(&self) -> bool {
        self.allowed_emails.is_some() || self.admin_emails.is_some()
    }
}

/// 허용 목록 밖에서 로그인해 사용 신청 화면으로 보내진 사람. 서버 메모리에만 있다.
#[derive(Clone)]
pub struct Applicant {
    pub sub: String,
    /// Google이 확인한(verified) 이메일
    pub email: String,
    created: Instant,
}

struct PendingLogin {
    nonce: String,
    code_verifier: String,
    created: Instant,
}

pub struct AuthState {
    pub config: AuthConfig,
    http: reqwest::Client,
    pending: Mutex<HashMap<String, PendingLogin>>,
    /// 신청용 쿠키 토큰 → 신청자
    applicants: Mutex<HashMap<String, Applicant>>,
}

impl AuthState {
    pub fn new(config: AuthConfig) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self {
            config,
            http,
            pending: Mutex::new(HashMap::new()),
            applicants: Mutex::new(HashMap::new()),
        })
    }

    /// 신청용 쿠키 값으로 신청자를 찾는다 (만료되었으면 None).
    pub fn applicant(&self, headers: &HeaderMap) -> Option<Applicant> {
        let token = cookie_value(headers, APPLY_COOKIE)?;
        let map = self.applicants.lock().unwrap();
        map.get(&token)
            .filter(|a| a.created.elapsed() < APPLY_TTL)
            .cloned()
    }

    /// 신청자를 등록하고 쿠키에 넣을 토큰을 돌려준다.
    fn add_applicant(&self, sub: String, email: String) -> anyhow::Result<String> {
        let token = random_token()?;
        let mut map = self.applicants.lock().unwrap();
        map.retain(|_, a| a.created.elapsed() < APPLY_TTL);
        if map.len() >= MAX_APPLICANTS {
            anyhow::bail!("신청 대기자가 너무 많음");
        }
        map.insert(
            token.clone(),
            Applicant {
                sub,
                email,
                created: Instant::now(),
            },
        );
        Ok(token)
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/auth/google/login", get(login))
        .route("/auth/google/callback", get(callback))
        .route("/auth/logout", post(logout))
        .route("/me", get(me))
}

// ---------- 로그인 세션 확인 ----------

/// 로그인한 사용자. 핸들러 인자로 쓰면 세션 쿠키가 없거나 만료된 요청은 401로 거절된다.
#[derive(Debug, Clone, Copy)]
pub struct CurrentUser {
    pub user_id: UserId,
    /// 관리자 로그인으로 만든 세션인지 (관리자 권한은 [`crate::access::AdminUser`]로 확인한다)
    pub is_admin: bool,
}

impl FromRequestParts<AppState> for CurrentUser {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Response> {
        let unauthorized = || {
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "로그인 필요" })),
            )
                .into_response()
        };
        let Some(token) = session_cookie(&parts.headers) else {
            return Err(unauthorized());
        };
        match state.db.session(&token).await {
            Ok(Some((user_id, is_admin))) => Ok(CurrentUser { user_id, is_admin }),
            Ok(None) => Err(unauthorized()),
            Err(e) => {
                tracing::error!(error = %e, "세션 조회 실패");
                Err(StatusCode::INTERNAL_SERVER_ERROR.into_response())
            }
        }
    }
}

fn session_cookie(headers: &HeaderMap) -> Option<String> {
    cookie_value(headers, SESSION_COOKIE)
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
        .filter(|v| !v.is_empty())
}

fn session_cookie_header(token: &str, max_age_secs: u64, secure: bool) -> String {
    cookie_header(SESSION_COOKIE, token, max_age_secs, secure)
}

fn cookie_header(name: &str, value: &str, max_age_secs: u64, secure: bool) -> String {
    format!(
        "{name}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age_secs}{}",
        if secure { "; Secure" } else { "" }
    )
}

/// 상태를 바꾸는 요청(POST)의 `Origin`이 있으면 `EVO_PUBLIC_URL`의 origin과 같아야 한다.
/// (SameSite=Lax 쿠키로 다른 사이트의 POST는 이미 막히지만, 한 겹 더 막는다.)
pub fn origin_ok(headers: &HeaderMap, config: &AuthConfig) -> bool {
    headers
        .get(header::ORIGIN)
        .is_none_or(|o| o.as_bytes() == config.public_origin.as_bytes())
}

// ---------- 핸들러 ----------

async fn login(State(state): State<AppState>) -> Response {
    let Some(google) = &state.auth.config.google else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Google 로그인이 설정되지 않음 (GOOGLE_CLIENT_ID, GOOGLE_CLIENT_SECRET 필요)",
        )
            .into_response();
    };
    let (Ok(login_state), Ok(nonce), Ok(code_verifier)) =
        (random_token(), random_token(), random_token())
    else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let code_challenge = B64URL.encode(Sha256::digest(code_verifier.as_bytes()));
    // 허용 목록·관리자를 확인할 때만 이메일을 요청한다.
    let scope = if state.auth.config.restricted() {
        "openid email"
    } else {
        "openid"
    };

    {
        let mut pending = state.auth.pending.lock().unwrap();
        pending.retain(|_, p| p.created.elapsed() < LOGIN_TTL);
        if pending.len() >= MAX_PENDING_LOGINS {
            return (StatusCode::SERVICE_UNAVAILABLE, "로그인 요청이 너무 많음").into_response();
        }
        pending.insert(
            login_state.clone(),
            PendingLogin {
                nonce: nonce.clone(),
                code_verifier,
                created: Instant::now(),
            },
        );
    }

    let url = reqwest::Url::parse_with_params(
        &google.auth_url,
        &[
            ("client_id", google.client_id.0.as_str()),
            ("redirect_uri", google.redirect_uri.as_str()),
            ("response_type", "code"),
            ("scope", scope),
            ("state", login_state.as_str()),
            ("nonce", nonce.as_str()),
            ("code_challenge", code_challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("prompt", "select_account"),
        ],
    );
    match url {
        Ok(url) => Redirect::to(url.as_str()).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "Google 인증 URL 생성 실패");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

async fn callback(State(state): State<AppState>, Query(q): Query<CallbackQuery>) -> Response {
    let fail = |msg: &str| (StatusCode::BAD_REQUEST, format!("로그인 실패: {msg}")).into_response();
    let Some(google) = state.auth.config.google.clone() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    if let Some(err) = q.error {
        return fail(&format!("Google 오류 ({err})"));
    }
    let (Some(code), Some(login_state)) = (q.code, q.state) else {
        return fail("code 또는 state 없음");
    };
    // state는 한 번만 사용할 수 있다.
    let pending = state.auth.pending.lock().unwrap().remove(&login_state);
    let Some(pending) = pending.filter(|p| p.created.elapsed() < LOGIN_TTL) else {
        return fail("유효하지 않거나 만료된 로그인 요청 (다시 시도해 주세요)");
    };

    let identity = match exchange_code(&state.auth.http, &google, &code, &pending).await {
        Ok(identity) => identity,
        Err(e) => {
            tracing::warn!(error = %e, "Google 로그인 검증 실패");
            return fail("Google 응답 검증 실패");
        }
    };
    let config = &state.auth.config;
    let mut is_admin = false;
    if config.restricted() {
        // 이메일은 개인정보이므로 로그에 남기지 않는다.
        let email = identity
            .email
            .as_deref()
            .filter(|_| identity.email_verified);
        let in_list = |list: &Option<EmailAllowlist>| matches!((list, email), (Some(l), Some(e)) if l.allows(e));
        is_admin = in_list(&config.admin_emails);
        let allowed = is_admin
            || in_list(&config.allowed_emails)
            || match state.db.access_status(&identity.sub).await {
                Ok(s) => s == Some(AccessStatus::Approved),
                Err(e) => {
                    tracing::error!(error = %e, "사용 신청 상태 조회 실패");
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
            };
        if !allowed {
            // 관리자가 있으면 사용 신청 화면으로 보낸다 (인증된 이메일이 있어야 신청할 수 있다).
            if config.admin_emails.is_some()
                && let Some(email) = email
            {
                return match state.auth.add_applicant(identity.sub, email.to_string()) {
                    Ok(token) => {
                        let cookie = cookie_header(
                            APPLY_COOKIE,
                            &token,
                            APPLY_TTL.as_secs(),
                            config.cookie_secure,
                        );
                        ([(header::SET_COOKIE, cookie)], Redirect::to("/apply")).into_response()
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "사용 신청 화면 이동 실패");
                        (
                            StatusCode::SERVICE_UNAVAILABLE,
                            "잠시 뒤 다시 시도해 주세요.",
                        )
                            .into_response()
                    }
                };
            }
            tracing::warn!("허용 목록에 없는 계정의 로그인 거부");
            return (
                StatusCode::FORBIDDEN,
                "로그인 실패: 사용이 허용되지 않은 계정입니다. 관리자에게 문의해 주세요.",
            )
                .into_response();
        }
    }
    let sub = identity.sub;

    let ttl = config.session_ttl;
    let token = match state.db.upsert_user(&sub).await {
        Ok(user_id) => state.db.create_session_as(user_id, ttl, is_admin).await,
        Err(e) => Err(e),
    };
    match token {
        Ok(token) => {
            let cookie =
                session_cookie_header(&token, ttl.as_secs(), state.auth.config.cookie_secure);
            (
                [(header::SET_COOKIE, cookie)],
                Redirect::to(&state.auth.config.post_login_redirect),
            )
                .into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "로그인 세션 생성 실패");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(token) = session_cookie(&headers)
        && let Err(e) = state.db.delete_session(&token).await
    {
        tracing::error!(error = %e, "로그아웃 세션 삭제 실패");
    }
    let clear = session_cookie_header("", 0, state.auth.config.cookie_secure);
    (StatusCode::NO_CONTENT, [(header::SET_COOKIE, clear)]).into_response()
}

async fn me(State(state): State<AppState>, user: CurrentUser) -> Json<serde_json::Value> {
    let admin = user.is_admin && state.auth.config.admin_emails.is_some();
    Json(json!({ "logged_in": true, "admin": admin }))
}

// ---------- Google 토큰 교환과 ID 토큰 검증 ----------

#[derive(Deserialize)]
struct TokenResponse {
    id_token: Option<String>,
    error: Option<String>,
}

async fn exchange_code(
    http: &reqwest::Client,
    google: &GoogleConfig,
    code: &str,
    pending: &PendingLogin,
) -> anyhow::Result<VerifiedIdentity> {
    let res = http
        .post(&google.token_url)
        .form(&[
            ("code", code),
            ("client_id", google.client_id.0.as_str()),
            ("client_secret", google.client_secret.0.as_str()),
            ("redirect_uri", google.redirect_uri.as_str()),
            ("grant_type", "authorization_code"),
            ("code_verifier", pending.code_verifier.as_str()),
        ])
        .send()
        .await?;
    let status = res.status();
    let body: TokenResponse = res.json().await?;
    if !status.is_success() {
        anyhow::bail!(
            "토큰 교환 실패 (HTTP {status}): {}",
            body.error.unwrap_or_default()
        );
    }
    let id_token = body
        .id_token
        .ok_or_else(|| anyhow::anyhow!("응답에 id_token 없음"))?;
    verify_id_token(&id_token, &google.client_id.0, &pending.nonce, now_secs())
}

#[derive(Deserialize)]
struct IdTokenClaims {
    iss: String,
    aud: serde_json::Value,
    sub: String,
    exp: i64,
    nonce: Option<String>,
    email: Option<String>,
    /// Google은 bool로 주지만 문자열 "true"로 오는 경우도 있어 둘 다 받는다.
    email_verified: Option<serde_json::Value>,
}

/// 검증을 통과한 ID 토큰의 신원 정보. `email`은 scope에 `email`을 요청했을 때만 있다.
pub struct VerifiedIdentity {
    pub sub: String,
    pub email: Option<String>,
    pub email_verified: bool,
}

/// ID 토큰의 클레임을 검증하고 신원 정보를 돌려준다. (서명 검증 생략 이유는 모듈 문서 참고)
pub fn verify_id_token(
    id_token: &str,
    client_id: &str,
    expected_nonce: &str,
    now: i64,
) -> anyhow::Result<VerifiedIdentity> {
    let payload = id_token
        .split('.')
        .nth(1)
        .ok_or_else(|| anyhow::anyhow!("ID 토큰 형식 오류"))?;
    let claims: IdTokenClaims = serde_json::from_slice(&B64URL.decode(payload)?)?;

    if !GOOGLE_ISSUERS.contains(&claims.iss.as_str()) {
        anyhow::bail!("발급자 불일치: {}", claims.iss);
    }
    let aud_ok = match &claims.aud {
        serde_json::Value::String(a) => a == client_id,
        serde_json::Value::Array(list) => list.iter().any(|a| a == client_id),
        _ => false,
    };
    if !aud_ok {
        anyhow::bail!("대상(aud) 불일치");
    }
    // 시계 오차 60초 허용
    if claims.exp + 60 < now {
        anyhow::bail!("ID 토큰 만료");
    }
    if claims.nonce.as_deref() != Some(expected_nonce) {
        anyhow::bail!("nonce 불일치");
    }
    if claims.sub.is_empty() {
        anyhow::bail!("sub 없음");
    }
    let email_verified = match &claims.email_verified {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::String(s)) => s == "true",
        _ => false,
    };
    Ok(VerifiedIdentity {
        sub: claims.sub,
        email: claims.email,
        email_verified,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(claims: serde_json::Value) -> String {
        format!("e30.{}.sig", B64URL.encode(claims.to_string()))
    }

    fn valid() -> serde_json::Value {
        json!({"iss": "https://accounts.google.com", "aud": "cid", "sub": "123", "exp": 2000, "nonce": "n"})
    }

    #[test]
    fn accepts_valid_token() {
        let id = verify_id_token(&token(valid()), "cid", "n", 1000).unwrap();
        assert_eq!(id.sub, "123");
        assert!(id.email.is_none() && !id.email_verified);
        let mut c = valid();
        c["iss"] = json!("accounts.google.com");
        c["aud"] = json!(["other", "cid"]);
        assert_eq!(
            verify_id_token(&token(c), "cid", "n", 1000).unwrap().sub,
            "123"
        );

        for (v, expected) in [
            (json!(true), true),
            (json!("true"), true),
            (json!(false), false),
        ] {
            let mut c = valid();
            c["email"] = json!("a@b.com");
            c["email_verified"] = v;
            let id = verify_id_token(&token(c), "cid", "n", 1000).unwrap();
            assert_eq!(id.email.as_deref(), Some("a@b.com"));
            assert_eq!(id.email_verified, expected);
        }
    }

    #[test]
    fn google_config_debug_hides_client_id_and_secret() {
        let g = GoogleConfig {
            client_id: Secret("my-client-id.apps.googleusercontent.com".into()),
            client_secret: Secret("my-secret".into()),
            redirect_uri: "https://x/cb".into(),
            auth_url: GoogleConfig::AUTH_URL.into(),
            token_url: GoogleConfig::TOKEN_URL.into(),
        };
        let s = format!("{g:?}");
        assert!(
            !s.contains("my-client-id") && !s.contains("my-secret"),
            "{s}"
        );
    }

    #[test]
    fn email_allowlist_matches_addresses_and_domains() {
        let a = EmailAllowlist::parse(" Kim@Example.com, @team.co.kr ,, ").unwrap();
        assert_eq!(a.len(), 2);
        for (email, ok) in [
            ("kim@example.com", true),
            ("KIM@EXAMPLE.COM", true),
            ("lee@example.com", false),
            ("anyone@team.co.kr", true),
            ("x@sub.team.co.kr", false),
            ("x@evilteam.co.kr", false),
            ("@team.co.kr", false),
            ("team.co.kr", false),
            ("", false),
        ] {
            assert_eq!(a.allows(email), ok, "{email}");
        }
        assert!(EmailAllowlist::parse(" , ").is_none());
        assert!(EmailAllowlist::parse("").is_none());
        // 이메일이 로그에 찍히지 않는다
        assert_eq!(format!("{a:?}"), "EmailAllowlist(2개)");
    }

    #[test]
    fn rejects_invalid_claims() {
        for (field, value) in [
            ("iss", json!("https://evil.example")),
            ("aud", json!("other")),
            ("exp", json!(100)),
            ("nonce", json!("x")),
            ("sub", json!("")),
        ] {
            let mut c = valid();
            c[field] = value;
            assert!(
                verify_id_token(&token(c), "cid", "n", 1000).is_err(),
                "{field} 검증 누락"
            );
        }
        assert!(verify_id_token("garbage", "cid", "n", 1000).is_err());
    }

    #[test]
    fn reads_session_cookie_among_others() {
        let mut h = HeaderMap::new();
        h.insert(header::COOKIE, "a=1; evo_session=tok; b=2".parse().unwrap());
        assert_eq!(session_cookie(&h).as_deref(), Some("tok"));
        h.insert(header::COOKIE, "evo_session=".parse().unwrap());
        assert_eq!(session_cookie(&h), None);
    }

    #[test]
    fn secret_is_redacted_in_debug() {
        assert_eq!(format!("{:?}", Secret("s3cr3t".into())), "<redacted>");
    }
}
