//! 실행 설정. 모든 값은 환경 변수로 덮어쓸 수 있다.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use anyhow::Context;

use crate::auth::{AuthConfig, GoogleConfig, Secret};
use crate::pipeline::PipelineOptions;

/// 음성 출력에 맞춘 기본 시스템 프롬프트.
///
/// - 영어 단어는 LLM이 한글로 풀어 쓰게 한다 (3단계 실측에서 잘 동작함).
/// - 숫자는 LLM이 한글로 바꾸면 모델마다 틀리므로 아라비아 숫자로 받아 4단계 전처리에서 규칙으로 읽는다.
pub const DEFAULT_SYSTEM_PROMPT: &str = "너는 한국어로 대답하는 음성 상담 도우미다. \
답변은 그대로 소리 내어 읽힌다. 마크다운, 표, 목록 기호, 코드 블록, 이모지를 쓰지 말고 \
줄바꿈 없이 자연스러운 구어체 문장으로 짧고 명확하게 답하라. 모든 문장은 마침표나 물음표로 끝내라. \
영어 단어와 약어는 한글 발음으로 풀어 쓰고, 숫자는 아라비아 숫자 그대로 써라. \
주문, 배송, 계정 상태처럼 확인할 수 없는 정보는 지어내지 말고 모른다고 말하라.";

