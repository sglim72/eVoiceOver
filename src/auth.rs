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
//! 저장 정보: Google `sub`만 저장한다 (scope `openid`). 이메일·이름은 요청하지도 저장하지도 않는다.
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

use crate::db::{UserId, now_secs, random_token};
use crate::server::AppState;

pub const SESSION_COOKIE: &str = "evo_session";
const LOGIN_TTL: Duration = Duration::from_secs(600);
const MAX_PENDING_LOGINS: usize = 10_000;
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
    pub client_id: String,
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
        })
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
        match state.db.session_user(&token).await {
            Ok(Some(user_id)) => Ok(CurrentUser { user_id }),
            Ok(None) => Err(unauthorized()),
            Err(e) => {
                tracing::error!(error = %e, "세션 조회 실패");
                Err(StatusCode::INTERNAL_SERVER_ERROR.into_response())
            }
        }
    }
}

fn session_cookie(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == SESSION_COOKIE)
        .map(|(_, v)| v.to_string())
        .filter(|v| !v.is_empty())
}

fn session_cookie_header(token: &str, max_age_secs: u64, secure: bool) -> String {
    format!(
        "{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age_secs}{}",
        if secure { "; Secure" } else { "" }
    )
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
            ("client_id", google.client_id.as_str()),
            ("redirect_uri", google.redirect_uri.as_str()),
            ("response_type", "code"),
            ("scope", "openid"),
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

    let sub = match exchange_code(&state.auth.http, &google, &code, &pending).await {
        Ok(sub) => sub,
        Err(e) => {
            tracing::warn!(error = %e, "Google 로그인 검증 실패");
            return fail("Google 응답 검증 실패");
        }
    };

    let ttl = state.auth.config.session_ttl;
    let token = match state.db.upsert_user(&sub).await {
        Ok(user_id) => state.db.create_session(user_id, ttl).await,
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

async fn me(_user: CurrentUser) -> Json<serde_json::Value> {
    Json(json!({ "logged_in": true }))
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
) -> anyhow::Result<String> {
    let res = http
        .post(&google.token_url)
        .form(&[
            ("code", code),
            ("client_id", google.client_id.as_str()),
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
    verify_id_token(&id_token, &google.client_id, &pending.nonce, now_secs())
}

#[derive(Deserialize)]
struct IdTokenClaims {
    iss: String,
    aud: serde_json::Value,
    sub: String,
    exp: i64,
    nonce: Option<String>,
}

/// ID 토큰의 클레임을 검증하고 `sub`를 돌려준다. (서명 검증 생략 이유는 모듈 문서 참고)
pub fn verify_id_token(
    id_token: &str,
    client_id: &str,
    expected_nonce: &str,
    now: i64,
) -> anyhow::Result<String> {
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
    Ok(claims.sub)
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
        assert_eq!(
            verify_id_token(&token(valid()), "cid", "n", 1000).unwrap(),
            "123"
        );
        let mut c = valid();
        c["iss"] = json!("accounts.google.com");
        c["aud"] = json!(["other", "cid"]);
        assert_eq!(verify_id_token(&token(c), "cid", "n", 1000).unwrap(), "123");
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
