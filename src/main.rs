use std::sync::Arc;
use std::time::{Duration, Instant};

use evoiceover::auth::AuthState;
use evoiceover::config::Config;
use evoiceover::db::Db;
use evoiceover::ollama::{OllamaClient, OllamaConfig};
use evoiceover::server::{self, AppState, UserLocks};
use evoiceover::supertonic::{SupertonicConfig, SupertonicTts};
use evoiceover::tts::{TtsEngine, TtsPool, Voice};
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
        let token = db
            .create_session(
                user_id,
                Duration::from_secs(config.session_days * 24 * 3600),
            )
            .await?;
        println!("{}={token}", evoiceover::auth::SESSION_COOKIE);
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
    if config.ollama_warmup {
        spawn_warm_up(llm.clone(), config.ollama_model.clone());
    }

    let tts = load_tts(&config)?;

    let db = Arc::new(Db::open(&config.db_path).await?);
    tracing::info!(path = %config.db_path.display(), "DB 열기 완료");
    spawn_session_cleanup(db.clone());

    let auth_config = config.auth_config();
    match &auth_config.google {
        Some(g) => tracing::info!(redirect_uri = %g.redirect_uri, "Google 로그인 활성"),
        None => tracing::warn!(
            "Google 로그인 비활성: GOOGLE_CLIENT_ID, GOOGLE_CLIENT_SECRET 환경 변수가 없음. 로그인이 필요한 기능은 모두 401"
        ),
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
        default_model: config.ollama_model.as_str().into(),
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
        match llm.warm_up().await {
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
