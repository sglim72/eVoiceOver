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
use evoiceover::auth::{AuthConfig, EmailAllowlist, GoogleConfig, Secret};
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
            client_id: Secret(CLIENT_ID.into()),
            client_secret: Secret(CLIENT_SECRET.into()),
            redirect_uri: "http://localhost:8080/auth/google/callback".into(),
            auth_url: GoogleConfig::AUTH_URL.into(),
            token_url: format!("{token_base}/token"),
        }),
        cookie_secure: false,
        session_ttl: Duration::from_secs(3600),
        post_login_redirect: "/".into(),
        public_origin: "http://localhost:8080".into(),
        allowed_emails: None,
        admin_emails: None,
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

#[tokio::test]
async fn allowlist_requests_email_and_admits_only_listed_verified_accounts() {
    let (base, mock) = spawn_mock_google().await;
    let db = Arc::new(Db::open_in_memory().await.unwrap());
    let mut auth = google_auth(&base);
    auth.allowed_emails = EmailAllowlist::parse("kim@example.com, @team.co.kr");
    let state = build_state(FakeLlm::new(vec![]), db, auth);

    let login = |email: Option<&'static str>, verified: serde_json::Value| {
        let state = state.clone();
        let mock = mock.clone();
        async move {
            let q = start_login(&state).await;
            assert_eq!(q["scope"], "openid email");
            let mut c = claims(&q["nonce"], "u-allow");
            if let Some(e) = email {
                c["email"] = json!(e);
            }
            c["email_verified"] = verified;
            *mock.claims.lock().unwrap() = c;
            callback(&state, "c", &q["state"]).await
        }
    };

    // 허용: 목록의 주소, 허용 도메인
    let (status, cookie) = login(Some("KIM@example.com"), json!(true)).await;
    assert_eq!(status, 303);
    let cookie = cookie.unwrap();
    assert_eq!(send(&state, get("/me", Some(&cookie))).await.status(), 200);
    assert_eq!(login(Some("park@team.co.kr"), json!("true")).await.0, 303);

    // 거부: 목록 밖, 미인증 이메일, 이메일 없음. 세션 쿠키도 발급하지 않는다.
    for (email, verified) in [
        (Some("lee@example.com"), json!(true)),
        (Some("kim@example.com"), json!(false)),
        (None, json!(true)),
    ] {
        let (status, cookie) = login(email, verified).await;
        assert_eq!(status, 403, "{email:?}");
        assert!(cookie.is_none());
    }
}

#[tokio::test]
async fn revoke_all_sessions_logs_everyone_out() {
    let db = Arc::new(Db::open_in_memory().await.unwrap());
    let app = common::TestApp::with_db(FakeLlm::new(vec![]), db.clone(), "u1").await;
    assert_eq!(app.send(app.get("/me")).await.0, 200);
    assert_eq!(db.delete_all_sessions().await.unwrap(), 1);
    assert_eq!(app.send(app.get("/me")).await.0, 401);
}

/// 콜백 → (상태, 쿠키 "이름=값", 이동할 주소)
async fn callback_full(
    state: &AppState,
    login_state: &str,
) -> (StatusCode, Option<String>, Option<String>) {
    let res = send(
        state,
        get(
            &format!("/auth/google/callback?code=c&state={login_state}"),
            None,
        ),
    )
    .await;
    let header = |name: &str| {
        res.headers()
            .get(name)
            .map(|v| v.to_str().unwrap().to_string())
    };
    let cookie = header("set-cookie").map(|v| v.split(';').next().unwrap().to_string());
    (res.status(), cookie, header("location"))
}

