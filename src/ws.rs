//! 브라우저용 음성 채팅 WebSocket (`GET /ws`, 7단계).
//!
//! 프로토콜 명세: `docs/client-protocol.md`. 요약:
//! - Client → 서버 (텍스트 JSON): `{"type":"chat","message","model"?}`, `{"type":"cancel"}`
//! - 서버 → Client (텍스트 JSON): `delta`, `audio`(메타데이터), `audio_error`, `done`, `cancelled`, `error`
//! - 서버 → Client (바이너리): 문장 음성. `[seq: u32 LE][sample_rate: u32 LE][16-bit PCM LE 모노 샘플...]`
//!   각 바이너리 프레임은 같은 seq의 `audio` 텍스트 메시지 바로 뒤에 온다.
//!
//! 인증은 업그레이드 요청의 로그인 쿠키로 한다 ([`CurrentUser`]). 다른 사이트의 페이지가 사용자의
//! 쿠키로 접속하는 것(CSWSH)을 막기 위해 `Origin` 헤더가 있으면 `EVO_PUBLIC_URL`의 origin과 같아야 한다.
//!
//! 응답 중 `cancel`을 받거나 연결이 끊기면 파이프라인을 drop 해 Ollama 요청과 대기 중인 TTS를 멈춘다.
//! 끝까지 완료된 대화만 저장한다 (중단된 응답은 저장하지 않음, `/chat`과 같은 규칙).

use std::pin::Pin;
use std::time::Duration;

use axum::extract::State;
use axum::extract::ws::{Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, Stream, StreamExt};
use serde::Deserialize;
use serde_json::json;

use crate::auth::CurrentUser;
use crate::pipeline::{self, PipelineEvent, PipelineOptions};
use crate::server::{AppState, ChatRequest, ChatTurn, save_turn, start_chat};
use crate::tts::Audio;

/// Client가 보내는 메시지 최대 크기. 채팅 2000자(UTF-8 최대 4바이트) + JSON 여유.
const MAX_INCOMING_BYTES: usize = 16 * 1024;
/// 프록시·NAT가 유휴 연결을 끊지 않도록 보내는 ping 간격
const PING_INTERVAL: Duration = Duration::from_secs(25);

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ClientMessage {
    Chat {
        message: String,
        #[serde(default)]
        model: Option<String>,
    },
    Cancel,
}

pub async fn ws_handler(
    State(state): State<AppState>,
    user: CurrentUser,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    if let Some(origin) = headers.get(header::ORIGIN)
        && origin.as_bytes() != state.auth.config.public_origin.as_bytes()
    {
        tracing::warn!(user_id = user.user_id, "WebSocket Origin 불일치로 거절");
        return (StatusCode::FORBIDDEN, "허용되지 않은 Origin").into_response();
    }
    upgrade
        .max_message_size(MAX_INCOMING_BYTES)
        .on_upgrade(move |socket| session(socket, state, user))
}

type EventStream = Pin<Box<dyn Stream<Item = PipelineEvent> + Send>>;

/// 진행 중인 응답 하나
struct Active {
    events: EventStream,
    turn: ChatTurn,
}

/// 연결 하나를 처리한다. 한 번에 응답 하나만 진행한다.
async fn session(socket: WebSocket, state: AppState, user: CurrentUser) {
    let (mut tx, mut rx) = socket.split();
    let mut active: Option<Active> = None;
    let mut ping = tokio::time::interval(PING_INTERVAL);
    ping.tick().await;

    loop {
        let out: Vec<Message> = tokio::select! {
            msg = rx.next() => match msg {
                Some(Ok(Message::Text(text))) => handle_client(&state, user, &text, &mut active).await,
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                // ping/pong은 axum이 처리한다. 바이너리 입력은 쓰지 않는다.
                Some(Ok(_)) => vec![],
            },
            Some(ev) = next_event(&mut active) => {
                let (out, finished) = handle_event(&state, ev, &active.as_ref().expect("이벤트가 왔으므로 진행 중").turn).await;
                if finished {
                    active = None;
                }
                out
            },
            _ = ping.tick() => vec![Message::Ping(Default::default())],
        };
        for m in out {
            if tx.send(m).await.is_err() {
                // 연결이 끊김. 반복문을 나가면 active가 drop 되어 LLM·TTS가 멈춘다.
                return;
            }
        }
    }
}

