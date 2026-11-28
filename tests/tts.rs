mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{FAKE_TTS_SAMPLE_RATE, FakeLlm, TestApp, fake_tts_pool, request_raw};
use evoiceover::tts::{Audio, Priority, TtsEngine, TtsPool};
use serde_json::json;

#[tokio::test]
async fn tts_endpoint_normalizes_then_returns_wav() {
    let (pool, received) = fake_tts_pool(1);
    let mut app = TestApp::new(FakeLlm::new(vec![])).await;
    app.state.tts = pool;
    let (status, content_type, body) = request_raw(
        app.state.clone(),
        app.post("/tts", json!({"text": "API 3개"})),
    )
    .await;

    assert_eq!(status, 200);
    assert_eq!(content_type, "audio/wav");
    assert_eq!(&body[0..4], b"RIFF");
    let normalized = "에이피아이 세개";
    assert_eq!(*received.lock().unwrap(), vec![normalized.to_string()]);
    // 16-bit 샘플 = 2바이트
    assert_eq!(body.len(), 44 + normalized.chars().count() * 100 * 2);
    assert_eq!(
        u32::from_le_bytes(body[24..28].try_into().unwrap()),
        FAKE_TTS_SAMPLE_RATE
    );
}

#[tokio::test]
async fn tts_rejects_empty_and_too_long_text() {
    let app = TestApp::new(FakeLlm::new(vec![])).await;
    let (s1, _) = app.send(app.post("/tts", json!({"text": " "}))).await;
    assert_eq!(s1, 400);
    let long = "가".repeat(1001);
    let (s2, _) = app.send(app.post("/tts", json!({"text": long}))).await;
    assert_eq!(s2, 400);
}