fn json_req(method: &str, uri: &str, cookie: &str, body: serde_json::Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .header("cookie", cookie)
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn access_request_flow_apply_approve_revoke() {
    let (base, mock) = spawn_mock_google().await;
    let db = Arc::new(Db::open_in_memory().await.unwrap());
    let mut auth = google_auth(&base);
    auth.allowed_emails = EmailAllowlist::parse("kim@example.com");
    auth.admin_emails = EmailAllowlist::parse("boss@example.com");
    let state = build_state(FakeLlm::new(vec![]), db, auth);

    let login = |sub: &'static str, email: &'static str, verified: bool| {
        let state = state.clone();
        let mock = mock.clone();
        async move {
            let q = start_login(&state).await;
            assert_eq!(q["scope"], "openid email");
            let mut c = claims(&q["nonce"], sub);
            c["email"] = json!(email);
            c["email_verified"] = json!(verified);
            *mock.claims.lock().unwrap() = c;
            callback_full(&state, &q["state"]).await
        }
    };
    let status_of = |cookie: String| {
        let state = state.clone();
        async move {
            let (code, body) = request(state, get("/apply/status", Some(&cookie))).await;
            (
                code,
                serde_json::from_str::<serde_json::Value>(&body).unwrap_or_default(),
            )
        }
    };

    // 1. 허용 목록 밖의 사람: 세션 없이 신청용 쿠키를 받고 /apply로 간다.
    let (code, cookie, location) = login("u-new", "new@other.com", true).await;
    assert_eq!(code, 303);
    assert_eq!(location.as_deref(), Some("/apply"));
    let apply = cookie.unwrap();
    assert!(apply.starts_with("evo_apply="), "{apply}");
    // 신청용 쿠키로는 채팅 등 기능을 쓸 수 없다.
    assert_eq!(send(&state, get("/me", Some(&apply))).await.status(), 401);
    assert_eq!(
        send(&state, get("/conversation", Some(&apply)))
            .await
            .status(),
        401
    );
    assert_eq!(
        send(&state, get("/admin/requests", Some(&apply)))
            .await
            .status(),
        401
    );
    // 신청 화면이 열리고, 아직 신청 전이다.
    assert_eq!(send(&state, get("/apply", None)).await.status(), 200);
    let (code, s) = status_of(apply.clone()).await;
    assert_eq!(code, 200);
    assert_eq!(s["email"], "new@other.com");
    assert_eq!(s["status"], "none");
    // 쿠키 없이 / 가짜 쿠키로는 신청 정보가 없다.
    assert_eq!(status_of("evo_apply=forged".into()).await.0, 401);

    // 2. 신청 (메모 수정 포함), 잘못된 요청은 거절
    let submit = |note: &str| json_req("POST", "/apply", &apply, json!({ "note": note }));
    let (code, body) = request(state.clone(), submit("홍길동, 상담팀")).await;
    assert_eq!((code, body.as_str()), (200, r#"{"status":"pending"}"#));
    assert_eq!(
        request(state.clone(), submit("홍길동, 상담팀 (수정)"))
            .await
            .0,
        200
    );
    assert_eq!(
        status_of(apply.clone()).await.1["note"],
        "홍길동, 상담팀 (수정)"
    );
    assert_eq!(
        request(state.clone(), submit(&"가".repeat(501))).await.0,
        400
    );
    let mut evil = submit("x");
    evil.headers_mut()
        .insert("origin", "https://evil.example".parse().unwrap());
    assert_eq!(request(state.clone(), evil).await.0, 403);

    // 3. 관리자: 항상 로그인되고 관리자 세션을 받는다. 허용 목록 사용자는 관리자가 아니다.
    let (code, admin, _) = login("u-boss", "Boss@Example.com", true).await;
    assert_eq!(code, 303);
    let admin = admin.unwrap();
    assert!(admin.starts_with("evo_session="));
    let (_, me) = request(state.clone(), get("/me", Some(&admin))).await;
    assert_eq!(me, r#"{"admin":true,"logged_in":true}"#);
    let (_, kim, _) = login("u-kim", "kim@example.com", true).await;
    let kim = kim.unwrap();
    let (_, me) = request(state.clone(), get("/me", Some(&kim))).await;
    assert_eq!(me, r#"{"admin":false,"logged_in":true}"#);
    assert_eq!(
        send(&state, get("/admin/requests", Some(&kim)))
            .await
            .status(),
        403
    );
    assert_eq!(
        send(&state, get("/admin/requests", None)).await.status(),
        401
    );
    assert_eq!(send(&state, get("/admin", None)).await.status(), 200);

    // 4. 관리자가 목록을 보고 승인한다.
    let (code, body) = request(state.clone(), get("/admin/requests", Some(&admin))).await;
    assert_eq!(code, 200);
    let list: serde_json::Value = serde_json::from_str(&body).unwrap();
    let req = &list["requests"][0];
    assert_eq!(req["email"], "new@other.com");
    assert_eq!(req["note"], "홍길동, 상담팀 (수정)");
    assert_eq!(req["status"], "pending");
    let id = req["id"].as_i64().unwrap();
    let decide = |action: &str, cookie: &str| {
        json_req(
            "POST",
            &format!("/admin/requests/{id}/{action}"),
            cookie,
            json!({}),
        )
    };
    assert_eq!(request(state.clone(), decide("approve", &kim)).await.0, 403);
    let mut evil = decide("approve", &admin);
    evil.headers_mut()
        .insert("origin", "https://evil.example".parse().unwrap());
    assert_eq!(request(state.clone(), evil).await.0, 403);
    assert_eq!(
        request(state.clone(), decide("approve", &admin)).await.0,
        204
    );
    let missing = json_req("POST", "/admin/requests/9999/approve", &admin, json!({}));
    assert_eq!(request(state.clone(), missing).await.0, 404);
    // 신청 화면도 승인됨을 보여 준다.
    assert_eq!(status_of(apply.clone()).await.1["status"], "approved");

    // 5. 승인된 사람은 다음 로그인부터 세션을 받는다 (관리자 아님).
    let (code, user, location) = login("u-new", "new@other.com", true).await;
    assert_eq!(
        (code, location.as_deref()),
        (StatusCode::SEE_OTHER, Some("/"))
    );
    let user = user.unwrap();
    assert!(user.starts_with("evo_session="));
    let (_, me) = request(state.clone(), get("/me", Some(&user))).await;
    assert_eq!(me, r#"{"admin":false,"logged_in":true}"#);

    // 6. 승인 취소: 바로 로그아웃되고, 다시 로그인하면 신청 화면(거절됨)으로 간다. 다시 신청해도 바뀌지 않는다.
    assert_eq!(
        request(state.clone(), decide("reject", &admin)).await.0,
        204
    );
    assert_eq!(send(&state, get("/me", Some(&user))).await.status(), 401);
    let (_, apply2, location) = login("u-new", "new@other.com", true).await;
    assert_eq!(location.as_deref(), Some("/apply"));
    let apply2 = apply2.unwrap();
    assert_eq!(status_of(apply2.clone()).await.1["status"], "rejected");
    let again = json_req("POST", "/apply", &apply2, json!({ "note": "다시" }));
    let (_, body) = request(state.clone(), again).await;
    assert_eq!(body, r#"{"status":"rejected"}"#);
    // 관리자 세션은 영향 없음
    assert_eq!(send(&state, get("/me", Some(&admin))).await.status(), 200);

    // 7. 인증되지 않은 이메일로는 신청할 수 없다 (403, 쿠키 없음).
    let (code, cookie, _) = login("u-x", "x@other.com", false).await;
    assert_eq!(code, 403);
    assert!(cookie.is_none());
    // 관리자 이메일도 인증되지 않았으면 관리자가 아니다.
    let (code, cookie, _) = login("u-boss2", "boss@example.com", false).await;
    assert_eq!(code, 403);
    assert!(cookie.is_none());
}
