-- 사용자: Google 계정 고유 ID(sub)만 저장한다. 이메일·이름은 저장하지 않는다 (개인정보 최소화).
CREATE TABLE users (
    id            INTEGER PRIMARY KEY,
    google_sub    TEXT    NOT NULL UNIQUE,
    created_at    INTEGER NOT NULL,  -- unix 초
    last_login_at INTEGER NOT NULL
);

-- 로그인 세션: 쿠키 토큰 원문은 저장하지 않고 SHA-256 해시만 저장한다.
CREATE TABLE auth_sessions (
    token_hash TEXT    PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);
CREATE INDEX auth_sessions_user ON auth_sessions(user_id);

-- 대화 메시지: 사용자당 대화 하나. 암호화 없이 저장 (결정 기록 참고).
CREATE TABLE messages (
    id         INTEGER PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role       TEXT    NOT NULL CHECK (role IN ('user', 'assistant')),
    content    TEXT    NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX messages_user ON messages(user_id, id);
