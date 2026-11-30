#![allow(dead_code)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use evoiceover::auth::{AuthConfig, AuthState, EmailAllowlist, SESSION_COOKIE};
use evoiceover::db::{Db, UserId};
use evoiceover::llm::{ChatMessage, LlmClient, LlmError, TokenStream};
use evoiceover::server::{self, AppState, ChatModel, UserLocks};
use evoiceover::tts::{Audio, TtsEngine, TtsPool, Voice};
use evoiceover::weather::Weather;
use evoiceover::websearch::WebSearch;
use http_body_util::BodyExt;
use tower::ServiceExt;

/// 정해진 토큰을 내보내고, 받은 메시지를 기록하는 가짜 LLM.
#[derive(Default)]
pub struct FakeLlm {
    pub tokens: Vec<&'static str>,
    pub fail_after: Option<usize>,
    pub received: Mutex<Vec<Vec<ChatMessage>>>,
    /// 요청마다 받은 모델 이름
    pub models: Mutex<Vec<String>>,
    /// Ollama 설치 목록 흉내 (None = 확인할 수 없음)
    pub installed: Option<Vec<&'static str>>,
}

impl FakeLlm {
    pub fn new(tokens: Vec<&'static str>) -> Arc<Self> {
        Arc::new(Self {
            tokens,
            fail_after: None,
            received: Mutex::new(vec![]),
            models: Mutex::new(vec![]),
            installed: Some(vec!["m-big", "m-small", "embed-x"]),
        })
    }
}

impl LlmClient for FakeLlm {
    fn chat_stream(&self, model: &str, messages: Vec<ChatMessage>) -> TokenStream {
        self.received.lock().unwrap().push(messages);
        self.models.lock().unwrap().push(model.to_string());
        let mut items: Vec<Result<String, LlmError>> =
            self.tokens.iter().map(|t| Ok(t.to_string())).collect();
        if let Some(n) = self.fail_after {
            items.truncate(n);
            items.push(Err(LlmError::Response("boom".into())));
        }
        Box::pin(futures_util::stream::iter(items))
    }

    fn installed_models(&self) -> futures_util::future::BoxFuture<'static, Option<Vec<String>>> {
        let list = self
            .installed
            .as_ref()
            .map(|l| l.iter().map(|s| s.to_string()).collect());
        Box::pin(async move { list })
    }
}

/// 받은 텍스트와 목소리를 기록하고, 글자 수 × 100 샘플의 무음을 돌려주는 가짜 TTS (화자 10명).
pub struct FakeTts {
    pub received: Arc<Mutex<Vec<String>>>,
    pub voices: Arc<Mutex<Vec<Voice>>>,
}

pub const FAKE_TTS_SAMPLE_RATE: u32 = 16000;

impl TtsEngine for FakeTts {
    fn sample_rate(&self) -> u32 {
        FAKE_TTS_SAMPLE_RATE
    }

    fn synthesize(&self, text: &str) -> anyhow::Result<Audio> {
        self.synthesize_voice(text, Voice::default())
    }

    fn synthesize_voice(&self, text: &str, voice: Voice) -> anyhow::Result<Audio> {
        self.received.lock().unwrap().push(text.to_string());
        self.voices.lock().unwrap().push(voice);
        Ok(Audio {
            samples: vec![0.0; text.chars().count() * 100],
            sample_rate: FAKE_TTS_SAMPLE_RATE,
        })
    }

    fn num_speakers(&self) -> i32 {
        10
    }
}

pub fn fake_tts_pool(size: usize) -> (Arc<TtsPool>, Arc<Mutex<Vec<String>>>) {
    let (pool, received, _) = fake_tts_pool_with_voices(size);
    (pool, received)
}

/// 가짜 TTS 풀 + 받은 텍스트 + 받은 목소리. 기본 목소리는 2번, 속도 1.0.
pub type Recorded<T> = Arc<Mutex<Vec<T>>>;

pub fn fake_tts_pool_with_voices(size: usize) -> (Arc<TtsPool>, Recorded<String>, Recorded<Voice>) {
    let received = Arc::new(Mutex::new(vec![]));
    let voices = Arc::new(Mutex::new(vec![]));
    let engines = (0..size)
        .map(|_| {
            Box::new(FakeTts {
                received: received.clone(),
                voices: voices.clone(),
            }) as Box<dyn TtsEngine>
        })
        .collect();
    let pool = TtsPool::new(engines).unwrap().with_default_voice(Voice {
        speaker_id: 2,
        speed: 1.0,
    });
    (Arc::new(pool), received, voices)
}

