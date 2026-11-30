//! 로컬 Ollama `/api/chat` 스트리밍 클라이언트.
//!
//! 응답은 NDJSON(줄마다 JSON 하나)으로 온다:
//! `{"message":{"role":"assistant","content":"..."},"done":false}` … `{"done":true,...}`
//! 오류는 `{"error":"..."}` 형태로 오며, 스트림 도중에 올 수도 있다.

use std::time::Duration;

use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::json;

use crate::llm::{ChatMessage, LlmClient, LlmError, TokenStream};

#[derive(Debug, Clone)]
pub struct OllamaConfig {
    pub base_url: String,
    /// 기본 모델 (서버 시작 시 예열 대상)
    pub model: String,
    pub num_ctx: u32,
    /// 다음 응답 조각을 기다리는 최대 시간 (모델 로딩 시간 포함)
    pub idle_timeout: Duration,
    /// 마지막 요청 뒤 모델을 VRAM에 유지할 시간. Ollama 형식 그대로 전달한다
    /// (예: `"1h"`, `"30m"`, `"-1"` = 계속 유지, `"0"` = 즉시 내림).
    pub keep_alive: String,
}

#[derive(Clone)]
pub struct OllamaClient {
    http: reqwest::Client,
    cfg: OllamaConfig,
}

impl OllamaClient {
    pub fn new(cfg: OllamaConfig) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .build()?;
        Ok(Self { http, cfg })
    }

    /// 모델을 미리 VRAM에 올린다 (콜드 스타트로 첫 음성이 늦어지는 것을 막기 위함).
    ///
    /// 빈 `messages`로 요청하면 Ollama는 생성 없이 모델만 적재한다.
    /// `num_ctx`가 실제 요청과 다르면 Ollama가 모델을 다시 적재하므로 같은 값을 보낸다.
    pub async fn warm_up(&self) -> Result<(), LlmError> {
        self.warm_up_model(&self.cfg.model).await
    }

    /// `model`을 미리 적재한다.
    pub async fn warm_up_model(&self, model: &str) -> Result<(), LlmError> {
        let url = format!("{}/api/chat", self.cfg.base_url.trim_end_matches('/'));
        let res = self
            .http
            .post(&url)
            .json(&self.request_body(model, &[], false))
            .timeout(self.cfg.idle_timeout)
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    LlmError::Timeout
                } else {
                    LlmError::Connect(e.to_string())
                }
            })?;
        let status = res.status();
        let text = res
            .text()
            .await
            .map_err(|e| LlmError::Response(e.to_string()))?;
        if !status.is_success() {
            return Err(LlmError::Http {
                status: status.as_u16(),
                message: error_message(&text),
            });
        }
        Ok(())
    }

    fn request_body(
        &self,
        model: &str,
        messages: &[ChatMessage],
        stream: bool,
    ) -> serde_json::Value {
        json!({
            "model": model,
            "messages": messages,
            "stream": stream,
            // thinking 모델(qwen3.5 등)이 생각 텍스트를 먼저 생성하면 첫 음성이 늦어지므로 끈다.
            // thinking 미지원 모델에 보내도 무시된다.
            "think": false,
            "keep_alive": self.cfg.keep_alive,
            "options": { "num_ctx": self.cfg.num_ctx },
        })
    }
}