#[derive(Debug, Clone)]
pub struct Config {
    /// HTTP/WebSocket 서버 바인드 주소 (`EVO_BIND`)
    pub bind: SocketAddr,
    /// 로컬 Ollama API 기본 URL (`OLLAMA_URL`)
    pub ollama_url: String,
    /// 기본 모델 (`OLLAMA_MODEL`). 사용자가 고르지 않으면 이 모델을 쓰고, 서버 시작 시 예열한다.
    /// 사용자는 Ollama에 설치된 다른 모델도 고를 수 있다 (`/select-model`).
    pub ollama_model: String,
    /// 요청당 맥락 길이 (`OLLAMA_NUM_CTX`). VRAM 사용량에 직접 영향.
    pub ollama_num_ctx: u32,
    /// 응답 조각 대기 최대 초 (`OLLAMA_IDLE_TIMEOUT_SECS`). 모델 로딩 시간 포함.
    pub ollama_idle_timeout_secs: u64,
    /// 마지막 요청 뒤 모델을 VRAM에 유지할 시간 (`OLLAMA_KEEP_ALIVE`, Ollama 형식: `1h`, `30m`, `-1`=계속)
    pub ollama_keep_alive: String,
    /// 서버 시작 시 모델을 미리 적재할지 (`OLLAMA_WARMUP`, 기본 true)
    pub ollama_warmup: bool,
    /// 시스템 프롬프트 (`EVO_SYSTEM_PROMPT`)
    pub system_prompt: String,
    /// LLM에 보낼 최근 대화 메시지 수 (`EVO_HISTORY_MAX_MESSAGES`). 저장은 전부 한다.
    pub history_max_messages: usize,
    /// SQLite DB 파일 경로 (`EVO_DB_PATH`)
    pub db_path: PathBuf,
    /// 서버의 외부 접속 주소 (`EVO_PUBLIC_URL`). Google 리디렉션 URI = `{public_url}/auth/google/callback`
    pub public_url: String,
    /// Google OAuth 클라이언트 ID (`GOOGLE_CLIENT_ID`). 없으면 로그인 비활성.
    pub google_client_id: Option<String>,
    /// Google OAuth 클라이언트 시크릿 (`GOOGLE_CLIENT_SECRET`). 로그에 남지 않는다.
    pub google_client_secret: Option<Secret>,
    /// 로그인 유지 기간 일수 (`EVO_SESSION_DAYS`)
    pub session_days: u64,
    /// 로그인 후 이동할 경로 (`EVO_POST_LOGIN_REDIRECT`)
    pub post_login_redirect: String,
    /// Supertonic 3 모델 디렉터리 (`TTS_MODEL_DIR`)
    pub tts_model_dir: PathBuf,
    /// Supertonic 화자 번호 0~9 (`TTS_SPEAKER_ID`)
    pub tts_speaker_id: i32,
    /// 말하기 속도, 1.0 기본 (`TTS_SPEED`)
    pub tts_speed: f32,
    /// 생성 반복 횟수, 품질↔속도 (`TTS_NUM_STEPS`)
    pub tts_num_steps: i32,
    /// TTS 인스턴스 수 = 동시 생성 가능 수 (`TTS_POOL_SIZE`). 인스턴스당 메모리 약 230 MB.
    pub tts_pool_size: usize,
    /// 인스턴스당 CPU 스레드 수 (`TTS_THREADS`)
    pub tts_threads: i32,
    /// 응답 하나가 동시에 쓰는 TTS 인스턴스 수 (`EVO_TTS_MAX_INFLIGHT`)
    pub tts_max_inflight: usize,
    /// 첫 조각을 쉼표에서 끊는 최소 글자 수, 0 = 사용 안 함 (`EVO_FIRST_SPLIT_MIN_CHARS`)
    pub first_split_min_chars: usize,
    /// 문장 최대 글자 수 (`EVO_MAX_SENTENCE_CHARS`)
    pub max_sentence_chars: usize,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        Ok(Self {
            bind: parse_env("EVO_BIND", "127.0.0.1:8080")?,
            ollama_url: env_or("OLLAMA_URL", "http://localhost:11434"),
            ollama_model: env_or("OLLAMA_MODEL", "gemma4:e4b"),
            ollama_num_ctx: parse_env("OLLAMA_NUM_CTX", "4096")?,
            ollama_idle_timeout_secs: parse_env("OLLAMA_IDLE_TIMEOUT_SECS", "120")?,
            ollama_keep_alive: env_or("OLLAMA_KEEP_ALIVE", "1h"),
            ollama_warmup: parse_env("OLLAMA_WARMUP", "true")?,
            system_prompt: env_or("EVO_SYSTEM_PROMPT", DEFAULT_SYSTEM_PROMPT),
            history_max_messages: parse_env("EVO_HISTORY_MAX_MESSAGES", "20")?,
            db_path: env_or("EVO_DB_PATH", "data/evoiceover.db").into(),
            public_url: env_or("EVO_PUBLIC_URL", "http://localhost:8080")
                .trim_end_matches('/')
                .to_string(),
            google_client_id: non_empty_env("GOOGLE_CLIENT_ID"),
            google_client_secret: non_empty_env("GOOGLE_CLIENT_SECRET").map(Secret),
            session_days: parse_env("EVO_SESSION_DAYS", "30")?,
            post_login_redirect: env_or("EVO_POST_LOGIN_REDIRECT", "/"),
            tts_model_dir: env_or("TTS_MODEL_DIR", "models/supertonic-3").into(),
            tts_speaker_id: parse_env("TTS_SPEAKER_ID", "0")?,
            tts_speed: parse_env("TTS_SPEED", "1.0")?,
            tts_num_steps: parse_env("TTS_NUM_STEPS", "5")?,
            tts_pool_size: parse_env("TTS_POOL_SIZE", "5")?,
            tts_threads: parse_env("TTS_THREADS", "2")?,
            tts_max_inflight: parse_env("EVO_TTS_MAX_INFLIGHT", "2")?,
            first_split_min_chars: parse_env("EVO_FIRST_SPLIT_MIN_CHARS", "0")?,
            max_sentence_chars: parse_env("EVO_MAX_SENTENCE_CHARS", "200")?,
        })
    }

    pub fn pipeline_options(&self) -> PipelineOptions {
        PipelineOptions {
            max_inflight_tts: self.tts_max_inflight,
            first_split_min_chars: (self.first_split_min_chars > 0)
                .then_some(self.first_split_min_chars),
            max_sentence_chars: self.max_sentence_chars,
            voice: None,
        }
    }

    /// Google 로그인 설정. 클라이언트 ID·시크릿 중 하나라도 없으면 None (로그인 비활성).
    pub fn auth_config(&self) -> AuthConfig {
        let google = match (&self.google_client_id, &self.google_client_secret) {
            (Some(id), Some(secret)) => Some(GoogleConfig {
                client_id: id.clone(),
                client_secret: secret.clone(),
                redirect_uri: format!("{}/auth/google/callback", self.public_url),
                auth_url: GoogleConfig::AUTH_URL.into(),
                token_url: GoogleConfig::TOKEN_URL.into(),
            }),
            _ => None,
        };
        AuthConfig {
            google,
            cookie_secure: self.public_url.starts_with("https://"),
            session_ttl: Duration::from_secs(self.session_days * 24 * 3600),
            post_login_redirect: self.post_login_redirect.clone(),
            public_origin: origin_of(&self.public_url),
        }
    }
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

fn non_empty_env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

fn parse_env<T: FromStr>(key: &str, default: &str) -> anyhow::Result<T>
where
    T::Err: std::error::Error + Send + Sync + 'static,
{
    env_or(key, default)
        .parse()
        .with_context(|| format!("{key} 형식 오류"))
}

/// URL에서 origin(scheme://host[:port])만 남긴다. 경로가 없으면 그대로.
fn origin_of(url: &str) -> String {
    match url.find("://") {
        Some(i) => match url[i + 3..].find('/') {
            Some(j) => url[..i + 3 + j].to_string(),
            None => url.to_string(),
        },
        None => url.to_string(),
    }
}

#[cfg(test)]
mod origin_tests {
    use super::origin_of;

    #[test]
    fn origin_strips_path() {
        assert_eq!(origin_of("http://localhost:8080"), "http://localhost:8080");
        assert_eq!(
            origin_of("https://evo.example.com/app"),
            "https://evo.example.com"
        );
    }
}
