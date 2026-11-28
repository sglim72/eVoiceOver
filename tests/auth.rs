//! Google 로그인 흐름: 가짜 Google 토큰 엔드포인트로 실제 HTTP 교환까지 검증한다.

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Form, State};
use axum::http::{Request, Response, StatusCode};
use axum::routing::post;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use common::{FakeLlm, build_state, request};
use evoiceover::auth::{AuthConfig, GoogleConfig, Secret};
use evoiceover::db::Db;
use evoiceover::server::{self, AppState};
use serde_json::json;
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const CLIENT_ID: &str = "test-client.apps.googleusercontent.com";
const CLIENT_SECRET: &str = "test-secret";

/// 가짜 Google 토큰 엔드포인트. 받은 폼을 기록하고, 테스트가 정한 클레임으로 ID 토큰을 만든다.
#[derive(Clone, Default)]
struct MockGoogle {
    claims: Arc<Mutex<serde_json::Value>>,
    received_form: Arc<Mutex<HashMap<String, String>>>,
}

async fn mock_token(
    State(m): State<MockGoogle>,
    Form(form): Form<HashMap<String, String>>,
) -> (StatusCode, axum::Json<serde_json::Value>) {
    *m.received_form.lock().unwrap() = form.clone();
    if form.get("client_secret").map(String::as_str) != Some(CLIENT_SECRET) {
        return (
            StatusCode::UNAUTHORIZED,
            axum::Json(json!({"error": "invalid_client"})),
        );
    }
    let claims = m.claims.lock().unwrap().clone();
    let id_token = format!("e30.{}.sig", B64URL.encode(claims.to_string()));
    (StatusCode::OK, axum::Json(json!({ "id_token": id_token })))
}

async fn spawn_mock_google() -> (String, MockGoogle) {
    let mock = MockGoogle::default();
    let app = Router::new()
        .route("/token", post(mock_token))
        .with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), mock)
}

fn google_auth(token_base: &str) -> AuthConfig {
    AuthConfig {
        google: Some(GoogleConfig {
            client_id: CLIENT_ID.into(),
            client_secret: Secret(CLIENT_SECRET.into()),
            redirect_uri: "http://localhost:8080/auth/google/callback".into(),
            auth_url: GoogleConfig::AUTH_URL.into(),
            token_url: format!("{token_base}/token"),
        }),
        cookie_secure: false,
        session_ttl: Duration::from_secs(3600),
        post_login_redirect: "/".into(),
        public_origin: "http://localhost:8080".into(),
    }
}

async fn send(state: &AppState, req: Request<Body>) -> Response<axum::body::Body> {
    server::router(state.clone()).oneshot(req).await.unwrap()
}

fn get(uri: &str, cookie: Option<&str>) -> Request<Body> {
    let mut b = Request::get(uri);
    if let Some(c) = cookie {
        b = b.header("cookie", c);
    }
    b.body(Body::empty()).unwrap()
}

/// 로그인 시작 → Google로 보낼 URL의 쿼리 파라미터
async fn start_login(state: &AppState) -> HashMap<String, String> {
    let res = send(state, get("/auth/google/login", None)).await;
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    let location = res.headers()["location"].to_str().unwrap();
    let url = reqwest::Url::parse(location).unwrap();
    assert!(location.starts_with(GoogleConfig::AUTH_URL));
    url.query_pairs().into_owned().collect()
}

/// 콜백 호출 후 응답에서 세션 쿠키("evo_session=...")를 꺼낸다.
async fn callback(state: &AppState, code: &str, login_state: &str) -> (StatusCode, Option<String>) {
    let res = send(
        state,
        get(
            &format!("/auth/google/callback?code={code}&state={login_state}"),
            None,
        ),
    )
    .await;
    let cookie = res
        .headers()
        .get("set-cookie")
        .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_string());
    (res.status(), cookie)
}

fn claims(nonce: &str, sub: &str) -> serde_json::Value {
    json!({
        "iss": "https://accounts.google.com",
        "aud": CLIENT_ID,
        "sub": sub,
        "exp": evoiceover::db::now_secs() + 3600,
        "nonce": nonce,
    })
}

#[tokio::test]
async fn login_redirect_has_pkce_state_nonce_and_minimal_scope() {
    let (base, _) = spawn_mock_google().await;
    let db = Arc::new(Db::open_in_memory().await.unwrap());
    let state = build_state(FakeLlm::new(vec![]), db, google_auth(&base));
    let q = start_login(&state).await;

    assert_eq!(q["client_id"], CLIENT_ID);
    assert_eq!(
        q["redirect_uri"],
        "http://localhost:8080/auth/google/callback"
    );
    assert_eq!(q["response_type"], "code");
    assert_eq!(q["scope"], "openid");
    assert_eq!(q["code_challenge_method"], "S256");
    assert_eq!(q["state"].len(), 64);
    assert_eq!(q["nonce"].len(), 64);
    assert!(!q.contains_key("client_secret"));
}

