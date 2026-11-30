//! 사용자 설정 (목소리·속도): `/settings` API와 채팅·TTS 적용. 모델은 관리자가 정한다 (`tests/admin.rs`).

mod common;

use common::{FakeLlm, TestApp, fake_tts_pool_with_voices};
use evoiceover::tts::Voice;
use serde_json::{Value, json};

fn put(app: &TestApp, body: Value) -> axum::http::Request<axum::body::Body> {
    let mut req = app.post("/settings", body);
    *req.method_mut() = axum::http::Method::PUT;
    req
}

async fn get_settings(app: &TestApp) -> Value {
    let (status, body) = app.send(app.get("/settings")).await;
    assert_eq!(status, 200);
    serde_json::from_str(&body).unwrap()
}

#[tokio::test]
async fn settings_start_with_server_defaults() {
    let app = TestApp::new(FakeLlm::new(vec![])).await;
    let s = get_settings(&app).await;
    assert!(s["model"].is_null() && s["voice"].is_null() && s["speed"].is_null());
    assert_eq!(s["effective"]["model"], "m-small");
    assert_eq!(s["effective"]["voice"], 2);
    assert_eq!(s["effective"]["speed"], 1.0);
    assert_eq!(s["voices"], 10);
}

#[tokio::test]
async fn settings_require_login() {
    let app = TestApp::new(FakeLlm::new(vec![])).await;
    let req = axum::http::Request::get("/settings")
        .body(axum::body::Body::empty())
        .unwrap();
    assert_eq!(common::request(app.state.clone(), req).await.0, 401);
}

#[tokio::test]
async fn partial_update_keeps_other_fields_and_null_resets() {
    let app = TestApp::new(FakeLlm::new(vec![])).await;
    let (status, _) = app
        .send(put(&app, json!({"voice": 7, "speed": 1.25})))
        .await;
    assert_eq!(status, 200);
    let (_, body) = app.send(put(&app, json!({"speed": 1.2}))).await;
    assert!(body.contains(r#""speed":1.2,"#), "{body}");
    app.send(put(&app, json!({"speed": 1.25}))).await;
    let s = get_settings(&app).await;
    assert_eq!(s["voice"], 7);
    assert_eq!(s["speed"], 1.25);

    app.send(put(&app, json!({"voice": null}))).await;
    let s = get_settings(&app).await;
    assert!(s["voice"].is_null());
    assert_eq!(s["effective"]["voice"], 2);
    assert_eq!(s["speed"], 1.25);
}

#[tokio::test]
async fn invalid_settings_are_rejected_and_not_saved() {
    let app = TestApp::new(FakeLlm::new(vec![])).await;
    for body in [
        json!({"voice": 10}),
        json!({"voice": -1}),
        json!({"voice": "3"}),
        json!({"speed": 2.0}),
        json!({"speed": 0.1}),
        json!({"model": "other:70b"}),
        json!({"color": "red"}),
    ] {
        let (status, _) = app.send(put(&app, body.clone())).await;
        assert_eq!(status, 400, "{body}");
    }
    let s = get_settings(&app).await;
    assert!(s["model"].is_null() && s["voice"].is_null() && s["speed"].is_null());
}

#[tokio::test]
async fn settings_are_per_user() {
    let db = std::sync::Arc::new(evoiceover::db::Db::open_in_memory().await.unwrap());
    let a = TestApp::with_db(FakeLlm::new(vec![]), db.clone(), "a").await;
    let b = TestApp::with_db(FakeLlm::new(vec![]), db, "b").await;
    a.send(put(&a, json!({"voice": 5}))).await;
    assert_eq!(get_settings(&a).await["voice"], 5);
    assert!(get_settings(&b).await["voice"].is_null());
}

#[tokio::test]
async fn chat_uses_admin_model_and_saved_voice() {
    let llm = FakeLlm::new(vec!["안녕하세요. ", "반가워요."]);
    let mut app = TestApp::new(llm.clone()).await;
    let (pool, _, voices) = fake_tts_pool_with_voices(2);
    app.state.tts = pool;

    // 사용자는 모델을 고를 수 없다.
    let (status, _) = app.send(put(&app, json!({"model": "m-big"}))).await;
    assert_eq!(status, 400);
    app.send(put(&app, json!({"voice": 4, "speed": 0.9}))).await;
    app.state.chat_model.set("m-big"); // 관리자가 바꾼 것과 같음
    let (status, _) = app
        .send(app.post("/chat/voice", json!({"message": "hi"})))
        .await;
    assert_eq!(status, 200);
    assert_eq!(*llm.models.lock().unwrap(), vec!["m-big"]);
    let expected = Voice {
        speaker_id: 4,
        speed: 0.9,
    };
    let got = voices.lock().unwrap().clone();
    assert_eq!(got.len(), 2);
    assert!(got.iter().all(|v| *v == expected), "{got:?}");
}

/// 예전에 사용자가 골라 저장한 모델은 무시하고 관리자가 정한 모델을 쓴다.
#[tokio::test]
async fn old_user_saved_model_is_ignored() {
    let llm = FakeLlm::new(vec!["응."]);
    let app = TestApp::new(llm.clone()).await;
    app.state
        .db
        .save_settings(
            app.user_id,
            &evoiceover::db::UserSettings {
                model: Some("deleted:7b".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let (status, _) = app.send(app.post("/chat", json!({"message": "a"}))).await;
    assert_eq!(status, 200);
    assert_eq!(*llm.models.lock().unwrap(), vec!["m-small"]);
}

#[tokio::test]
async fn tts_preview_uses_requested_or_saved_voice() {
    let mut app = TestApp::new(FakeLlm::new(vec![])).await;
    let (pool, _, voices) = fake_tts_pool_with_voices(1);
    app.state.tts = pool;

    app.send(app.post("/tts", json!({"text": "가", "voice": 9, "speed": 1.5})))
        .await;
    app.send(put(&app, json!({"voice": 1}))).await;
    app.send(app.post("/tts", json!({"text": "나"}))).await;
    let (status, _) = app
        .send(app.post("/tts", json!({"text": "다", "voice": 10})))
        .await;
    assert_eq!(status, 400);

    let got = voices.lock().unwrap().clone();
    assert_eq!(
        got,
        vec![
            Voice {
                speaker_id: 9,
                speed: 1.5
            },
            Voice {
                speaker_id: 1,
                speed: 1.0
            },
        ]
    );
}

#[tokio::test]
async fn voice_page_is_public() {
    let app = TestApp::new(FakeLlm::new(vec![])).await;
    let req = axum::http::Request::get("/select-voice")
        .body(axum::body::Body::empty())
        .unwrap();
    let (status, body) = common::request(app.state.clone(), req).await;
    assert_eq!(status, 200);
    assert!(body.contains("목소리 선택"));
}
