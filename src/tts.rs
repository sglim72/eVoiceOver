//! TTS 엔진 추상화와 인스턴스 풀.
//!
//! - [`TtsEngine`]: 엔진 하나(동기, CPU 블로킹). 구현체는 [`crate::supertonic`].
//! - [`TtsPool`]: 엔진 N개를 두고 동시 요청을 나눠 처리하는 async 래퍼.
//!   대기열은 [`Priority::High`]를 먼저 처리한다 (각 응답의 첫 문장 → 첫 음성 지연 단축).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use anyhow::Context;
use tokio::sync::oneshot;

/// 모노 PCM 오디오 (f32, -1.0 ~ 1.0)
#[derive(Debug, Clone, PartialEq)]
pub struct Audio {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
}

impl Audio {
    pub fn duration_secs(&self) -> f32 {
        self.samples.len() as f32 / self.sample_rate as f32
    }

    /// 16-bit PCM 모노 WAV 바이트로 변환한다.
    pub fn to_wav(&self) -> Vec<u8> {
        let data_len = (self.samples.len() * 2) as u32;
        let mut out = Vec::with_capacity(44 + data_len as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes()); // fmt chunk 크기
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&1u16.to_le_bytes()); // 모노
        out.extend_from_slice(&self.sample_rate.to_le_bytes());
        out.extend_from_slice(&(self.sample_rate * 2).to_le_bytes()); // byte rate
        out.extend_from_slice(&2u16.to_le_bytes()); // block align
        out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        for s in &self.samples {
            let v = (s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
            out.extend_from_slice(&v.to_le_bytes());
        }
        out
    }
}

/// 목소리: 화자 번호와 말하기 속도. 사용자마다 다르게 쓸 수 있다 (합성할 때마다 넘긴다).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Voice {
    /// 화자 번호 (Supertonic 3: 0~9)
    pub speaker_id: i32,
    /// 말하기 속도 (1.0 = 기본, 클수록 빠름)
    pub speed: f32,
}

impl Default for Voice {
    fn default() -> Self {
        Self {
            speaker_id: 0,
            speed: 1.0,
        }
    }
}

/// 텍스트 → 음성 변환 엔진 하나.
///
/// CPU 연산으로 블로킹되는 호출이다. 동시에 한 요청만 처리한다고 가정하고,
/// 동시 처리는 [`TtsPool`]이 인스턴스를 여러 개 두어 해결한다.
pub trait TtsEngine: Send {
    fn sample_rate(&self) -> u32;
    /// 엔진의 기본 목소리로 합성한다.
    fn synthesize(&self, text: &str) -> anyhow::Result<Audio>;

    /// 지정한 목소리로 합성한다. 목소리를 바꿀 수 없는 엔진은 기본 목소리를 쓴다.
    fn synthesize_voice(&self, text: &str, _voice: Voice) -> anyhow::Result<Audio> {
        self.synthesize(text)
    }

    /// 고를 수 있는 화자 수
    fn num_speakers(&self) -> i32 {
        1
    }
}

/// TTS 대기열 우선순위.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    /// 응답의 첫 문장. 사용자가 첫 음성을 기다리는 중이므로 먼저 처리한다.
    High,
    /// 그 밖의 문장. 앞 문장이 재생되는 동안 만들면 되므로 조금 늦어도 된다.
    Normal,
}

/// 인스턴스 사용 허가를 우선순위대로 나눠 주는 관문 (우선순위가 있는 세마포어).
///
/// 같은 우선순위 안에서는 먼저 온 순서다. High는 응답마다 한 번뿐이라 Normal이 굶지 않는다.
struct PriorityGate {
    state: Mutex<GateState>,
}

struct GateState {
    available: usize,
    high: VecDeque<oneshot::Sender<GatePermit>>,
    normal: VecDeque<oneshot::Sender<GatePermit>>,
}

/// 인스턴스 하나를 쓸 권리. drop 하면 다음 대기자에게 넘어가거나 반납된다.
struct GatePermit {
    gate: Option<Arc<PriorityGate>>,
}

impl PriorityGate {
    fn new(n: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(GateState {
                available: n,
                high: VecDeque::new(),
                normal: VecDeque::new(),
            }),
        })
    }

    async fn acquire(self: &Arc<Self>, priority: Priority) -> GatePermit {
        let rx = {
            let mut st = self.state.lock().unwrap();
            if st.available > 0 {
                st.available -= 1;
                return GatePermit {
                    gate: Some(self.clone()),
                };
            }
            let (tx, rx) = oneshot::channel();
            match priority {
                Priority::High => st.high.push_back(tx),
                Priority::Normal => st.normal.push_back(tx),
            }
            rx
        };
        // 송신 쪽은 허가를 넘기기 전에는 버려지지 않는다 (release 참고).
        // 대기 중에 이 future가 취소되면 rx가 drop 되고, release가 다음 대기자를 찾는다.
        // 허가를 받은 직후 취소되면 채널 안의 허가가 drop 되며 반납된다.
        rx.await.expect("관문은 대기자를 버리지 않음")
    }

    /// 허가 하나를 다음 대기자(High 먼저)에게 넘기고, 대기자가 없으면 반납한다.
    fn release(self: &Arc<Self>) {
        let mut st = self.state.lock().unwrap();
        loop {
            let Some(tx) = st.high.pop_front().or_else(|| st.normal.pop_front()) else {
                st.available += 1;
                return;
            };
            let permit = GatePermit {
                gate: Some(self.clone()),
            };
            match tx.send(permit) {
                Ok(()) => return,
                // 대기자가 이미 취소됨: 돌아온 허가는 잠금을 쥔 채 drop 되므로 무장 해제하고 다음 대기자로.
                Err(mut p) => p.gate = None,
            }
        }
    }
}