/// Google 로그인 미설정 상태의 인증 설정
pub fn auth_config() -> AuthConfig {
    AuthConfig {
        google: None,
        cookie_secure: false,
        session_ttl: Duration::from_secs(3600),
        post_login_redirect: "/".into(),
        public_origin: "http://localhost:8080".into(),
        allowed_emails: None,
        admin_emails: None,
    }
}

pub fn build_state(llm: Arc<dyn LlmClient>, db: Arc<Db>, auth: AuthConfig) -> AppState {
    AppState {
        llm,
        tts: fake_tts_pool(2).0,
        pipeline: Default::default(),
        store: db.clone(),
        db,
        auth: Arc::new(AuthState::new(auth).unwrap()),
        user_locks: Arc::new(UserLocks::default()),
        system_prompt: "SYS".into(),
        history_limit: 20,
        chat_model: Arc::new(ChatModel::new("m-small")),
        weather: Arc::new(Weather::disabled()),
        web_search: Arc::new(WebSearch::disabled()),
    }
}

/// 메모리 DB + 가짜 LLM·TTS + 로그인된 사용자 1명
/// 테스트 앱의 기본 시스템 프롬프트 ("SYS" + 현재 시각 안내)
pub fn base_system() -> String {
    format!("SYS\n\n{}", evoiceover::server::TIME_NOTE)
}

/// LLM에 간 사용자 메시지에서 서버가 붙인 현재 시각 줄을 떼고 원문만
pub fn strip_time(content: &str) -> &str {
    assert!(content.starts_with("[현재 시각: "), "{content}");
    content.split_once('\n').unwrap().1
}

pub struct TestApp {
    pub state: AppState,
    pub user_id: UserId,
    pub cookie: String,
}

impl TestApp {
    pub async fn new(llm: Arc<dyn LlmClient>) -> Self {
        let db = Arc::new(Db::open_in_memory().await.unwrap());
        Self::with_db(llm, db, "test-sub").await
    }

    /// 주어진 DB에 `google_sub` 사용자로 로그인한 상태를 만든다 (일반 사용자).
    pub async fn with_db(llm: Arc<dyn LlmClient>, db: Arc<Db>, google_sub: &str) -> Self {
        Self::login(build_state(llm, db, auth_config()), google_sub, false).await
    }

    /// 관리자(`EVO_ADMIN_EMAILS` 설정됨)로 로그인한 상태. 같은 state로 일반 사용자도 만들 수 있다 (`user_of`).
    pub async fn admin(llm: Arc<dyn LlmClient>) -> Self {
        let db = Arc::new(Db::open_in_memory().await.unwrap());
        let mut auth = auth_config();
        auth.admin_emails = EmailAllowlist::parse("admin@example.com");
        Self::login(build_state(llm, db, auth), "admin-sub", true).await
    }

    /// 같은 서버(state)에 다른 사용자로 로그인한 상태
    pub async fn user_of(&self, google_sub: &str) -> Self {
        Self::login(self.state.clone(), google_sub, false).await
    }

    async fn login(state: AppState, google_sub: &str, is_admin: bool) -> Self {
        let db = state.db.clone();
        let user_id = db.upsert_user(google_sub).await.unwrap();
        let token = db
            .create_session_as(user_id, Duration::from_secs(3600), is_admin)
            .await
            .unwrap();
        Self {
            state,
            user_id,
            cookie: format!("{SESSION_COOKIE}={token}"),
        }
    }

    pub fn post(&self, uri: &str, json: serde_json::Value) -> Request<Body> {
        Request::post(uri)
            .header("content-type", "application/json")
            .header("cookie", &self.cookie)
            .body(Body::from(json.to_string()))
            .unwrap()
    }

    pub fn get(&self, uri: &str) -> Request<Body> {
        Request::get(uri)
            .header("cookie", &self.cookie)
            .body(Body::empty())
            .unwrap()
    }

    pub async fn send(&self, req: Request<Body>) -> (u16, String) {
        request(self.state.clone(), req).await
    }
}

pub async fn request_raw(state: AppState, req: Request<Body>) -> (u16, String, Vec<u8>) {
    let res = server::router(state).oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let content_type = res
        .headers()
        .get("content-type")
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    (status, content_type, body.to_vec())
}

pub async fn request(state: AppState, req: Request<Body>) -> (u16, String) {
    let (status, _, body) = request_raw(state, req).await;
    (status, String::from_utf8_lossy(&body).into_owned())
}

/// 쿠키 없는 JSON POST
pub fn post_json(uri: &str, json: serde_json::Value) -> Request<Body> {
    Request::post(uri)
        .header("content-type", "application/json")
        .body(Body::from(json.to_string()))
        .unwrap()
}