async fn next_event(active: &mut Option<Active>) -> Option<PipelineEvent> {
    match active {
        Some(a) => a.events.next().await,
        None => std::future::pending().await,
    }
}

fn text(v: serde_json::Value) -> Message {
    Message::Text(Utf8Bytes::from(v.to_string()))
}

fn error(code: &str, message: impl Into<String>) -> Message {
    text(json!({ "type": "error", "code": code, "message": message.into() }))
}

async fn handle_client(
    state: &AppState,
    user: CurrentUser,
    raw: &str,
    active: &mut Option<Active>,
) -> Vec<Message> {
    let Ok(msg) = serde_json::from_str::<ClientMessage>(raw) else {
        return vec![error("bad_request", "알 수 없는 메시지 형식")];
    };
    match msg {
        ClientMessage::Cancel => match active.take() {
            Some(a) => {
                tracing::info!(user_id = a.turn.user_id, "응답 중단 요청");
                drop(a); // LLM·TTS 중단, 사용자 잠금 해제
                vec![text(json!({ "type": "cancelled" }))]
            }
            None => vec![],
        },
        ClientMessage::Chat { message, model } => {
            if active.is_some() {
                return vec![error("busy", "이전 응답이 아직 진행 중")];
            }
            match start_chat(state, user, ChatRequest { message, model }).await {
                Ok((tokens, turn)) => {
                    let opts = PipelineOptions {
                        voice: Some(turn.voice),
                        ..state.pipeline.clone()
                    };
                    let events = pipeline::voice_stream(tokens, state.tts.clone(), opts);
                    *active = Some(Active {
                        events: Box::pin(events),
                        turn,
                    });
                    vec![]
                }
                Err((status, message)) => {
                    let code = match status {
                        StatusCode::CONFLICT => "busy",
                        StatusCode::BAD_REQUEST => "bad_request",
                        StatusCode::FORBIDDEN => "forbidden",
                        StatusCode::SERVICE_UNAVAILABLE => "llm",
                        _ => "internal",
                    };
                    vec![error(code, message)]
                }
            }
        }
    }
}

/// 파이프라인 이벤트를 보낼 메시지로 바꾼다. 두 번째 값은 응답이 끝났는지.
async fn handle_event(
    state: &AppState,
    ev: PipelineEvent,
    turn: &ChatTurn,
) -> (Vec<Message>, bool) {
    match ev {
        PipelineEvent::TextDelta(t) => (vec![text(json!({ "type": "delta", "text": t }))], false),
        PipelineEvent::Audio {
            seq,
            text: sentence,
            audio,
        } => {
            let meta = text(json!({
                "type": "audio",
                "seq": seq,
                "text": sentence,
                "sample_rate": audio.sample_rate,
                "duration_ms": (audio.duration_secs() * 1000.0) as u64,
            }));
            (
                vec![meta, Message::Binary(audio_frame(seq, &audio).into())],
                false,
            )
        }
        PipelineEvent::AudioError { seq, message } => (
            vec![text(
                json!({ "type": "audio_error", "seq": seq, "message": message }),
            )],
            false,
        ),
        PipelineEvent::Error(message) => {
            tracing::warn!(user_id = turn.user_id, error = %message, "음성 채팅 LLM 오류");
            (vec![error("llm", message)], true)
        }
        PipelineEvent::Done {
            text: answer,
            timings,
        } => {
            tracing::info!(user_id = turn.user_id, model = %turn.model, ?timings, "음성 응답 완료");
            save_turn(&*state.store, turn, &answer).await;
            (
                vec![text(json!({
                    "type": "done",
                    "model": turn.model,
                    "timings": timings,
                    "weather_ms": turn.weather_ms,
                    "search_ms": turn.search_ms.get(),
                }))],
                true,
            )
        }
    }
}

/// 바이너리 음성 프레임: `[seq u32 LE][sample_rate u32 LE][i16 LE 샘플...]`
pub fn audio_frame(seq: u32, audio: &Audio) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + audio.samples.len() * 2);
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&audio.sample_rate.to_le_bytes());
    for s in &audio.samples {
        let v = (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}
