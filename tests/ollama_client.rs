//! 가짜 Ollama HTTP 서버를 띄워 OllamaClient의 NDJSON 처리와 오류 처리를 검증한다.

use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{get, post};
use evoiceover::llm::{ChatMessage, LlmClient, LlmError, Role};
use evoiceover::ollama::{OllamaClient, OllamaConfig};
use futures_util::StreamExt;

async fn spawn_mock(handler: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, handler).await.unwrap() });
    format!("http://{addr}")
}

fn client(base_url: String, idle: Duration) -> OllamaClient {
    OllamaClient::new(OllamaConfig {
        base_url,
        model: "m".into(),
        num_ctx: 2048,
        idle_timeout: idle,
        keep_alive: "1h".into(),
    })
    .unwrap()
}

fn msgs() -> Vec<ChatMessage> {
    vec![ChatMessage::new(Role::User, "hi")]
}

async fn collect(c: &OllamaClient) -> (Vec<String>, Option<LlmError>) {
    let mut s = c.chat_stream("m", msgs());
    let mut out = vec![];
    while let Some(item) = s.next().await {
        match item {
            Ok(t) => out.push(t),
            Err(e) => return (out, Some(e)),
        }
    }
    (out, None)
}

/// 줄이 청크 경계에서 잘려 도착해도 올바르게 조립해야 한다.
#[tokio::test]
async fn streams_tokens_across_chunk_boundaries() {
    let app = Router::new().route(
        "/api/chat",
        post(|| async {
            let parts: Vec<Result<&'static str, std::io::Error>> = vec![
                Ok("{\"message\":{\"role\":\"assistant\",\"content\":\"안\"},\"done\":false}\n{\"mess"),
                Ok("age\":{\"role\":\"assistant\",\"content\":\"녕\"},\"done\":false}\n"),
                Ok("{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true}\n"),
            ];
            Response::new(Body::from_stream(futures_util::stream::iter(parts)))
        }),
    );
    let c = client(spawn_mock(app).await, Duration::from_secs(5));
    let (tokens, err) = collect(&c).await;
    assert!(err.is_none());
    assert_eq!(tokens, vec!["안", "녕"]);
}

#[tokio::test]
async fn http_error_is_reported_with_message() {
    let app = Router::new().route(
        "/api/chat",
        post(|| async { (StatusCode::NOT_FOUND, r#"{"error":"model 'm' not found"}"#) }),
    );
    let c = client(spawn_mock(app).await, Duration::from_secs(5));
    let (_, err) = collect(&c).await;
    match err {
        Some(LlmError::Http { status, message }) => {
            assert_eq!(status, 404);
            assert_eq!(message, "model 'm' not found");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[tokio::test]
async fn mid_stream_error_line_is_reported() {
    let app = Router::new().route(
        "/api/chat",
        post(|| async {
            "{\"message\":{\"role\":\"assistant\",\"content\":\"a\"},\"done\":false}\n{\"error\":\"oom\"}\n"
        }),
    );
    let c = client(spawn_mock(app).await, Duration::from_secs(5));
    let (tokens, err) = collect(&c).await;
    assert_eq!(tokens, vec!["a"]);
    assert!(matches!(err, Some(LlmError::Response(m)) if m == "oom"));
}

#[tokio::test]
async fn connection_refused_is_connect_error() {
    // 바인드 후 바로 닫아 사용되지 않는 포트를 얻는다.
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let c = client(format!("http://127.0.0.1:{port}"), Duration::from_secs(5));
    let (_, err) = collect(&c).await;
    assert!(matches!(err, Some(LlmError::Connect(_))));
}

#[tokio::test]
async fn stalled_stream_times_out() {
    let app = Router::new().route(
        "/api/chat",
        post(|| async {
            let s = futures_util::stream::pending::<Result<&'static str, std::io::Error>>();
            Response::new(Body::from_stream(s))
        }),
    );
    let c = client(spawn_mock(app).await, Duration::from_millis(200));
    let (_, err) = collect(&c).await;
    assert!(matches!(err, Some(LlmError::Timeout)));
}

/// 채팅 요청에 keep_alive·num_ctx·think:false가 실려야 한다.
#[tokio::test]
async fn chat_request_sends_keep_alive() {
    let (tx, rx) = tokio::sync::oneshot::channel::<serde_json::Value>();
    let tx = std::sync::Arc::new(std::sync::Mutex::new(Some(tx)));
    let app = Router::new().route(
        "/api/chat",
        post(move |axum::Json(body): axum::Json<serde_json::Value>| {
            let tx = tx.clone();
            async move {
                if let Some(tx) = tx.lock().unwrap().take() {
                    let _ = tx.send(body);
                }
                "{\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true}\n"
            }
        }),
    );
    let c = client(spawn_mock(app).await, Duration::from_secs(5));
    let _ = collect(&c).await;
    let body = rx.await.unwrap();
    assert_eq!(body["model"], "m");
    assert_eq!(body["keep_alive"], "1h");
    assert_eq!(body["think"], false);
    assert_eq!(body["stream"], true);
    assert_eq!(body["options"]["num_ctx"], 2048);
}

/// 예열은 빈 messages, stream:false, 같은 num_ctx로 요청한다.
#[tokio::test]
async fn warm_up_loads_model_without_messages() {
    let (tx, rx) = tokio::sync::oneshot::channel::<serde_json::Value>();
    let tx = std::sync::Arc::new(std::sync::Mutex::new(Some(tx)));
    let app = Router::new().route(
        "/api/chat",
        post(move |axum::Json(body): axum::Json<serde_json::Value>| {
            let tx = tx.clone();
            async move {
                if let Some(tx) = tx.lock().unwrap().take() {
                    let _ = tx.send(body);
                }
                r#"{"model":"m","message":{"role":"assistant","content":""},"done":true,"done_reason":"load"}"#
            }
        }),
    );
    let c = client(spawn_mock(app).await, Duration::from_secs(5));
    c.warm_up().await.unwrap();
    let body = rx.await.unwrap();
    assert_eq!(body["messages"], serde_json::json!([]));
    assert_eq!(body["stream"], false);
    assert_eq!(body["keep_alive"], "1h");
    assert_eq!(body["options"]["num_ctx"], 2048);
}

#[tokio::test]
async fn warm_up_reports_http_error() {
    let app = Router::new().route(
        "/api/chat",
        post(|| async { (StatusCode::NOT_FOUND, r#"{"error":"model 'm' not found"}"#) }),
    );
    let c = client(spawn_mock(app).await, Duration::from_secs(5));
    assert!(matches!(
        c.warm_up().await,
        Err(LlmError::Http { status: 404, .. })
    ));
}

#[tokio::test]
async fn installed_models_reads_tags() {
    let app = Router::new().route(
        "/api/tags",
        get(|| async { r#"{"models":[{"name":"gemma4:e4b","size":1},{"name":"gemma4:12b"}]}"# }),
    );
    let c = client(spawn_mock(app).await, Duration::from_secs(5));
    assert_eq!(
        c.installed_models().await,
        Some(vec!["gemma4:e4b".to_string(), "gemma4:12b".to_string()])
    );
}

#[tokio::test]
async fn installed_models_is_none_when_ollama_is_down() {
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let c = client(format!("http://127.0.0.1:{port}"), Duration::from_secs(5));
    assert_eq!(c.installed_models().await, None);
}
