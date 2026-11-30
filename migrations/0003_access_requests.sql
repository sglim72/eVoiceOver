-- 사용 신청 (9단계). 허용 목록에 없는 사람이 Google로 로그인하면 신청할 수 있고, 관리자가 승인한다.
-- 개인정보: 관리자가 신청자를 알아볼 수 있도록 Google이 확인한 이메일과 신청 메모를 여기에만 저장한다.
-- (users 테이블은 여전히 sub만 저장한다.) 로그에는 남기지 않는다.
CREATE TABLE access_requests (
    id         INTEGER PRIMARY KEY,
    google_sub TEXT    NOT NULL UNIQUE,
    email      TEXT    NOT NULL,
    note       TEXT    NOT NULL DEFAULT '',
    status     TEXT    NOT NULL CHECK (status IN ('pending', 'approved', 'rejected')),
    created_at INTEGER NOT NULL,  -- unix 초 (신청 또는 마지막 수정)
    decided_at INTEGER            -- 승인·거절 시각
);
CREATE INDEX access_requests_status ON access_requests(status, id);

-- 로그인 세션이 관리자(EVO_ADMIN_EMAILS) 로그인으로 만들어졌는지. 이메일을 저장하지 않으므로 로그인 순간에 정한다.
ALTER TABLE auth_sessions ADD COLUMN is_admin INTEGER NOT NULL DEFAULT 0;
