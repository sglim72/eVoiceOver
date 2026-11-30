use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use evoiceover::auth::AuthState;
use evoiceover::config::Config;
use evoiceover::db::Db;
use evoiceover::ollama::{OllamaClient, OllamaConfig};
use evoiceover::server::{self, AppState, UserLocks};
use evoiceover::supertonic::{SupertonicConfig, SupertonicTts};
use evoiceover::tts::{TtsEngine, TtsPool, Voice};
use evoiceover::weather::Weather;
use evoiceover::websearch::WebSearch;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();

    let config = Config::from_env()?;

    // 관리자·개발용: Google 로그인 없이 로컬 사용자 세션을 만든다 (측정 스크립트, 수동 테스트).
    // DB 파일에 직접 접근하므로 서버 PC의 관리자만 쓸 수 있다.
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("create-session") {
        let name = args
            .get(2)
            .ok_or_else(|| anyhow::anyhow!("사용법: evoiceover create-session <이름>"))?;
        let db = Db::open(&config.db_path).await?;
        let user_id = db.upsert_user(&format!("local:{name}")).await?;
        // 측정 스크립트가 질문마다 모델을 고를 수 있도록(`model` 필드는 관리자 세션만) 관리자 세션으로 만든다.
        // 관리 화면(/admin)은 EVO_ADMIN_EMAILS도 설정되어 있어야 열린다.
        let token = db
            .create_session_as(
                user_id,
                Duration::from_secs(config.session_days * 24 * 3600),
                true,
            )
            .await?;
        println!("{}={token}", evoiceover::auth::SESSION_COOKIE);
        return Ok(());
    }
    // 관리자용: 모든 로그인 세션을 지운다. 허용 목록(EVO_ALLOWED_EMAILS)을 줄인 뒤, 이미 로그인한
    // 사람을 다시 확인하게 할 때 쓴다 (모두 다시 로그인해야 함). 서버를 끄지 않아도 된다.
    if args.get(1).map(String::as_str) == Some("revoke-sessions") {
        let db = Db::open(&config.db_path).await?;
        let n = db.delete_all_sessions().await?;
        println!("로그인 세션 {n}개 삭제");
        return Ok(());
    }

    tracing::info!(?config, "설정 로드");

    let llm = OllamaClient::new(OllamaConfig {
        base_url: config.ollama_url.clone(),
        model: config.ollama_model.clone(),
        num_ctx: config.ollama_num_ctx,
        idle_timeout: Duration::from_secs(config.ollama_idle_timeout_secs),
        keep_alive: config.ollama_keep_alive.clone(),
    })?;

    let db = Arc::new(Db::open(&config.db_path).await?);
    tracing::info!(path = %config.db_path.display(), "DB 열기 완료");
    spawn_session_cleanup(db.clone());

    // 답변 모델: 관리자가 /admin에서 정한 값이 있으면 그것, 없으면 OLLAMA_MODEL
    let chat_model = Arc::new(server::ChatModel::new(&config.ollama_model));
    if let Some(m) = db.app_setting(server::CHAT_MODEL_KEY).await? {
        tracing::info!(model = %m, "관리자가 정한 답변 모델 사용");
        chat_model.set(&m);
    }
    if config.ollama_warmup {
        spawn_warm_up(llm.clone(), chat_model.get().to_string());
    }

    let tts = load_tts(&config)?;

    // 날씨: 서비스 키가 있을 때만. 기본 지역은 관리자가 /admin에서 정한 값.
    let weather = match &config.kma_service_key {
        Some(key) => {
            let client = evoiceover::weather::kma::KmaClient::new(key, &config.kma_base_url)?;
            Weather::new(Some(Arc::new(client)))
        }
        None => {
            tracing::info!("KMA_SERVICE_KEY 없음: 날씨 기능 꺼짐");
            Weather::disabled()
        }
    };
    if let Some(r) = db.app_setting(evoiceover::weather::REGION_KEY).await?
        && !weather.set_default_region(&r)
    {
        tracing::warn!(region = %r, "저장된 날씨 기본 지역이 지역표에 없음, 서울 사용");
    }
    if weather.enabled() {
        tracing::info!(
            region = weather.default_region().name,
            "날씨 기능 활성 (기상청)"
        );
    }

    let web_search = build_web_search(&config)?;

    let auth_config = config.auth_config();
    match &auth_config.google {
        Some(g) => tracing::info!(redirect_uri = %g.redirect_uri, "Google 로그인 활성"),
        None => tracing::warn!(
            "Google 로그인 비활성: GOOGLE_CLIENT_ID, GOOGLE_CLIENT_SECRET 환경 변수가 없음. 로그인이 필요한 기능은 모두 401"
        ),
    }
    if let Some(a) = &auth_config.allowed_emails {
        tracing::info!(entries = a.len(), "로그인 허용 목록 사용");
    }
    match &auth_config.admin_emails {
        Some(a) => tracing::info!(
            entries = a.len(),
            "관리자 설정: 허용 목록 밖의 사람은 사용 신청(/apply), 관리자는 /admin에서 승인"
        ),
        None if auth_config.allowed_emails.is_some() => {
            tracing::info!("EVO_ADMIN_EMAILS 없음: 사용 신청 기능 꺼짐 (허용 목록 밖의 계정은 403)")
        }
        None if config.public_url.starts_with("https://") => tracing::warn!(
            "EVO_ALLOWED_EMAILS 없음: Google 계정이 있는 누구나 로그인할 수 있음 (외부 공개 시 설정 권장)"
        ),
        None => {}
    }

    let state = AppState {
        llm: Arc::new(llm),
        tts: Arc::new(tts),
        pipeline: config.pipeline_options(),
        store: db.clone(),
        db,
        auth: Arc::new(AuthState::new(auth_config)?),
        user_locks: Arc::new(UserLocks::default()),
        system_prompt: config.system_prompt.as_str().into(),
        history_limit: config.history_max_messages,
        chat_model,
        weather: Arc::new(weather),
        web_search: Arc::new(web_search),
    };

    let listener = tokio::net::TcpListener::bind(config.bind).await?;
    tracing::info!("listening on http://{}", listener.local_addr()?);

    axum::serve(listener, server::router(state))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

