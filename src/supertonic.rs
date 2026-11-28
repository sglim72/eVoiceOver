//! Supertonic 3 TTS 엔진 (sherpa-onnx, CPU 실행).
//!
//! 모델: `scripts/download-models.sh` 로 `models/supertonic-3` 에 내려받는다.
//! 라이선스: 모델 OpenRAIL-M — 생성 음성이 AI 생성임을 고지해야 한다 (docs/tts-selection.md).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use sherpa_onnx::{
    GenerationConfig, OfflineTts, OfflineTtsConfig, OfflineTtsModelConfig,
    OfflineTtsSupertonicModelConfig,
};

use crate::tts::{Audio, TtsEngine, Voice};

#[derive(Debug, Clone)]
pub struct SupertonicConfig {
    pub model_dir: PathBuf,
    /// 화자 번호 (0~9)
    pub speaker_id: i32,
    /// 말하기 속도 (1.0 = 기본, 클수록 빠름)
    pub speed: f32,
    /// 생성 반복 횟수. 줄이면 빠르고, 늘리면 품질이 좋아질 수 있다.
    pub num_steps: i32,
    /// 인스턴스 하나가 쓰는 CPU 스레드 수
    pub num_threads: i32,
}

pub struct SupertonicTts {
    tts: OfflineTts,
    num_steps: i32,
    default_voice: Voice,
    speakers: i32,
    sample_rate: u32,
}

impl SupertonicTts {
    pub fn new(cfg: &SupertonicConfig) -> anyhow::Result<Self> {
        let file = |name: &str| -> anyhow::Result<Option<String>> {
            let p = cfg.model_dir.join(name);
            if !p.is_file() {
                bail!(
                    "TTS 모델 파일이 없음: {} (scripts/download-models.sh 실행 필요)",
                    p.display()
                );
            }
            Ok(Some(path_str(&p)?))
        };

        let config = OfflineTtsConfig {
            model: OfflineTtsModelConfig {
                supertonic: OfflineTtsSupertonicModelConfig {
                    duration_predictor: file("duration_predictor.int8.onnx")?,
                    text_encoder: file("text_encoder.int8.onnx")?,
                    vector_estimator: file("vector_estimator.int8.onnx")?,
                    vocoder: file("vocoder.int8.onnx")?,
                    tts_json: file("tts.json")?,
                    unicode_indexer: file("unicode_indexer.bin")?,
                    voice_style: file("voice.bin")?,
                },
                num_threads: cfg.num_threads,
                provider: Some("cpu".into()),
                ..Default::default()
            },
            max_num_sentences: 1,
            silence_scale: 0.2,
            ..Default::default()
        };
        let tts = OfflineTts::create(&config).context("Supertonic TTS 생성 실패")?;

        let speakers = tts.num_speakers();
        if !(0..speakers).contains(&cfg.speaker_id) {
            bail!(
                "TTS_SPEAKER_ID={} 범위 오류 (0~{})",
                cfg.speaker_id,
                speakers - 1
            );
        }

        let sample_rate = tts.sample_rate() as u32;
        Ok(Self {
            tts,
            num_steps: cfg.num_steps,
            default_voice: Voice {
                speaker_id: cfg.speaker_id,
                speed: cfg.speed,
            },
            speakers,
            sample_rate,
        })
    }
}

impl TtsEngine for SupertonicTts {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn synthesize(&self, text: &str) -> anyhow::Result<Audio> {
        self.synthesize_voice(text, self.default_voice)
    }

    fn num_speakers(&self) -> i32 {
        self.speakers
    }

    /// 화자·속도는 모델을 다시 올리지 않고 합성할 때마다 바꿀 수 있다.
    fn synthesize_voice(&self, text: &str, voice: Voice) -> anyhow::Result<Audio> {
        if !(0..self.speakers).contains(&voice.speaker_id) {
            bail!("화자 번호 범위 오류: {}", voice.speaker_id);
        }
        let generation = GenerationConfig {
            sid: voice.speaker_id,
            speed: voice.speed,
            num_steps: self.num_steps,
            extra: Some(HashMap::from([("lang".to_string(), "ko".into())])),
            ..Default::default()
        };
        let audio = self
            .tts
            .generate_with_config(text, &generation, None::<fn(&[f32], f32) -> bool>)
            .context("Supertonic 음성 생성 실패")?;
        Ok(Audio {
            samples: audio.samples().to_vec(),
            sample_rate: audio.sample_rate() as u32,
        })
    }
}

fn path_str(p: &Path) -> anyhow::Result<String> {
    p.to_str()
        .map(str::to_string)
        .with_context(|| format!("경로를 UTF-8로 변환할 수 없음: {}", p.display()))
}
