//! WebSocket `/ws` (7단계): 실제 포트에 서버를 띄우고 tungstenite Client로 접속해 검증한다.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use common::{FAKE_TTS_SAMPLE_RATE, FakeLlm, TestApp};
use evoiceover::llm::{ChatMessage, LlmClient, TokenStream};
use evoiceover::server::{self, AppState};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{self, Message};

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn serve(state: AppState) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, server::router(state)).await.unwrap() });
    format!("ws://{addr}/ws")
}

async fn connect(
    url: &str,
    cookie: Option<&str>,
    origin: Option<&str>,
) -> Result<Ws, tungstenite::Error> {
    let mut req = url.into_client_request().unwrap();
    if let Some(c) = cookie {
        req.headers_mut().insert("cookie", c.parse().unwrap());
    }
    if let Some(o) = origin {
        req.headers_mut().insert("origin", o.parse().unwrap());
    }
    tokio_tungstenite::connect_async(req)
        .await
        .map(|(ws, _)| ws)
}

async fn login_ws(app: &TestApp) -> Ws {
    let url = serve(app.state.clone()).await;
    connect(&url, Some(&app.cookie), Some("http://localhost:8080"))
        .await
        .unwrap()
}

async fn send(ws: &mut Ws, v: Value) {
    ws.send(Message::text(v.to_string())).await.unwrap();
}

/// 다음 텍스트 메시지 (ping/pong 무시). 바이너리면 Err로 돌려준다.
async fn next(ws: &mut Ws) -> Result<Value, Vec<u8>> {
    loop {
        let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("서버 응답 시간 초과")
            .expect("연결 종료")
            .unwrap();
        match msg {
            Message::Text(t) => return Ok(serde_json::from_str(&t).unwrap()),
            Message::Binary(b) => return Err(b.to_vec()),
            _ => continue,
        }
    }
}

async fn next_json(ws: &mut Ws) -> Value {
    next(ws).await.expect("텍스트 메시지를 기대함")
}

fn status_of(err: tungstenite::Error) -> u16 {
    match err {
        tungstenite::Error::Http(res) => res.status().as_u16(),
        other => panic!("HTTP 거절을 기대함: {other:?}"),
    }
}

#[tokio::test]
async fn ws_requires_login() {
    let app = TestApp::new(FakeLlm::new(vec![])).await;
    let url = serve(app.state.clone()).await;
    let err = connect(&url, None, Some("http://localhost:8080"))
        .await
        .unwrap_err();
    assert_eq!(status_of(err), 401);
}

/// 다른 사이트의 페이지가 사용자의 쿠키로 접속하는 것(CSWSH)을 막는다.
#[tokio::test]
async fn ws_rejects_foreign_origin() {
    let app = TestApp::new(FakeLlm::new(vec![])).await;
    let url = serve(app.state.clone()).await;
    let err = connect(&url, Some(&app.cookie), Some("https://evil.example"))
        .await
        .unwrap_err();
    assert_eq!(status_of(err), 403);
}

