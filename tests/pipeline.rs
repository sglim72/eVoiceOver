mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{FakeLlm, TestApp, fake_tts_pool};
use evoiceover::llm::{ChatMessage, LlmClient, Role};
use evoiceover::pipeline::{PipelineEvent, PipelineOptions, voice_stream};
use evoiceover::tts::{Audio, TtsEngine, TtsPool};
use futures_util::StreamExt;
use serde_json::json;

/// 텍스트에 "느림"이 있으면 300ms, 아니면 10ms 걸리고, 동시에 실행 중인 수의 최댓값을 기록하는 엔진.
struct ProbeTts {
    active: Arc<AtomicUsize>,
    max_active: Arc<AtomicUsize>,
}

impl TtsEngine for ProbeTts {
    fn sample_rate(&self) -> u32 {
        16000
    }
    fn synthesize(&self, text: &str) -> anyhow::Result<Audio> {
        let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_active.fetch_max(now, Ordering::SeqCst);
        let ms = if text.contains("느림") { 300 } else { 10 };
        std::thread::sleep(Duration::from_millis(ms));
        self.active.fetch_sub(1, Ordering::SeqCst);
        Ok(Audio {
            samples: vec![0.0; 16],
            sample_rate: 16000,
        })
    }
}

fn probe_pool(n: usize) -> (Arc<TtsPool>, Arc<AtomicUsize>) {
    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    let engines = (0..n)
        .map(|_| {
            Box::new(ProbeTts {
                active: active.clone(),
                max_active: max_active.clone(),
            }) as Box<dyn TtsEngine>
        })
        .collect();
    (Arc::new(TtsPool::new(engines).unwrap()), max_active)
}

fn tokens(llm: &Arc<FakeLlm>) -> evoiceover::llm::TokenStream {
    llm.chat_stream("m", vec![ChatMessage::new(Role::User, "q")])
}

async fn collect(
    llm: Arc<FakeLlm>,
    pool: Arc<TtsPool>,
    opts: PipelineOptions,
) -> Vec<PipelineEvent> {
    voice_stream(tokens(&llm), pool, opts).collect().await
}

