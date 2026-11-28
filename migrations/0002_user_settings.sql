-- 사용자별 설정 (7단계). 값이 NULL이면 서버 기본값을 쓴다.
CREATE TABLE user_settings (
    user_id    INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    model      TEXT,     -- 답변 모델 (Ollama 모델 이름)
    voice_id   INTEGER,  -- TTS 화자 번호
    speed      REAL,     -- TTS 말하기 속도
    updated_at INTEGER NOT NULL
);
