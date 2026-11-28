# 1단계: TTS 엔진 선정 PoC 결과

- 측정일: 2026-11-22
- 측정 환경: Intel i7-11700 (16 스레드), 메모리 30 GiB, **CPU 전용** (0단계 결정에 따름)
- 선정 조건 (0단계 결정): 한국어 기본 + 영어 혼용, 상업 이용 가능 라이선스, 첫 음성 5초 이내, 동시 5명
- PoC 코드: [poc/tts/](../poc/tts/)

## 1. 후보 조사

| 후보 | 라이선스 | 한국어 | 실행 방식 | 판정 |
|---|---|---|---|---|
| **Supertonic 3** (sherpa-onnx, int8) | 코드 MIT / 모델 OpenRAIL-M | 지원 (`ko`) | ONNX Runtime, **sherpa-onnx Rust API 제공** | PoC 진행 |
| **MeloTTS-Korean** | MIT | 지원 | Python + PyTorch → 사이드카 서버 필요 | PoC 진행 |
| Qwen3-TTS (0.6B) | Apache-2.0 | 지원 | Python + PyTorch | 제외: 공식 FAQ에서 CPU는 GPU보다 10~50배 느리다고 안내 → 동시 5명 CPU 처리 불가로 판단 |
| Chatterbox Multilingual | MIT | 지원 | Python + PyTorch, 0.5B급 | 보류: CPU 공식 성능 자료 없음, 모델 규모상 CPU 동시 5명은 어려울 것으로 판단 |
| Coqui XTTS-v2 | CPML (비상업) | 지원 | Python | 제외: 상업 이용 불가 |
| Kokoro | Apache-2.0 | 지원 확인 안 됨 | ONNX | 제외: 한국어 미지원 |
| Piper (KSS 한국어 음성) | 엔진 GPL-3.0 / 음성별 상이 | 커뮤니티 음성 | ONNX | 제외: 학습 데이터(KSS) 라이선스가 비상업으로 알려져 있음 (재확인 필요) |

## 2. 속도 측정

테스트 문장 7종 ([poc/tts/sentences.py](../poc/tts/sentences.py)): 한국어 단문·중문·장문·숫자 포함, 영어 단어·구·브랜드명 혼용.
RTF = 생성 시간 / 음성 길이 (1보다 작으면 실시간보다 빠름).

### 단일 요청 (8 스레드)

| 문장 | Supertonic 3 생성(초) | RTF | MeloTTS 생성(초) | RTF |
|---|---|---|---|---|
| ko_short (약 3초 음성) | **0.44** | 0.15 | 0.77 | 0.21 |
| ko_mid (약 6초) | **0.69** | 0.12 | 1.43 | 0.22 |
| ko_long (약 11초) | **1.08** | 0.10 | 2.55 | 0.22 |
| ko_num (약 9초) | **0.96** | 0.11 | 1.75 | 0.21 |
| mix_word | **0.69** | 0.11 | 1.40 | 0.22 |
| mix_phrase | **0.78** | 0.11 | 1.47 | 0.22 |
| mix_brand | **0.61** | 0.12 | 1.17 | 0.21 |

### 동시 5건 (ko_long, 약 11초 분량 음성)

| 엔진 | 요청당 생성 시간 |
|---|---|
| Supertonic 3 (인스턴스 5개 × 1 스레드) | **3.2초** |
| MeloTTS (모델 1개 공유, 8 스레드) | 10.2~10.4초 |

- 실제 서비스에서는 문장 단위로 끊어 생성하므로 첫 음성은 짧은 문장 기준이다. Supertonic은 동시 5건에서도 5초 목표에 여유가 있다.
- 이 측정에는 Ollama 부하가 포함되지 않았다. Ollama와 동시에 실행할 때의 측정은 5단계에서 한다.

## 3. 발음 정확도 (ASR 역변환 확인)

생성한 음성을 SenseVoice ASR로 다시 텍스트로 바꿔 원문과 비교했다 ([poc/tts/asr_check.py](../poc/tts/asr_check.py)). ASR 자체 오류도 섞여 있으므로 참고 지표로만 쓰고, 최종 판단은 청취로 한다.