fn audio_order(events: &[PipelineEvent]) -> Vec<(u32, String)> {
    events
        .iter()
        .filter_map(|e| match e {
            PipelineEvent::Audio { seq, text, .. } => Some((*seq, text.clone())),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audio_is_delivered_in_sentence_order_even_if_later_finishes_first() {
    let llm = FakeLlm::new(vec!["첫 문장은 느림입니다. ", "둘째는 빨라요. ", "끝."]);
    let (pool, _) = probe_pool(4);
    let events = collect(llm, pool, PipelineOptions::default()).await;

    assert_eq!(
        audio_order(&events),
        vec![
            (0, "첫 문장은 느림입니다.".to_string()),
            (1, "둘째는 빨라요.".to_string()),
            (2, "끝.".to_string()),
        ]
    );
    match events.last() {
        Some(PipelineEvent::Done { text, timings }) => {
            assert_eq!(text, "첫 문장은 느림입니다. 둘째는 빨라요. 끝.");
            assert_eq!(timings.sentences, 3);
            assert!(timings.first_audio_ms.is_some());
        }
        other => panic!("마지막 이벤트가 Done이 아님: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inflight_tts_per_response_is_limited() {
    let llm = FakeLlm::new(vec![
        "하나 느림. ",
        "둘 느림. ",
        "셋 느림. ",
        "넷 느림. ",
        "다섯 느림.",
    ]);
    let (pool, max_active) = probe_pool(5);
    let opts = PipelineOptions {
        max_inflight_tts: 2,
        ..Default::default()
    };
    let events = collect(llm, pool, opts).await;
    assert_eq!(audio_order(&events).len(), 5);
    assert_eq!(max_active.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn sentences_are_normalized_before_tts() {
    let llm = FakeLlm::new(vec!["사과 3개", "를 드릴게요. API ", "확인."]);
    let (pool, received) = fake_tts_pool(2);
    let events = collect(llm, pool, PipelineOptions::default()).await;
    // Audio 이벤트의 text는 원문, TTS에는 전처리된 문장이 들어간다.
    assert_eq!(audio_order(&events)[0].1, "사과 3개를 드릴게요.");
    let mut got = received.lock().unwrap().clone();
    got.sort();
    assert_eq!(got, vec!["사과 세개를 드릴게요.", "에이피아이 확인."]);
}

#[tokio::test]
async fn text_deltas_pass_through_unchanged() {
    let llm = FakeLlm::new(vec!["안", "녕", "하세요."]);
    let (pool, _) = fake_tts_pool(1);
    let events = collect(llm, pool, PipelineOptions::default()).await;
    let deltas: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            PipelineEvent::TextDelta(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(deltas, vec!["안", "녕", "하세요."]);
}

#[tokio::test]
async fn llm_error_ends_stream_without_done() {
    let llm = Arc::new(FakeLlm {
        tokens: vec!["좋아요. ", "다음"],
        fail_after: Some(1),
        received: Mutex::new(vec![]),
        models: Default::default(),
        installed: None,
    });
    let (pool, _) = fake_tts_pool(1);
    let events = collect(llm, pool, PipelineOptions::default()).await;
    assert!(matches!(events.last(), Some(PipelineEvent::Error(m)) if m.contains("boom")));
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, PipelineEvent::Done { .. }))
    );
}

/// 항상 실패하는 엔진: 음성 실패는 audio_error로 알리고 응답은 끝까지 진행한다.
struct FailingTts;
impl TtsEngine for FailingTts {
    fn sample_rate(&self) -> u32 {
        16000
    }
    fn synthesize(&self, _: &str) -> anyhow::Result<Audio> {
        anyhow::bail!("tts down")
    }
}

#[tokio::test]
async fn tts_failure_is_reported_per_sentence_and_response_completes() {
    let llm = FakeLlm::new(vec!["하나. ", "둘."]);
    let pool = Arc::new(TtsPool::new(vec![Box::new(FailingTts) as Box<dyn TtsEngine>]).unwrap());
    let events = collect(llm, pool, PipelineOptions::default()).await;
    let errors = events
        .iter()
        .filter(|e| matches!(e, PipelineEvent::AudioError { .. }))
        .count();
    assert_eq!(errors, 2);
    assert!(matches!(events.last(), Some(PipelineEvent::Done { .. })));
}

#[tokio::test]
async fn voice_endpoint_streams_audio_events_and_saves_history() {
    let llm = FakeLlm::new(vec!["안녕하세요. ", "반가워요."]);
    let app = TestApp::new(llm).await;
    let (status, body) = app
        .send(app.post("/chat/voice", json!({"message": "hi"})))
        .await;
    assert_eq!(status, 200);

    let audio_events: Vec<serde_json::Value> = body
        .split("\n\n")
        .filter(|b| b.starts_with("event: audio\n"))
        .map(|b| serde_json::from_str(b.split_once("data: ").unwrap().1).unwrap())
        .collect();
    assert_eq!(audio_events.len(), 2);
    assert_eq!(audio_events[0]["seq"], 0);
    assert_eq!(audio_events[0]["text"], "안녕하세요.");
    assert!(
        audio_events[0]["wav_base64"]
            .as_str()
            .unwrap()
            .starts_with("UklGR")
    ); // "RIFF"
    assert!(body.contains("event: done"));
    let saved = app.state.store.all(app.user_id).await.unwrap();
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[1].content, "안녕하세요. 반가워요.");
}

/// 다른 응답의 둘째 문장이 대기 중이어도, 새 응답의 첫 문장이 TTS를 먼저 받는다.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_sentence_of_another_response_is_synthesized_first() {
    struct Recording(Arc<Mutex<Vec<String>>>);
    impl TtsEngine for Recording {
        fn sample_rate(&self) -> u32 {
            16000
        }
        fn synthesize(&self, text: &str) -> anyhow::Result<Audio> {
            self.0.lock().unwrap().push(text.to_string());
            std::thread::sleep(Duration::from_millis(150));
            Ok(Audio {
                samples: vec![0.0; 16],
                sample_rate: 16000,
            })
        }
    }
    let order = Arc::new(Mutex::new(vec![]));
    let pool = Arc::new(
        TtsPool::new(vec![
            Box::new(Recording(order.clone())) as Box<dyn TtsEngine>
        ])
        .unwrap(),
    );

    // 응답 A: 문장 셋이 곧바로 나온다 → 첫 문장이 인스턴스를 쓰고 둘째 문장이 대기
    let a = tokio::spawn(collect(
        FakeLlm::new(vec!["가 하나. ", "가 둘. ", "가 셋."]),
        pool.clone(),
        PipelineOptions::default(),
    ));
    tokio::time::sleep(Duration::from_millis(50)).await;
    // 응답 B: 나중에 왔지만 첫 문장이므로 A의 둘째 문장보다 먼저
    let b = tokio::spawn(collect(
        FakeLlm::new(vec!["나 하나."]),
        pool.clone(),
        PipelineOptions::default(),
    ));
    a.await.unwrap();
    b.await.unwrap();
    assert_eq!(
        *order.lock().unwrap(),
        vec!["가 하나.", "나 하나.", "가 둘.", "가 셋."]
    );
}
