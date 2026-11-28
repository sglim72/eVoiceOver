//! `/ws` 수동 확인용 명령줄 Client (브라우저 없이 실제 서버를 점검할 때).
//!
//! 사용법:
//!   COOKIE=$(./target/release/evoiceover create-session dev)
//!   cargo run --example ws_client -- ws://127.0.0.1:8080/ws "$COOKIE" "안녕" [중단할_초]
//!   MODEL=gemma4:12b cargo run --example ws_client -- ...   # 모델 지정 (없으면 서버 기본 모델)
//!
//! 받은 메시지 종류와 도착 시각을 출력한다. 마지막 인자를 주면 그 시간 뒤 연결을 끊는다
//! (응답 도중 브라우저를 닫은 경우 Ollama 생성이 멈추는지 확인용).

use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let [_, url, cookie, message, rest @ ..] = args.as_slice() else {
        anyhow::bail!("사용법: ws_client <ws://.../ws> <evo_session=...> <메시지> [중단할_초]");
    };
    let close_after = rest
        .first()
        .map(|s| s.parse::<f64>().map(Duration::from_secs_f64))
        .transpose()?;

    let mut req = url.as_str().into_client_request()?;
    req.headers_mut().insert("cookie", cookie.parse()?);
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await?;

    let start = Instant::now();
    let t = || format!("{:6.2}s", start.elapsed().as_secs_f64());
    let mut req = serde_json::json!({"type": "chat", "message": message});
    if let Ok(model) = std::env::var("MODEL") {
        req["model"] = model.into();
    }
    ws.send(Message::text(req.to_string())).await?;

    let deadline = close_after.map(|d| tokio::time::Instant::now() + d);
    loop {
        let next = match deadline {
            Some(d) => match tokio::time::timeout_at(d, ws.next()).await {
                Ok(m) => m,
                Err(_) => {
                    println!("{} 연결 끊기 (응답 도중)", t());
                    return Ok(());
                }
            },
            None => ws.next().await,
        };
        let Some(msg) = next else { break };
        match msg? {
            Message::Text(s) => {
                let v: serde_json::Value = serde_json::from_str(&s)?;
                match v["type"].as_str().unwrap_or("") {
                    "delta" => {}
                    "audio" => println!("{} audio seq={} {}", t(), v["seq"], v["text"]),
                    "done" => {
                        println!("{} done {}", t(), v["timings"]);
                        break;
                    }
                    _ => {
                        println!("{} {}", t(), v);
                        if v["type"] == "error" {
                            break;
                        }
                    }
                }
            }
            Message::Binary(b) => println!("{} binary {} bytes", t(), b.len()),
            _ => {}
        }
    }
    Ok(())
}