impl Drop for GatePermit {
    fn drop(&mut self) {
        if let Some(gate) = self.gate.take() {
            gate.release();
        }
    }
}

/// TTS 엔진 인스턴스 풀.
///
/// 비어 있는 인스턴스를 빌려 `spawn_blocking` 스레드에서 실행하고, 끝나면 돌려놓는다.
/// 호출한 쪽 future가 중간에 취소되어도 인스턴스는 blocking 스레드에서 풀로 반환된다.
/// 인스턴스가 모두 사용 중이면 [`Priority`] 순서로 기다린다.
pub struct TtsPool {
    engines: Arc<Mutex<Vec<Box<dyn TtsEngine>>>>,
    gate: Arc<PriorityGate>,
    sample_rate: u32,
    num_speakers: i32,
    /// 목소리를 지정하지 않은 요청에 쓰는 목소리 (`TTS_SPEAKER_ID`, `TTS_SPEED`)
    default_voice: Voice,
}

impl TtsPool {
    pub fn new(engines: Vec<Box<dyn TtsEngine>>) -> anyhow::Result<Self> {
        let first = engines.first().context("TTS 엔진이 하나 이상 필요함")?;
        let sample_rate = first.sample_rate();
        let num_speakers = first.num_speakers();
        let gate = PriorityGate::new(engines.len());
        Ok(Self {
            engines: Arc::new(Mutex::new(engines)),
            gate,
            sample_rate,
            num_speakers,
            default_voice: Voice::default(),
        })
    }

    /// 목소리를 지정하지 않은 요청에 쓸 목소리를 정한다.
    pub fn with_default_voice(mut self, voice: Voice) -> Self {
        self.default_voice = voice;
        self
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn num_speakers(&self) -> i32 {
        self.num_speakers
    }

    pub fn default_voice(&self) -> Voice {
        self.default_voice
    }

    /// 텍스트를 음성으로 변환한다 ([`Priority::Normal`]). 텍스트 전처리는 호출하는 쪽에서 미리 한다.
    pub async fn synthesize(&self, text: String) -> anyhow::Result<Audio> {
        self.synthesize_with_priority(text, Priority::Normal).await
    }

    /// 우선순위를 지정해 변환한다. 응답의 첫 문장은 [`Priority::High`]로 부른다.
    pub async fn synthesize_with_priority(
        &self,
        text: String,
        priority: Priority,
    ) -> anyhow::Result<Audio> {
        self.synthesize_as(text, priority, None).await
    }

    /// 우선순위와 목소리를 지정해 변환한다. `voice`가 None이면 기본 목소리.
    pub async fn synthesize_as(
        &self,
        text: String,
        priority: Priority,
        voice: Option<Voice>,
    ) -> anyhow::Result<Audio> {
        let voice = voice.unwrap_or(self.default_voice);
        if text.trim().is_empty() {
            return Ok(Audio {
                samples: vec![],
                sample_rate: self.sample_rate,
            });
        }
        let permit = self.gate.acquire(priority).await;
        let engines = self.engines.clone();
        tokio::task::spawn_blocking(move || {
            let engine = engines
                .lock()
                .unwrap()
                .pop()
                .expect("허가 수와 엔진 수가 같으므로 항상 존재");
            // 엔진이 panic 하면 인스턴스와 허가를 함께 잃는다 (풀 크기가 줄어든다).
            let result = engine.synthesize_voice(&text, voice);
            engines.lock().unwrap().push(engine);
            drop(permit);
            result
        })
        .await
        .context("TTS 작업 스레드 실패")?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_and_samples() {
        let a = Audio {
            samples: vec![0.0, 1.0, -1.0],
            sample_rate: 16000,
        };
        let w = a.to_wav();
        assert_eq!(w.len(), 44 + 6);
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(&w[8..12], b"WAVE");
        assert_eq!(u32::from_le_bytes(w[24..28].try_into().unwrap()), 16000);
        assert_eq!(i16::from_le_bytes([w[46], w[47]]), i16::MAX);
        assert_eq!(i16::from_le_bytes([w[48], w[49]]), -i16::MAX);
    }
}
