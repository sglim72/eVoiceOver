//! LLM 추상화. 현재 구현체는 로컬 Ollama([`crate::ollama`]) 하나다.
//! 외부 클라우드 LLM 구현체는 추가하지 않는다 (로컬 전용 원칙).

use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: Role,
    pub content: String,
}

impl ChatMessage {
    pub fn new(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LlmError {
    #[error("LLM 서버에 연결할 수 없음: {0}")]
    Connect(String),
    #[error("LLM 서버 오류 (HTTP {status}): {message}")]
    Http { status: u16, message: String },
    #[error("LLM 응답 오류: {0}")]
    Response(String),
    #[error("LLM 응답 대기 시간 초과")]
    Timeout,
}

/// 응답 텍스트 조각(토큰 단위)을 순서대로 내보내는 스트림.
/// 스트림을 drop 하면 LLM 요청도 중단된다.
pub type TokenStream = BoxStream<'static, Result<String, LlmError>>;

pub trait LlmClient: Send + Sync {
    /// `model` 모델로 응답을 스트리밍한다. 모델이 허용 목록에 있는지는 호출하는 쪽에서 확인한다.
    fn chat_stream(&self, model: &str, messages: Vec<ChatMessage>) -> TokenStream;

    /// 설치된 모델 이름 목록. 알 수 없으면 None (화면에 설치 여부를 표시하는 용도).
    fn installed_models(&self) -> BoxFuture<'static, Option<Vec<String>>> {
        Box::pin(async { None })
    }

    /// 모델을 미리 적재한다 (관리자가 모델을 바꿨을 때, 서버 시작 시). 기본은 아무것도 안 함.
    fn warm_up(&self, _model: &str) -> BoxFuture<'static, Result<(), LlmError>> {
        Box::pin(async { Ok(()) })
    }
}
