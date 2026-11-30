mod common;

use std::sync::Arc;

use axum::body::Body;
use axum::http::Request;
use common::{FakeLlm, TestApp, post_json, request};
use evoiceover::llm::{ChatMessage, LlmClient, Role, TokenStream};
use serde_json::json;
use tower::ServiceExt;

#[tokio::test]
async fn health_is_public() {
    let app = TestApp::new(FakeLlm::new(vec![])).await;
    let (status, body) = request(
        app.state.clone(),
        Request::get("/health").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, 200);
    assert!(body.contains(r#""status":"ok""#));
}

#[tokio::test]
async fn feature_endpoints_require_login() {
    let app = TestApp::new(FakeLlm::new(vec!["x."])).await;
    for (uri, body) in [
        ("/chat", json!({"message": "hi"})),
        ("/chat/voice", json!({"message": "hi"})),
        ("/tts", json!({"text": "hi"})),
        ("/tts/normalize", json!({"text": "hi"})),
    ] {
        let (status, _) = request(app.state.clone(), post_json(uri, body)).await;
        assert_eq!(status, 401, "{uri}");
    }
    for uri in ["/conversation", "/me"] {
        let req = Request::get(uri).body(Body::empty()).unwrap();
        assert_eq!(request(app.state.clone(), req).await.0, 401, "{uri}");
    }
    // 잘못된 세션 토큰
    let req = Request::get("/me")
        .header("cookie", "evo_session=bogus")
        .body(Body::empty())
        .unwrap();
    assert_eq!(request(app.state.clone(), req).await.0, 401);
}

#[tokio::test]
async fn chat_streams_deltas_then_done() {
    let app = TestApp::new(FakeLlm::new(vec!["안녕", "하세요"])).await;
    let (status, body) = app.send(app.post("/chat", json!({"message": "hi"}))).await;
    assert_eq!(status, 200);
    let expected = "event: delta\ndata: {\"text\":\"안녕\"}\n\n\
                    event: delta\ndata: {\"text\":\"하세요\"}\n\n\
                    event: done\ndata: {}\n\n";
    assert_eq!(body, expected);
}

#[tokio::test]
async fn chat_sends_system_prompt_and_stored_history() {
    let llm = FakeLlm::new(vec!["A1"]);
    let app = TestApp::new(llm.clone()).await;

    app.send(app.post("/chat", json!({"message": "Q1"}))).await;
    app.send(app.post("/chat", json!({"message": "Q2"}))).await;

    let mut received = llm.received.lock().unwrap()[1].clone();
    // 마지막 사용자 메시지에만 현재 시각이 붙고, 이력은 저장된 원문 그대로
    let last = received.pop().unwrap();
    assert_eq!(last.role, Role::User);
    assert_eq!(common::strip_time(&last.content), "Q2");
    assert_eq!(
        received,
        vec![
            ChatMessage::new(Role::System, common::base_system()),
            ChatMessage::new(Role::User, "Q1"),
            ChatMessage::new(Role::Assistant, "A1"),
        ]
    );
}

#[tokio::test]
async fn conversation_endpoint_returns_own_history_only() {
    let llm = FakeLlm::new(vec!["답변"]);
    let app = TestApp::new(llm.clone()).await;
    app.send(app.post("/chat", json!({"message": "질문"})))
        .await;

    // 같은 DB의 다른 사용자
    let other = TestApp::with_db(llm, app.state.db.clone(), "other-sub").await;
    other
        .send(other.post("/chat", json!({"message": "남의 질문"})))
        .await;

    let (status, body) = app.send(app.get("/conversation")).await;
    assert_eq!(status, 200);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    let msgs = v["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0]["role"], "user");
    assert_eq!(msgs[0]["content"], "질문");
    assert_eq!(msgs[1]["role"], "assistant");
    assert_eq!(msgs[1]["content"], "답변");
    assert!(!body.contains("남의 질문"));
}

#[tokio::test]
async fn chat_error_emits_error_event_and_skips_history() {
    let llm = Arc::new(FakeLlm {
        tokens: vec!["partial"],
        fail_after: Some(1),
        received: Default::default(),
        models: Default::default(),
        installed: None,
    });
    let app = TestApp::new(llm).await;
    let (_, body) = app.send(app.post("/chat", json!({"message": "Q"}))).await;
    assert!(body.contains("event: error"));
    assert!(!body.contains("event: done"));
    assert!(app.state.store.all(app.user_id).await.unwrap().is_empty());
}

#[tokio::test]
async fn chat_rejects_empty_or_too_long_message() {
    let app = TestApp::new(FakeLlm::new(vec![])).await;
    assert_eq!(
        app.send(app.post("/chat", json!({"message": "  "})))
            .await
            .0,
        400
    );
    let long = "가".repeat(2001);
    assert_eq!(
        app.send(app.post("/chat", json!({"message": long})))
            .await
            .0,
        400
    );
}

/// 끝나지 않는 LLM: 응답이 진행 중인 상태를 만든다.
struct PendingLlm;
impl LlmClient for PendingLlm {
    fn chat_stream(&self, _: &str, _: Vec<ChatMessage>) -> TokenStream {
        Box::pin(futures_util::stream::pending())
    }
}

#[tokio::test]
async fn concurrent_request_from_same_user_is_rejected_until_first_finishes() {
    let app = TestApp::new(Arc::new(PendingLlm)).await;
    let router = evoiceover::server::router(app.state.clone());

    // 첫 요청: 헤더만 받고 본문(SSE)은 진행 중인 상태로 둔다.
    let first = router
        .clone()
        .oneshot(app.post("/chat", json!({"message": "1"})))
        .await
        .unwrap();
    assert_eq!(first.status(), 200);

    let second = router
        .clone()
        .oneshot(app.post("/chat", json!({"message": "2"})))
        .await
        .unwrap();
    assert_eq!(second.status(), 409);

    // 첫 요청을 끊으면(drop) 잠금이 풀린다.
    drop(first);
    let third = router
        .oneshot(app.post("/chat", json!({"message": "3"})))
        .await
        .unwrap();
    assert_eq!(third.status(), 200);
}

#[tokio::test]
async fn models_lists_installed_models_with_default_first() {
    let app = TestApp::admin(FakeLlm::new(vec![])).await;
    let (status, body) = app.send(app.get("/models")).await;
    assert_eq!(status, 200);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["default"], "m-small");
    assert_eq!(v["available"], true);
    let names: Vec<&str> = v["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["name"].as_str().unwrap())
        .collect();
    // 기본 모델이 맨 앞, 나머지는 이름순 (= ollama list)
    assert_eq!(names, vec!["m-small", "embed-x", "m-big"]);
}

#[tokio::test]
async fn models_falls_back_to_default_when_ollama_unknown() {
    let llm = Arc::new(FakeLlm {
        installed: None,
        ..Default::default()
    });
    let app = TestApp::admin(llm).await;
    let (_, body) = app.send(app.get("/models")).await;
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["available"], false);
    assert_eq!(v["models"].as_array().unwrap().len(), 1);
    assert_eq!(v["models"][0]["name"], "m-small");
}

#[tokio::test]
async fn models_requires_admin() {
    let app = TestApp::admin(FakeLlm::new(vec![])).await;
    let req = axum::http::Request::get("/models")
        .body(axum::body::Body::empty())
        .unwrap();
    assert_eq!(common::request(app.state.clone(), req).await.0, 401);
    let user = app.user_of("plain").await;
    assert_eq!(user.send(user.get("/models")).await.0, 403);
}

/// 질문마다 모델 지정(측정용)은 관리자 세션만. 일반 사용자는 403이고 Ollama에 보내지 않는다.
#[tokio::test]
async fn chat_requested_model_is_admin_only() {
    let llm = FakeLlm::new(vec!["응."]);
    let app = TestApp::admin(llm.clone()).await;
    app.send(app.post("/chat", json!({"message": "a"}))).await;
    app.send(app.post("/chat", json!({"message": "b", "model": "m-big"})))
        .await;
    assert_eq!(*llm.models.lock().unwrap(), vec!["m-small", "m-big"]);

    let user = app.user_of("plain").await;
    let (status, _) = user
        .send(user.post("/chat", json!({"message": "c", "model": "m-big"})))
        .await;
    assert_eq!(status, 403);
    user.send(user.post("/chat", json!({"message": "d"}))).await;
    assert_eq!(
        *llm.models.lock().unwrap(),
        vec!["m-small", "m-big", "m-small"]
    );
}

/// Ollama에 설치되지 않은 모델 이름은 Ollama에 보내지 않는다.
#[tokio::test]
async fn chat_rejects_model_not_installed() {
    let llm = FakeLlm::new(vec!["응."]);
    let app = TestApp::admin(llm.clone()).await;
    let (status, _) = app
        .send(app.post("/chat", json!({"message": "a", "model": "other:70b"})))
        .await;
    assert_eq!(status, 400);
    assert!(llm.models.lock().unwrap().is_empty());
}

#[tokio::test]
async fn user_model_selection_page_is_removed() {
    let app = TestApp::new(FakeLlm::new(vec![])).await;
    let req = axum::http::Request::get("/select-model")
        .body(axum::body::Body::empty())
        .unwrap();
    assert_eq!(common::request(app.state.clone(), req).await.0, 404);
}
