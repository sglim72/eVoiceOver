//! 음성 응답 파이프라인: LLM 토큰 스트림 → 문장 분할 → 전처리 → TTS → 순서대로 전달.
//!
//! - 텍스트 조각(`TextDelta`)은 받는 즉시 내보낸다.
//! - 문장이 확정되면 바로 TTS를 시작하고, 생성이 끝난 순서와 관계없이 **문장 순서(seq)대로** 내보낸다.
//! - 첫 문장(seq 0)은 TTS 대기열에서 우선 처리한다. 다른 응답의 둘째 문장 뒤에서 기다리면
//!   첫 음성이 늦어지기 때문 (6단계 측정에서 최대 약 3초 대기).
//! - 응답 하나가 동시에 쓰는 TTS 인스턴스 수를 `max_inflight_tts`로 제한한다.
//!   풀(동시 5명분)을 한 사용자의 긴 답변이 독점하면 다른 사용자의 첫 음성이 늦어지기 때문.
//!   문장 음성 길이(수 초)가 생성 시간(1초 이하)보다 길어 2개면 재생이 끊기지 않는다.
//! - 반환된 스트림을 drop 하면 LLM 요청과 대기 중인 TTS도 함께 취소된다.

mod splitter;

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Instant;

use futures_util::future::BoxFuture;
use futures_util::stream::FuturesOrdered;
use futures_util::{FutureExt, Stream, StreamExt};
use serde::Serialize;

pub use splitter::SentenceSplitter;

use crate::llm::TokenStream;
use crate::textnorm;
use crate::tts::{Audio, Priority, TtsPool, Voice};

#[derive(Debug, Clone)]
pub struct PipelineOptions {
    /// 응답 하나가 동시에 사용하는 TTS 인스턴스 최대 수
    pub max_inflight_tts: usize,
    /// 첫 조각을 쉼표에서 끊는 최소 글자 수 (None = 문장 끝까지 기다림)
    pub first_split_min_chars: Option<usize>,
    /// 문장 경계 없이 이 글자 수를 넘으면 강제로 끊는다
    pub max_sentence_chars: usize,
    /// 이 응답에 쓸 목소리 (None = TTS 풀의 기본 목소리). 요청한 사용자의 설정에서 온다.
    pub voice: Option<Voice>,
}

impl Default for PipelineOptions {
    fn default() -> Self {
        Self {
            max_inflight_tts: 2,
            first_split_min_chars: None,
            max_sentence_chars: 200,
            voice: None,
        }
    }
}

/// 요청 시작 기준 경과 시간 (ms)
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Timings {
    pub first_token_ms: Option<u64>,
    pub first_sentence_ms: Option<u64>,
    pub first_audio_ms: Option<u64>,
    pub total_ms: u64,
    pub sentences: u32,
}

#[derive(Debug)]
pub enum PipelineEvent {
    TextDelta(String),
    Audio {
        seq: u32,
        text: String,
        audio: Audio,
    },
    /// 문장 하나의 음성 생성 실패. 텍스트는 이미 전달되었으므로 응답은 계속된다.
    AudioError {
        seq: u32,
        message: String,
    },
    /// LLM 오류. 스트림이 여기서 끝난다.
    Error(String),
    /// 정상 완료. 전체 응답 텍스트와 지연 측정값.
    Done {
        text: String,
        timings: Timings,
    },
}

type TtsResult = (u32, String, anyhow::Result<Audio>);

pub fn voice_stream(
    mut tokens: TokenStream,
    tts: Arc<TtsPool>,
    opts: PipelineOptions,
) -> impl Stream<Item = PipelineEvent> {
    async_stream::stream! {
        let start = Instant::now();
        let elapsed = || start.elapsed().as_millis() as u64;
        let mut timings = Timings::default();
        let mut splitter = SentenceSplitter::new(opts.first_split_min_chars, opts.max_sentence_chars);
        let mut pending: VecDeque<(u32, String)> = VecDeque::new();
        let mut inflight: FuturesOrdered<BoxFuture<'static, TtsResult>> = FuturesOrdered::new();
        let mut next_seq = 0u32;
        let mut full_text = String::new();
        let mut llm_done = false;

        loop {
            while inflight.len() < opts.max_inflight_tts.max(1) {
                let Some((seq, text)) = pending.pop_front() else { break };
                let tts = tts.clone();
                let priority = if seq == 0 { Priority::High } else { Priority::Normal };
                let voice = opts.voice;
                inflight.push_back(
                    async move {
                        let result = tts
                            .synthesize_as(textnorm::normalize(&text), priority, voice)
                            .await;
                        (seq, text, result)
                    }
                    .boxed(),
                );
            }
            if llm_done && pending.is_empty() && inflight.is_empty() {
                break;
            }

            tokio::select! {
                token = tokens.next(), if !llm_done => {
                    let sentences = match token {
                        Some(Ok(t)) => {
                            timings.first_token_ms.get_or_insert_with(elapsed);
                            full_text.push_str(&t);
                            let sentences = splitter.push(&t);
                            yield PipelineEvent::TextDelta(t);
                            sentences
                        }
                        Some(Err(e)) => {
                            yield PipelineEvent::Error(e.to_string());
                            return;
                        }
                        None => {
                            llm_done = true;
                            splitter.finish().into_iter().collect()
                        }
                    };
                    for s in sentences {
                        timings.first_sentence_ms.get_or_insert_with(elapsed);
                        pending.push_back((next_seq, s));
                        next_seq += 1;
                    }
                }
                Some((seq, text, result)) = inflight.next(), if !inflight.is_empty() => {
                    match result {
                        Ok(audio) => {
                            timings.first_audio_ms.get_or_insert_with(elapsed);
                            yield PipelineEvent::Audio { seq, text, audio };
                        }
                        Err(e) => {
                            tracing::warn!(seq, error = %e, "문장 음성 생성 실패");
                            yield PipelineEvent::AudioError { seq, message: e.to_string() };
                        }
                    }
                }
            }
        }

        timings.total_ms = elapsed();
        timings.sentences = next_seq;
        yield PipelineEvent::Done { text: full_text, timings };
    }
}