#[tokio::test]
async fn ws_chat_streams_text_and_binary_audio_then_saves() {
    let app = TestApp::new(FakeLlm::new(vec!["안녕하세요. ", "반가워요."])).await;
    let mut ws = login_ws(&app).await;
    send(&mut ws, json!({"type": "chat", "message": "hi"})).await;

    let mut text = String::new();
    let mut frames: Vec<(Value, Vec<u8>)> = vec![];
    loop {
        let m = next_json(&mut ws).await;
        match m["type"].as_str().unwrap() {
            "delta" => text.push_str(m["text"].as_str().unwrap()),
            "audio" => {
                // 메타데이터 바로 뒤에 같은 seq의 바이너리 프레임이 온다
                let bin = next(&mut ws).await.expect_err("바이너리 프레임을 기대함");
                frames.push((m, bin));
            }
            "done" => {
                assert!(m["timings"]["first_audio_ms"].is_u64());
                break;
            }
            other => panic!("예상하지 못한 메시지: {other} {m}"),
        }
    }
    assert_eq!(text, "안녕하세요. 반가워요.");
    assert_eq!(frames.len(), 2);
    for (i, (meta, bin)) in frames.iter().enumerate() {
        assert_eq!(meta["seq"], i);
        assert_eq!(meta["sample_rate"], FAKE_TTS_SAMPLE_RATE);
        let seq = u32::from_le_bytes(bin[0..4].try_into().unwrap());
        let rate = u32::from_le_bytes(bin[4..8].try_into().unwrap());
        assert_eq!(seq as usize, i);
        assert_eq!(rate, FAKE_TTS_SAMPLE_RATE);
        // 가짜 TTS는 (전처리된) 글자 수 × 100 샘플, 샘플당 2바이트
        let chars = meta["text"].as_str().unwrap().chars().count();
        assert_eq!(bin.len(), 8 + chars * 100 * 2);
    }

    let saved = app.state.store.all(app.user_id).await.unwrap();
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[1].content, "안녕하세요. 반가워요.");

    // 같은 연결로 다음 질문도 할 수 있다
    send(&mut ws, json!({"type": "chat", "message": "또"})).await;
    loop {
        if next(&mut ws).await.is_ok_and(|m| m["type"] == "done") {
            break;
        }
    }
    assert_eq!(app.state.store.all(app.user_id).await.unwrap().len(), 4);
}

#[tokio::test]
async fn ws_reports_busy_when_another_response_is_running() {
    let app = TestApp::new(FakeLlm::new(vec!["응."])).await;
    let _other_tab = app.state.user_locks.try_acquire(app.user_id).unwrap();
    let mut ws = login_ws(&app).await;
    send(&mut ws, json!({"type": "chat", "message": "hi"})).await;
    let m = next_json(&mut ws).await;
    assert_eq!(m["type"], "error");
    assert_eq!(m["code"], "busy");
}

#[tokio::test]
async fn ws_rejects_malformed_and_empty_messages() {
    let app = TestApp::new(FakeLlm::new(vec![])).await;
    let mut ws = login_ws(&app).await;
    send(&mut ws, json!({"type": "nope"})).await;
    assert_eq!(next_json(&mut ws).await["code"], "bad_request");
    send(&mut ws, json!({"type": "chat", "message": "   "})).await;
    assert_eq!(next_json(&mut ws).await["code"], "bad_request");
}

/// 토큰 하나를 보낸 뒤 끝나지 않는 LLM. 스트림이 drop 되면(= Ollama 요청 중단) 표시한다.
struct HangingLlm {
    dropped: Arc<AtomicBool>,
}

struct DropFlag(Arc<AtomicBool>);
impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl LlmClient for HangingLlm {
    fn chat_stream(&self, _: &str, _: Vec<ChatMessage>) -> TokenStream {
        let flag = DropFlag(self.dropped.clone());
        Box::pin(async_stream::stream! {
            let _flag = flag;
            yield Ok("생각 중".to_string());
            std::future::pending::<()>().await;
        })
    }
}

async fn hanging_app() -> (TestApp, Arc<AtomicBool>) {
    let dropped = Arc::new(AtomicBool::new(false));
    let app = TestApp::new(Arc::new(HangingLlm {
        dropped: dropped.clone(),
    }))
    .await;
    (app, dropped)
}