#[tokio::test]
async fn full_login_chat_restart_and_logout() {
    let (base, mock) = spawn_mock_google().await;
    let dir = std::env::temp_dir().join(format!(
        "evo-auth-test-{}",
        evoiceover::db::random_token().unwrap()
    ));
    let db_path = dir.join("evo.db");

    // --- 서버 1: 로그인 후 대화 ---
    let cookie = {
        let db = Arc::new(Db::open(&db_path).await.unwrap());
        let state = build_state(FakeLlm::new(vec!["반가워요."]), db, google_auth(&base));

        let q = start_login(&state).await;
        *mock.claims.lock().unwrap() = claims(&q["nonce"], "google-user-1");
        let (status, cookie) = callback(&state, "auth-code-1", &q["state"]).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        let cookie = cookie.expect("세션 쿠키");

        // 토큰 교환 요청에 PKCE verifier가 포함되고, challenge와 일치해야 한다.
        let form = mock.received_form.lock().unwrap().clone();
        assert_eq!(form["code"], "auth-code-1");
        assert_eq!(form["grant_type"], "authorization_code");
        assert_eq!(
            B64URL.encode(Sha256::digest(form["code_verifier"].as_bytes())),
            q["code_challenge"]
        );

        assert_eq!(send(&state, get("/me", Some(&cookie))).await.status(), 200);
        let chat = Request::post("/chat")
            .header("content-type", "application/json")
            .header("cookie", &cookie)
            .body(Body::from(json!({"message": "안녕"}).to_string()))
            .unwrap();
        let (status, _) = request(state.clone(), chat).await;
        assert_eq!(status, 200);
        cookie
    };

    // --- 서버 2: 재시작 (같은 DB 파일을 다시 연다) ---
    let db = Arc::new(Db::open(&db_path).await.unwrap());
    let state = build_state(FakeLlm::new(vec![]), db, google_auth(&base));

    // 기존 쿠키로 바로 이전 대화를 볼 수 있다.
    let (status, body) = request(state.clone(), get("/conversation", Some(&cookie))).await;
    assert_eq!(status, 200);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["messages"][0]["content"], "안녕");
    assert_eq!(v["messages"][1]["content"], "반가워요.");

    // 다시 로그인해도 같은 사용자(sub)이므로 같은 대화가 보인다.
    let q = start_login(&state).await;
    *mock.claims.lock().unwrap() = claims(&q["nonce"], "google-user-1");
    let (_, cookie2) = callback(&state, "auth-code-2", &q["state"]).await;
    let (_, body2) = request(state.clone(), get("/conversation", cookie2.as_deref())).await;
    assert_eq!(body, body2);

    // 로그아웃하면 그 쿠키는 더 이상 쓸 수 없다.
    let res = send(
        &state,
        Request::post("/auth/logout")
            .header("cookie", &cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert!(
        res.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
    assert_eq!(send(&state, get("/me", Some(&cookie))).await.status(), 401);
    // 다른 세션(cookie2)은 영향 없음
    assert_eq!(
        send(&state, get("/me", cookie2.as_deref())).await.status(),
        200
    );

    drop(state);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn callback_rejects_unknown_reused_or_tampered_logins() {
    let (base, mock) = spawn_mock_google().await;
    let db = Arc::new(Db::open_in_memory().await.unwrap());
    let state = build_state(FakeLlm::new(vec![]), db, google_auth(&base));

    // 알 수 없는 state
    assert_eq!(callback(&state, "c", "unknown").await.0, 400);

    // nonce 불일치 (다른 로그인 시도의 ID 토큰 재사용 공격)
    let q = start_login(&state).await;
    *mock.claims.lock().unwrap() = claims("other-nonce", "u");
    assert_eq!(callback(&state, "c", &q["state"]).await.0, 400);

    // 정상 로그인 후 같은 state 재사용
    let q = start_login(&state).await;
    *mock.claims.lock().unwrap() = claims(&q["nonce"], "u");
    assert_eq!(callback(&state, "c", &q["state"]).await.0, 303);
    assert_eq!(callback(&state, "c", &q["state"]).await.0, 400);

    // 다른 클라이언트용 토큰 (aud 불일치)
    let q = start_login(&state).await;
    let mut c = claims(&q["nonce"], "u");
    c["aud"] = json!("someone-else");
    *mock.claims.lock().unwrap() = c;
    assert_eq!(callback(&state, "c", &q["state"]).await.0, 400);

    // Google이 오류를 돌려준 경우 (사용자가 동의 화면에서 취소 등)
    let res = send(
        &state,
        get("/auth/google/callback?error=access_denied", None),
    )
    .await;
    assert_eq!(res.status(), 400);
}

#[tokio::test]
async fn login_is_unavailable_without_google_config() {
    let db = Arc::new(Db::open_in_memory().await.unwrap());
    let state = build_state(FakeLlm::new(vec![]), db, common::auth_config());
    let res = send(&state, get("/auth/google/login", None)).await;
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
}