| 문장 | Supertonic 3 인식 결과 | MeloTTS 인식 결과 |
|---|---|---|
| 한국어 문장 | 대체로 정확 | 대체로 정확 |
| `12345번` | "2334수 5 번" (오독) | "12300 45 번" (오독) |
| `API`, `JSON` | "에이", "제이에 써운" | "나", "최" |
| `Rust`, `Ollama`, `stream` | "루아스트", "얼어마", "스트임" | "러스트", "꽤 미", "스트린" |
| `Google Chrome`, `Microsoft Edge` | "구구 크롬", "마 edge" | "와의 크롬", "마이크로 소프트 해지" |

**결론: 두 엔진 모두 한국어는 잘 읽지만, 영어 단어와 긴 숫자는 그대로 넣으면 제대로 읽지 못한다.**

### 전처리 후 (Supertonic 3)

영어를 한글 발음으로 바꿔 넣었을 때 ([poc/tts/preproc_check.py](../poc/tts/preproc_check.py)):

| 입력 | 인식 결과 |
|---|---|
| 구글 크롬이나 마이크로소프트 엣지 브라우저에서 접속해 주세요. | 구글 크롬이나 마이크로 소프트프트 엣지 브라우저에서 접속해 주세요. |
| 이 기능은 에이피아이를 통해 호출되며, 제이슨 형식으로 … | 이 기능 은 에이 이를 통해 호출되며 제이슨 형식 으로 … |
| 러스트 언어로 작성된 서버가 올라마에 요청을 보내고 … 스트림 … | 러스트 언로 작성 서버 가 올마에 요청 을 … 스트린 … |

전처리하면 크게 개선된다. 그래서 **4단계에서 텍스트 전처리(영어→한글 발음, 숫자 읽기 규칙)는 엔진과 관계없이 필수**다.

## 4. 라이선스 확인 사항 (Supertonic 3 모델: OpenRAIL-M)

- 무상·로열티 없이 사용, 배포, 호스팅(SaaS) 가능하다.
- 사용 제한 조항(Attachment A)을 지켜야 한다. 이 프로젝트와 관련된 주요 조항:
  - **AI 생성 고지**: 생성 콘텐츠가 기계 생성임을 명확히 고지해야 한다 → Client 화면에 "AI 음성" 표시
  - 동의 없는 타인 사칭(딥페이크) 금지
  - 의료 조언 금지, 법적 권리에 영향을 주는 완전 자동화 결정 금지
- 서비스 제공 시: 이용약관에 사용 제한 조항을 포함하고, 라이선스 사본을 제공하고, 기존 저작권 고지를 유지해야 한다.
- 상용화 전에 라이선스 원문을 법무 검토한다. (원문: https://huggingface.co/Supertone/supertonic-3/blob/main/LICENSE)

## 5. 권장안

**Supertonic 3 + sherpa-onnx, Rust 서버에서 인프로세스 호출 (연동 방식 A)**

| 기준 | Supertonic 3 | MeloTTS |
|---|---|---|
| 속도 (단일 / 동시 5건) | 약 2배 / 약 3배 빠름 | 기준 |
| Rust 연동 | sherpa-onnx Rust API로 직접 호출 | Python 사이드카 서버 필요 |
| 배포 | 모델 파일 약 145 MB, Python 불필요 | Python·PyTorch 환경 약 3.2 GB |
| 화자 | 10명 중 선택 가능 | 1명 |
| 라이선스 | OpenRAIL-M (사용 제한 조항 준수 필요) | MIT (제한 없음) |
| 영어 혼용 | 전처리 필요 | 전처리 필요 |

MeloTTS는 라이선스가 더 자유롭지만 속도와 Rust 연동 면에서 불리하다. Supertonic 라이선스 조건(AI 고지 등)을 받아들일 수 없게 되면 MeloTTS를 대안으로 둔다. TTS는 trait 뒤에 두므로 나중에 교체할 수 있다.

## 6. 남은 확인 (사용자 청취 평가)

아래 파일을 직접 들어보고 음질과 화자를 결정한다.

- 엔진 비교: `poc/tts/out/supertonic/*.wav` vs `poc/tts/out/melo/*.wav`
- 전처리 효과: `poc/tts/out/supertonic_pre/*.wav`
- Supertonic 화자 10명: `poc/tts/out/supertonic_voices/voice_sid0.wav` ~ `voice_sid9.wav`