async fn wait_for(flag: &AtomicBool) -> bool {
    for _ in 0..100 {
        if flag.load(Ordering::SeqCst) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

#[tokio::test]
async fn ws_cancel_stops_llm_and_saves_nothing() {
    let (app, dropped) = hanging_app().await;
    let mut ws = login_ws(&app).await;
    send(&mut ws, json!({"type": "chat", "message": "hi"})).await;
    assert_eq!(next_json(&mut ws).await["type"], "delta");

    send(&mut ws, json!({"type": "cancel"})).await;
    assert_eq!(next_json(&mut ws).await["type"], "cancelled");
    assert!(wait_for(&dropped).await, "LLM 요청이 중단되지 않음");
    assert!(app.state.store.all(app.user_id).await.unwrap().is_empty());
    assert!(
        app.state.user_locks.try_acquire(app.user_id).is_some(),
        "사용자 잠금이 풀리지 않음"
    );
}

#[tokio::test]
async fn ws_disconnect_stops_llm_and_releases_lock() {
    let (app, dropped) = hanging_app().await;
    let mut ws = login_ws(&app).await;
    send(&mut ws, json!({"type": "chat", "message": "hi"})).await;
    assert_eq!(next_json(&mut ws).await["type"], "delta");

    drop(ws); // 브라우저 탭을 닫은 경우
    assert!(wait_for(&dropped).await, "연결이 끊겨도 LLM 요청이 계속됨");
    let mut released = false;
    for _ in 0..100 {
        if app.state.user_locks.try_acquire(app.user_id).is_some() {
            released = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(released, "사용자 잠금이 풀리지 않음");
    assert!(app.state.store.all(app.user_id).await.unwrap().is_empty());
}

#[tokio::test]
async fn index_page_is_public_and_shows_ai_voice_notice() {
    let app = TestApp::new(FakeLlm::new(vec![])).await;
    let (status, content_type, body) = common::request_raw(
        app.state.clone(),
        axum::http::Request::get("/")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, 200);
    assert!(content_type.starts_with("text/html"));
    let html = String::from_utf8(body).unwrap();
    assert!(html.contains("AI 음성"));
    assert!(html.contains("서버에 저장됩니다"));
}

#[tokio::test]
async fn ws_chat_with_model_reports_it_and_rejects_unknown() {
    let llm = FakeLlm::new(vec!["응."]);
    let app = TestApp::admin(llm.clone()).await;

    // 일반 사용자는 질문마다 모델을 고를 수 없다 (관리자가 정함).
    let user = app.user_of("plain").await;
    let mut ws = login_ws(&user).await;
    send(
        &mut ws,
        json!({"type": "chat", "message": "a", "model": "m-big"}),
    )
    .await;
    let m = next_json(&mut ws).await;
    assert_eq!(m["type"], "error");
    assert_eq!(m["code"], "forbidden");
    drop(ws);

    let mut ws = login_ws(&app).await;

    send(
        &mut ws,
        json!({"type": "chat", "message": "a", "model": "nope:1b"}),
    )
    .await;
    let m = next_json(&mut ws).await;
    assert_eq!(m["type"], "error");
    assert_eq!(m["code"], "bad_request");

    send(
        &mut ws,
        json!({"type": "chat", "message": "a", "model": "m-big"}),
    )
    .await;
    let done = loop {
        if let Ok(m) = next(&mut ws).await
            && m["type"] == "done"
        {
            break m;
        }
    };
    assert_eq!(done["model"], "m-big");
    assert_eq!(*llm.models.lock().unwrap(), vec!["m-big"]);
}

#[tokio::test]
async fn ws_chat_uses_saved_voice() {
    let mut app = TestApp::new(FakeLlm::new(vec!["안녕."])).await;
    let (pool, _, voices) = common::fake_tts_pool_with_voices(1);
    app.state.tts = pool;
    app.state
        .db
        .save_settings(
            app.user_id,
            &evoiceover::db::UserSettings {
                voice: Some(6),
                speed: Some(1.1),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let mut ws = login_ws(&app).await;
    send(&mut ws, json!({"type": "chat", "message": "hi"})).await;
    loop {
        if next(&mut ws).await.is_ok_and(|m| m["type"] == "done") {
            break;
        }
    }
    assert_eq!(
        *voices.lock().unwrap(),
        vec![evoiceover::tts::Voice {
            speaker_id: 6,
            speed: 1.1
        }]
    );
}
