//! 관리자 설정 (`/admin/settings`): 모든 사용자가 쓰는 답변 모델, 사용 신청 최대 승인 인원.

mod common;

use axum::body::Body;
use axum::http::Request;
use common::{FakeLlm, TestApp};
use evoiceover::server::CHAT_MODEL_KEY;
use serde_json::{Value, json};

fn put_settings(app: &TestApp, body: Value) -> Request<Body> {
    let mut req = app.post("/admin/settings", body);
    *req.method_mut() = axum::http::Method::PUT;
    req
}

async fn settings(app: &TestApp) -> Value {
    let (status, body) = app.send(app.get("/admin/settings")).await;
    assert_eq!(status, 200, "{body}");
    serde_json::from_str(&body).unwrap()
}

#[tokio::test]
async fn admin_settings_require_admin() {
    let app = TestApp::admin(FakeLlm::new(vec![])).await;
    let user = app.user_of("plain").await;
    assert_eq!(user.send(user.get("/admin/settings")).await.0, 403);
    assert_eq!(
        user.send(put_settings(&user, json!({"model": "m-big"})))
            .await
            .0,
        403
    );
    let anon = Request::get("/admin/settings").body(Body::empty()).unwrap();
    assert_eq!(common::request(app.state.clone(), anon).await.0, 401);

    // 관리자 세션이어도 EVO_ADMIN_EMAILS가 없으면 관리 기능은 꺼진다.
    let no_admin_cfg = TestApp::new(FakeLlm::new(vec![])).await;
    assert_eq!(
        no_admin_cfg
            .send(no_admin_cfg.get("/admin/settings"))
            .await
            .0,
        403
    );
}

#[tokio::test]
async fn admin_changes_model_for_everyone_and_it_persists() {
    let llm = FakeLlm::new(vec!["응."]);
    let app = TestApp::admin(llm.clone()).await;
    let user = app.user_of("plain").await;

    let s = settings(&app).await;
    assert_eq!(s["model"], "m-small");
    assert_eq!(s["server_default_model"], "m-small");

    // 설치되지 않은 모델, 잘못된 값은 거절하고 바꾸지 않는다.
    for body in [
        json!({"model": "other:70b"}),
        json!({"model": 3}),
        json!({"color": "red"}),
    ] {
        assert_eq!(
            app.send(put_settings(&app, body.clone())).await.0,
            400,
            "{body}"
        );
    }
    assert_eq!(settings(&app).await["model"], "m-small");

    // 다른 사이트에서 온 요청은 막는다.
    let mut evil = put_settings(&app, json!({"model": "m-big"}));
    evil.headers_mut()
        .insert("origin", "https://evil.example".parse().unwrap());
    assert_eq!(app.send(evil).await.0, 403);

    // 바꾸면 바로 모든 사용자에게 적용되고 DB에 저장된다 (재시작 후 main.rs가 읽음).
    let (status, body) = app
        .send(put_settings(&app, json!({"model": "m-big"})))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["model"],
        "m-big"
    );
    user.send(user.post("/chat", json!({"message": "a"}))).await;
    assert_eq!(*llm.models.lock().unwrap(), vec!["m-big"]);
    let (_, body) = user.send(user.get("/settings")).await;
    assert!(body.contains(r#""model":"m-big""#), "{body}");
    let db = app.state.db.clone();
    assert_eq!(
        db.app_setting(CHAT_MODEL_KEY).await.unwrap().as_deref(),
        Some("m-big")
    );

    // null(또는 서버 기본 모델 이름)이면 서버 기본으로 돌아가고 저장값도 지운다.
    app.send(put_settings(&app, json!({"model": null}))).await;
    assert_eq!(settings(&app).await["model"], "m-small");
    assert_eq!(db.app_setting(CHAT_MODEL_KEY).await.unwrap(), None);
}

#[tokio::test]
async fn max_approved_users_blocks_new_approvals() {
    let app = TestApp::admin(FakeLlm::new(vec![])).await;
    let db = app.state.db.clone();
    for (sub, email) in [("s1", "a@x.com"), ("s2", "b@x.com")] {
        db.submit_access_request(sub, email, "").await.unwrap();
    }
    let list = db.list_access_requests().await.unwrap();
    let id_of = |email: &str| list.iter().find(|r| r.email == email).unwrap().id;
    let (a, b) = (id_of("a@x.com"), id_of("b@x.com"));
    let decide =
        |id: i64, action: &str| app.post(&format!("/admin/requests/{id}/{action}"), json!({}));

    // 처음에는 제한 없음
    let s = settings(&app).await;
    assert!(s["max_approved_users"].is_null());
    assert_eq!(s["pending_requests"], 2);

    // 잘못된 값은 거절
    for v in [json!(-1), json!(1.5), json!("2"), json!(100_001)] {
        let body = json!({ "max_approved_users": v });
        assert_eq!(
            app.send(put_settings(&app, body.clone())).await.0,
            400,
            "{body}"
        );
    }

    let (status, body) = app
        .send(put_settings(&app, json!({"max_approved_users": 1})))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["max_approved_users"],
        1
    );

    // 1명 승인 → 다 참 → 다음 승인은 409, 이미 승인된 것을 다시 승인하는 것은 괜찮다.
    assert_eq!(app.send(decide(a, "approve")).await.0, 204);
    let (status, body) = app.send(decide(b, "approve")).await;
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("최대 승인 인원"), "{body}");
    assert_eq!(app.send(decide(a, "approve")).await.0, 204);
    assert_eq!(settings(&app).await["approved_users"], 1);
    // 거절은 막지 않는다.
    assert_eq!(app.send(decide(b, "reject")).await.0, 204);

    // 승인을 취소하면 자리가 난다.
    assert_eq!(app.send(decide(a, "reject")).await.0, 204);
    assert_eq!(app.send(decide(b, "approve")).await.0, 204);

    // 0명이면 아무도 새로 승인할 수 없고, 줄여도 이미 승인된 사람은 그대로다.
    app.send(put_settings(&app, json!({"max_approved_users": 0})))
        .await;
    assert_eq!(app.send(decide(a, "approve")).await.0, 409);
    assert_eq!(settings(&app).await["approved_users"], 1);

    // 제한 없음으로 되돌리면 다시 승인된다.
    app.send(put_settings(&app, json!({"max_approved_users": null})))
        .await;
    assert_eq!(app.send(decide(a, "approve")).await.0, 204);
    assert_eq!(settings(&app).await["approved_users"], 2);
}