#[tokio::test]
async fn normalize_endpoint_returns_text() {
    let app = TestApp::new(FakeLlm::new(vec![])).await;
    let (status, body) = app
        .send(app.post("/tts/normalize", json!({"text": "15,000원"})))
        .await;
    assert_eq!(status, 200);
    assert_eq!(body, r#"{"text":"만오천원"}"#);
}

/// 한 번에 0.2초 걸리는 엔진
struct SlowTts;
impl TtsEngine for SlowTts {
    fn sample_rate(&self) -> u32 {
        16000
    }
    fn synthesize(&self, _: &str) -> anyhow::Result<Audio> {
        std::thread::sleep(Duration::from_millis(200));
        Ok(Audio {
            samples: vec![0.0; 10],
            sample_rate: 16000,
        })
    }
}

fn slow_pool(n: usize) -> Arc<TtsPool> {
    Arc::new(
        TtsPool::new(
            (0..n)
                .map(|_| Box::new(SlowTts) as Box<dyn TtsEngine>)
                .collect(),
        )
        .unwrap(),
    )
}

async fn run_concurrent(pool: Arc<TtsPool>, n: usize) -> Duration {
    let start = Instant::now();
    let tasks: Vec<_> = (0..n)
        .map(|_| {
            let p = pool.clone();
            tokio::spawn(async move { p.synthesize("가".into()).await.unwrap() })
        })
        .collect();
    for t in tasks {
        t.await.unwrap();
    }
    start.elapsed()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pool_runs_instances_in_parallel_and_queues_the_rest() {
    // 인스턴스 2개에 요청 4개 → 2개씩 두 번 = 약 0.4초
    let elapsed = run_concurrent(slow_pool(2), 4).await;
    assert!(
        elapsed >= Duration::from_millis(390) && elapsed < Duration::from_millis(700),
        "{elapsed:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_request_returns_instance_to_pool() {
    let pool = slow_pool(1);
    // 시작 직후 취소
    let p = pool.clone();
    let _ = tokio::time::timeout(Duration::from_millis(50), async move {
        p.synthesize("가".into()).await
    })
    .await;
    // 인스턴스가 반환되지 않았다면 여기서 영원히 대기한다.
    let r = tokio::time::timeout(Duration::from_secs(2), pool.synthesize("나".into())).await;
    assert!(r.is_ok(), "인스턴스가 풀로 돌아오지 않음");
}

#[tokio::test]
async fn empty_text_skips_engine() {
    let (pool, received) = fake_tts_pool(1);
    let a = pool.synthesize("  ".into()).await.unwrap();
    assert!(a.samples.is_empty());
    assert!(received.lock().unwrap().is_empty());
}

/// 0.15초 걸리고, 처리한 텍스트를 순서대로 기록하는 엔진
struct RecordingSlowTts(Arc<std::sync::Mutex<Vec<String>>>);
impl TtsEngine for RecordingSlowTts {
    fn sample_rate(&self) -> u32 {
        16000
    }
    fn synthesize(&self, text: &str) -> anyhow::Result<Audio> {
        self.0.lock().unwrap().push(text.to_string());
        std::thread::sleep(Duration::from_millis(150));
        Ok(Audio {
            samples: vec![0.0; 10],
            sample_rate: 16000,
        })
    }
}

fn recording_pool() -> (Arc<TtsPool>, Arc<std::sync::Mutex<Vec<String>>>) {
    let order = Arc::new(std::sync::Mutex::new(vec![]));
    let pool = TtsPool::new(vec![
        Box::new(RecordingSlowTts(order.clone())) as Box<dyn TtsEngine>
    ])
    .unwrap();
    (Arc::new(pool), order)
}

fn spawn_synth(
    pool: &Arc<TtsPool>,
    text: &str,
    priority: Priority,
) -> tokio::task::JoinHandle<anyhow::Result<Audio>> {
    let p = pool.clone();
    let text = text.to_string();
    tokio::spawn(async move { p.synthesize_with_priority(text, priority).await })
}

async fn pause(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

/// 인스턴스가 모두 사용 중일 때, 나중에 온 High가 먼저 와 있던 Normal들보다 먼저 처리된다.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn high_priority_waiter_jumps_ahead_of_normal_waiters() {
    let (pool, order) = recording_pool();
    let a = spawn_synth(&pool, "A", Priority::Normal); // 인스턴스 사용 중
    pause(30).await;
    let b = spawn_synth(&pool, "B", Priority::Normal);
    pause(20).await;
    let c = spawn_synth(&pool, "C", Priority::Normal);
    pause(20).await;
    let d = spawn_synth(&pool, "D", Priority::High);
    pause(20).await;
    let e = spawn_synth(&pool, "E", Priority::High);
    for t in [a, b, c, d, e] {
        t.await.unwrap().unwrap();
    }
    // High끼리, Normal끼리는 먼저 온 순서
    assert_eq!(*order.lock().unwrap(), vec!["A", "D", "E", "B", "C"]);
}

/// 기다리다 취소된 대기자는 허가를 잃게 하지 않는다 (다음 대기자에게 넘어간다).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_waiter_does_not_lose_the_slot() {
    let (pool, order) = recording_pool();
    let a = spawn_synth(&pool, "A", Priority::Normal);
    pause(30).await;
    let high = spawn_synth(&pool, "취소됨", Priority::High);
    let b = spawn_synth(&pool, "B", Priority::Normal);
    pause(30).await;
    high.abort(); // 대기 중 취소
    a.await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(2), b)
        .await
        .expect("취소된 대기자 때문에 인스턴스를 잃음")
        .unwrap()
        .unwrap();
    // 이후에도 풀이 정상 동작한다
    let r = tokio::time::timeout(Duration::from_secs(2), pool.synthesize("C".into())).await;
    assert!(r.is_ok());
    assert_eq!(*order.lock().unwrap(), vec!["A", "B", "C"]);
}

#[tokio::test]
async fn pool_passes_default_or_requested_voice_to_engine() {
    let (pool, _, voices) = common::fake_tts_pool_with_voices(1);
    pool.synthesize("가".into()).await.unwrap();
    let v = evoiceover::tts::Voice {
        speaker_id: 7,
        speed: 1.2,
    };
    pool.synthesize_as("나".into(), Priority::Normal, Some(v))
        .await
        .unwrap();
    assert_eq!(pool.num_speakers(), 10);
    assert_eq!(
        *voices.lock().unwrap(),
        vec![
            evoiceover::tts::Voice {
                speaker_id: 2,
                speed: 1.0
            },
            v
        ]
    );
}
