-- 관리자가 화면(/admin)에서 바꾸는 서버 설정 (9단계). 키-값.
--   chat_model          : 모든 사용자가 쓰는 답변 모델. 없으면 OLLAMA_MODEL
--   max_approved_users  : 사용 신청으로 승인할 수 있는 최대 인원. 없으면 제한 없음
CREATE TABLE app_settings (
    key        TEXT    PRIMARY KEY,
    value      TEXT    NOT NULL,
    updated_at INTEGER NOT NULL
);