impl LlmClient for OllamaClient {
    fn installed_models(&self) -> futures_util::future::BoxFuture<'static, Option<Vec<String>>> {
        #[derive(Deserialize)]
        struct Tags {
            models: Vec<Tag>,
        }
        #[derive(Deserialize)]
        struct Tag {
            name: String,
        }
        let http = self.http.clone();
        let url = format!("{}/api/tags", self.cfg.base_url.trim_end_matches('/'));
        Box::pin(async move {
            let res = http
                .get(&url)
                .timeout(Duration::from_secs(3))
                .send()
                .await
                .ok()?;
            let tags: Tags = res.error_for_status().ok()?.json().await.ok()?;
            Some(tags.models.into_iter().map(|t| t.name).collect())
        })
    }

    fn warm_up(
        &self,
        model: &str,
    ) -> futures_util::future::BoxFuture<'static, Result<(), LlmError>> {
        let me = self.clone();
        let model = model.to_string();
        Box::pin(async move { me.warm_up_model(&model).await })
    }

    fn chat_stream(&self, model: &str, messages: Vec<ChatMessage>) -> TokenStream {
        let http = self.http.clone();
        let cfg = self.cfg.clone();
        let body = self.request_body(model, &messages, true);
        Box::pin(async_stream::try_stream! {
            let url = format!("{}/api/chat", cfg.base_url.trim_end_matches('/'));

            let res = http.post(&url).json(&body).send().await
                .map_err(|e| LlmError::Connect(e.to_string()))?;
            let status = res.status();
            if !status.is_success() {
                let text = res.text().await.unwrap_or_default();
                Err(LlmError::Http { status: status.as_u16(), message: error_message(&text) })?;
                return;
            }

            let mut bytes = res.bytes_stream();
            let mut buf: Vec<u8> = Vec::new();
            loop {
                let next = tokio::time::timeout(cfg.idle_timeout, bytes.next()).await
                    .map_err(|_| LlmError::Timeout)?;
                let Some(chunk) = next else { break };
                let chunk = chunk.map_err(|e| LlmError::Response(e.to_string()))?;
                buf.extend_from_slice(&chunk);

                while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                    let line: Vec<u8> = buf.drain(..=pos).collect();
                    match parse_line(&line)? {
                        Line::Token(t) => yield t,
                        Line::Done => return,
                        Line::Skip => {}
                    }
                }
            }
            // 마지막 줄에 개행이 없는 경우
            if let Line::Token(t) = parse_line(&buf)? {
                yield t;
            }
        })
    }
}

#[derive(Debug, PartialEq)]
enum Line {
    Token(String),
    Done,
    Skip,
}

#[derive(Deserialize)]
struct ChunkMessage {
    #[serde(default)]
    content: String,
}

#[derive(Deserialize)]
struct Chunk {
    message: Option<ChunkMessage>,
    #[serde(default)]
    done: bool,
    error: Option<String>,
}

fn parse_line(line: &[u8]) -> Result<Line, LlmError> {
    let line = line.trim_ascii();
    if line.is_empty() {
        return Ok(Line::Skip);
    }
    let chunk: Chunk = serde_json::from_slice(line)
        .map_err(|e| LlmError::Response(format!("NDJSON 파싱 실패: {e}")))?;
    if let Some(err) = chunk.error {
        return Err(LlmError::Response(err));
    }
    let content = chunk.message.map(|m| m.content).unwrap_or_default();
    if !content.is_empty() {
        // done=true 줄에 content가 함께 오는 경우는 없지만, 오더라도 버리지 않는다.
        return Ok(Line::Token(content));
    }
    Ok(if chunk.done { Line::Done } else { Line::Skip })
}

fn error_message(body: &str) -> String {
    #[derive(Deserialize)]
    struct E {
        error: String,
    }
    serde_json::from_str::<E>(body)
        .map(|e| e.error)
        .unwrap_or_else(|_| body.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_token_line() {
        let l = r#"{"message":{"role":"assistant","content":"안녕"},"done":false}"#;
        assert_eq!(
            parse_line(l.as_bytes()).unwrap(),
            Line::Token("안녕".into())
        );
    }

    #[test]
    fn parses_done_line() {
        let l = br#"{"message":{"role":"assistant","content":""},"done":true,"eval_count":2}"#;
        assert_eq!(parse_line(l).unwrap(), Line::Done);
    }

    #[test]
    fn skips_thinking_and_blank_lines() {
        let l = br#"{"message":{"role":"assistant","content":"","thinking":"..."},"done":false}"#;
        assert_eq!(parse_line(l).unwrap(), Line::Skip);
        assert_eq!(parse_line(b"  \n").unwrap(), Line::Skip);
    }

    #[test]
    fn error_line_is_error() {
        assert!(matches!(
            parse_line(br#"{"error":"boom"}"#),
            Err(LlmError::Response(m)) if m == "boom"
        ));
    }

    #[test]
    fn extracts_error_message_from_body() {
        assert_eq!(
            error_message(r#"{"error":"model 'x' not found"}"#),
            "model 'x' not found"
        );
        assert_eq!(error_message("plain"), "plain");
    }
}