/// 모델을 백그라운드에서 미리 적재한다. 실패해도 서버는 계속 뜨고, 첫 요청 때 적재된다.
fn spawn_warm_up(llm: OllamaClient, model: String) {
    tokio::spawn(async move {
        let started = Instant::now();
        match llm.warm_up_model(&model).await {
            Ok(()) => tracing::info!(
                %model,
                elapsed_ms = started.elapsed().as_millis() as u64,
                "LLM 모델 예열 완료"
            ),
            Err(e) => tracing::warn!(%model, error = %e, "LLM 모델 예열 실패 (첫 요청 때 적재됨)"),
        }
    });
}

/// 만료된 로그인 세션을 1시간마다 지운다.
fn spawn_session_cleanup(db: Arc<Db>) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(3600));
        loop {
            tick.tick().await;
            match db.delete_expired_sessions().await {
                Ok(0) => {}
                Ok(n) => tracing::info!(deleted = n, "만료 세션 정리"),
                Err(e) => tracing::warn!(error = %e, "만료 세션 정리 실패"),
            }
        }
    });
}

/// TTS 인스턴스를 풀 크기만큼 미리 적재한다 (인스턴스당 약 0.4초, 메모리 약 230 MB).
fn load_tts(config: &Config) -> anyhow::Result<TtsPool> {
    let cfg = SupertonicConfig {
        model_dir: config.tts_model_dir.clone(),
        speaker_id: config.tts_speaker_id,
        speed: config.tts_speed,
        num_steps: config.tts_num_steps,
        num_threads: config.tts_threads,
    };
    let started = Instant::now();
    let engines = (0..config.tts_pool_size.max(1))
        .map(|_| SupertonicTts::new(&cfg).map(|e| Box::new(e) as Box<dyn TtsEngine>))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let pool = TtsPool::new(engines)?.with_default_voice(Voice {
        speaker_id: config.tts_speaker_id,
        speed: config.tts_speed,
    });
    tracing::info!(
        instances = config.tts_pool_size.max(1),
        sample_rate = pool.sample_rate(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "TTS 적재 완료"
    );
    Ok(pool)
}

/// 내부망 AI 웹 검색기 클라이언트. `EAIWS_URL`이 없으면 꺼진다.
/// 주소를 정했는데 토큰·인증서 파일을 못 읽으면 기동을 멈춘다 (조용히 꺼지지 않게).
fn build_web_search(config: &Config) -> anyhow::Result<WebSearch> {
    use eaiwebsearch_client::{ClientConfig, SearchClient};
    use evoiceover::websearch::EaiwsBackend;

    let Some(url) = &config.eaiws_url else {
        tracing::info!("EAIWS_URL 없음: 웹 검색 꺼짐");
        return Ok(WebSearch::disabled());
    };
    let token_file = config
        .eaiws_token_file
        .as_ref()
        .context("EAIWS_URL을 쓰려면 EAIWS_TOKEN_FILE이 필요함")?;
    // 파일 내용(토큰)은 오류 메시지에도 넣지 않는다
    let token = std::fs::read_to_string(token_file)
        .with_context(|| format!("검색기 토큰 파일을 읽을 수 없음: {}", token_file.display()))?;
    let mut client_config = ClientConfig::new(url.clone(), token.trim());
    client_config.timeout = Duration::from_secs(config.eaiws_timeout_secs);
    match &config.eaiws_ca_file {
        Some(p) => {
            client_config.ca_pem = Some(
                std::fs::read(p)
                    .with_context(|| format!("검색기 CA 파일을 읽을 수 없음: {}", p.display()))?,
            )
        }
        None => tracing::warn!("EAIWS_CA_FILE 없음: 검색기 인증서를 시스템 CA로 확인함"),
    }
    if let Some(p) = &config.eaiws_client_pem_file {
        client_config.client_identity_pem = Some(std::fs::read(p).with_context(|| {
            format!("검색기 클라이언트 인증서를 읽을 수 없음: {}", p.display())
        })?);
    }
    let client = SearchClient::new(client_config).context("검색기 클라이언트 설정 오류")?;
    tracing::info!(url = %url, "웹 검색 활성 (내부망 검색기, 명시 요청 시에만)");
    Ok(WebSearch::new(Some(Arc::new(EaiwsBackend(client)))))
}
