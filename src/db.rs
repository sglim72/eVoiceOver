//! SQLite 저장소: 사용자, 로그인 세션, 대화 메시지.
//!
//! - DB 파일은 소유자만 읽을 수 있게 권한을 제한한다 (디렉터리 700, 파일 600).
//! - 대화 내용은 암호화 없이 저장한다 (결정 기록). 나중에 암호화를 넣을 수 있도록
//!   메시지 저장은 [`ConversationStore`] trait 뒤에 둔다.
//! - 대화 내용은 로그에 남기지 않는다.

use std::path::Path;
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use async_trait::async_trait;
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};

use crate::llm::{ChatMessage, Role};

pub type UserId = i64;

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 대화 저장소. 사용자당 대화 하나.
#[async_trait]
pub trait ConversationStore: Send + Sync {
    /// LLM에 보낼 최근 메시지 (시간순, 최대 `limit`개, user 메시지로 시작).
    async fn recent(&self, user_id: UserId, limit: usize) -> anyhow::Result<Vec<ChatMessage>>;
    /// 화면 복원용 전체 메시지 (시간순).
    async fn all(&self, user_id: UserId) -> anyhow::Result<Vec<StoredMessage>>;
    /// 완료된 대화 한 턴(질문 + 답변)을 함께 저장한다.
    async fn append_turn(&self, user_id: UserId, user: &str, assistant: &str)
    -> anyhow::Result<()>;
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StoredMessage {
    pub role: Role,
    pub content: String,
    pub created_at: i64,
}

/// 사용자별 설정. None이면 서버 기본값을 쓴다.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct UserSettings {
    /// 답변 모델 (Ollama 모델 이름)
    pub model: Option<String>,
    /// TTS 화자 번호
    pub voice: Option<i32>,
    /// TTS 말하기 속도
    pub speed: Option<f32>,
}

/// 사용 신청 상태
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessStatus {
    Pending,
    Approved,
    Rejected,
}

impl AccessStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
        }
    }

    fn parse(s: &str) -> anyhow::Result<Self> {
        match s {
            "pending" => Ok(Self::Pending),
            "approved" => Ok(Self::Approved),
            "rejected" => Ok(Self::Rejected),
            other => anyhow::bail!("알 수 없는 신청 상태: {other}"),
        }
    }
}

/// 사용 신청 한 건 (관리 화면용). 이메일은 개인정보이므로 `Debug`로 로그에 찍지 않는다.
#[derive(Clone, PartialEq, Serialize)]
pub struct AccessRequest {
    pub id: i64,
    pub email: String,
    pub note: String,
    pub status: AccessStatus,
    pub created_at: i64,
    pub decided_at: Option<i64>,
}

pub struct Db {
    pool: SqlitePool,
}

impl Db {
    /// 파일 DB를 열고 (없으면 생성) 마이그레이션을 적용한다.
    pub async fn open(path: &Path) -> anyhow::Result<Self> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("DB 디렉터리 생성 실패: {}", dir.display()))?;
            restrict_permissions(dir, 0o700)?;
        }
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(opts)
            .await
            .with_context(|| format!("DB 열기 실패: {}", path.display()))?;
        restrict_permissions(path, 0o600)?;
        Self::migrate(pool).await
    }

    /// 테스트용 메모리 DB.
    pub async fn open_in_memory() -> anyhow::Result<Self> {
        let opts = SqliteConnectOptions::from_str("sqlite::memory:")?.foreign_keys(true);
        // 메모리 DB는 연결마다 별개이므로 연결 하나만 쓴다.
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await?;
        Self::migrate(pool).await
    }

    async fn migrate(pool: SqlitePool) -> anyhow::Result<Self> {
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .context("DB 마이그레이션 실패")?;
        Ok(Self { pool })
    }

    /// Google `sub`로 사용자를 찾거나 만들고, 최근 로그인 시각을 갱신한다.
    pub async fn upsert_user(&self, google_sub: &str) -> anyhow::Result<UserId> {
        let now = now_secs();
        let id = sqlx::query_scalar(
            "INSERT INTO users (google_sub, created_at, last_login_at) VALUES (?1, ?2, ?2)
             ON CONFLICT(google_sub) DO UPDATE SET last_login_at = excluded.last_login_at
             RETURNING id",
        )
        .bind(google_sub)
        .bind(now)
        .fetch_one(&self.pool)
        .await?;
        Ok(id)
    }

    /// 로그인 세션을 만들고 쿠키에 넣을 토큰 원문을 돌려준다. DB에는 해시만 저장한다.
    pub async fn create_session(&self, user_id: UserId, ttl: Duration) -> anyhow::Result<String> {
        self.create_session_as(user_id, ttl, false).await
    }

    /// `is_admin`: 관리자(`EVO_ADMIN_EMAILS`) 로그인으로 만든 세션인지.
    pub async fn create_session_as(
        &self,
        user_id: UserId,
        ttl: Duration,
        is_admin: bool,
    ) -> anyhow::Result<String> {
        let token = random_token()?;
        let now = now_secs();
        sqlx::query(
            "INSERT INTO auth_sessions (token_hash, user_id, created_at, expires_at, is_admin)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )
        .bind(hash_token(&token))
        .bind(user_id)
        .bind(now)
        .bind(now + ttl.as_secs() as i64)
        .bind(is_admin)
        .execute(&self.pool)
        .await?;
        Ok(token)
    }

    /// 유효한(만료되지 않은) 세션 토큰이면 사용자 ID를 돌려준다.
    pub async fn session_user(&self, token: &str) -> anyhow::Result<Option<UserId>> {
        Ok(self.session(token).await?.map(|(id, _)| id))
    }

    /// 유효한 세션이면 (사용자 ID, 관리자 세션 여부).
    pub async fn session(&self, token: &str) -> anyhow::Result<Option<(UserId, bool)>> {
        Ok(sqlx::query_as(
            "SELECT user_id, is_admin FROM auth_sessions WHERE token_hash = ?1 AND expires_at > ?2",
        )
        .bind(hash_token(token))
        .bind(now_secs())
        .fetch_optional(&self.pool)
        .await?)
    }

    // ---------- 사용 신청 ----------

    /// 이 Google 계정의 신청 상태. 신청한 적이 없으면 None.
    pub async fn access_status(&self, google_sub: &str) -> anyhow::Result<Option<AccessStatus>> {
        let s: Option<String> =
            sqlx::query_scalar("SELECT status FROM access_requests WHERE google_sub = ?1")
                .bind(google_sub)
                .fetch_optional(&self.pool)
                .await?;
        s.map(|s| AccessStatus::parse(&s)).transpose()
    }

    /// 이 Google 계정의 신청 메모. 신청한 적이 없으면 None.
    pub async fn access_note(&self, google_sub: &str) -> anyhow::Result<Option<String>> {
        Ok(
            sqlx::query_scalar("SELECT note FROM access_requests WHERE google_sub = ?1")
                .bind(google_sub)
                .fetch_optional(&self.pool)
                .await?,
        )
    }

    /// 사용 신청. 처음이면 대기(pending)로 만들고, 대기 중이면 이메일·메모를 고친다.
    /// 이미 승인·거절된 신청은 바꾸지 않는다. 처리 후 상태를 돌려준다.
    pub async fn submit_access_request(
        &self,
        google_sub: &str,
        email: &str,
        note: &str,
    ) -> anyhow::Result<AccessStatus> {
        sqlx::query(
            "INSERT INTO access_requests (google_sub, email, note, status, created_at)
             VALUES (?1, ?2, ?3, 'pending', ?4)
             ON CONFLICT(google_sub) DO UPDATE SET email = excluded.email, note = excluded.note,
               created_at = excluded.created_at
             WHERE access_requests.status = 'pending'",
        )
        .bind(google_sub)
        .bind(email)
        .bind(note)
        .bind(now_secs())
        .execute(&self.pool)
        .await?;
        self.access_status(google_sub)
            .await?
            .ok_or_else(|| anyhow::anyhow!("신청 저장 후 조회 실패"))
    }

    /// 대기 중인 신청 수
    pub async fn pending_access_requests(&self) -> anyhow::Result<i64> {
        self.count_access_requests(AccessStatus::Pending).await
    }

    /// 상태별 신청 수
    pub async fn count_access_requests(&self, status: AccessStatus) -> anyhow::Result<i64> {
        Ok(
            sqlx::query_scalar("SELECT COUNT(*) FROM access_requests WHERE status = ?1")
                .bind(status.as_str())
                .fetch_one(&self.pool)
                .await?,
        )
    }

    /// 신청 한 건의 상태 (관리 화면에서 처리할 때)
    pub async fn access_request_status(&self, id: i64) -> anyhow::Result<Option<AccessStatus>> {
        let s: Option<String> =
            sqlx::query_scalar("SELECT status FROM access_requests WHERE id = ?1")
                .bind(id)
                .fetch_optional(&self.pool)
                .await?;
        s.map(|s| AccessStatus::parse(&s)).transpose()
    }

    // ---------- 관리자 설정 (app_settings) ----------

    pub async fn app_setting(&self, key: &str) -> anyhow::Result<Option<String>> {
        Ok(
            sqlx::query_scalar("SELECT value FROM app_settings WHERE key = ?1")
                .bind(key)
                .fetch_optional(&self.pool)
                .await?,
        )
    }

    /// 값을 저장한다. None이면 그 설정을 없앤다 (기본값으로 되돌림).
    pub async fn set_app_setting(&self, key: &str, value: Option<&str>) -> anyhow::Result<()> {
        match value {
            Some(v) => {
                sqlx::query(
                    "INSERT INTO app_settings (key, value, updated_at) VALUES (?1, ?2, ?3)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                )
                .bind(key)
                .bind(v)
                .bind(now_secs())
                .execute(&self.pool)
                .await?;
            }
            None => {
                sqlx::query("DELETE FROM app_settings WHERE key = ?1")
                    .bind(key)
                    .execute(&self.pool)
                    .await?;
            }
        }
        Ok(())
    }

    /// 관리 화면용 전체 신청 목록 (대기 중인 것 먼저, 그다음 최근 것부터).
    pub async fn list_access_requests(&self) -> anyhow::Result<Vec<AccessRequest>> {
        let rows: Vec<(i64, String, String, String, i64, Option<i64>)> = sqlx::query_as(
            "SELECT id, email, note, status, created_at, decided_at FROM access_requests
             ORDER BY status = 'pending' DESC, id DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|(id, email, note, status, created_at, decided_at)| {
                Ok(AccessRequest {
                    id,
                    email,
                    note,
                    status: AccessStatus::parse(&status)?,
                    created_at,
                    decided_at,
                })
            })
            .collect()
    }

    /// 신청을 승인하거나 거절한다. 거절(승인 취소 포함)이면 그 계정의 로그인 세션을 모두 지운다.
    /// 해당 신청이 없으면 false.
    pub async fn decide_access_request(&self, id: i64, approve: bool) -> anyhow::Result<bool> {
        let mut tx = self.pool.begin().await?;
        let sub: Option<String> = sqlx::query_scalar(
            "UPDATE access_requests SET status = ?2, decided_at = ?3 WHERE id = ?1 RETURNING google_sub",
        )
        .bind(id)
        .bind(if approve { "approved" } else { "rejected" })
        .bind(now_secs())
        .fetch_optional(&mut *tx)
        .await?;
        let Some(sub) = sub else {
            return Ok(false);
        };
        if !approve {
            sqlx::query(
                "DELETE FROM auth_sessions WHERE user_id IN (SELECT id FROM users WHERE google_sub = ?1)",
            )
            .bind(&sub)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    pub async fn delete_session(&self, token: &str) -> anyhow::Result<()> {
        sqlx::query("DELETE FROM auth_sessions WHERE token_hash = ?1")
            .bind(hash_token(token))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// 사용자 설정. 저장한 적이 없으면 모두 None.
    pub async fn settings(&self, user_id: UserId) -> anyhow::Result<UserSettings> {
        let row: Option<(Option<String>, Option<i64>, Option<f64>)> =
            sqlx::query_as("SELECT model, voice_id, speed FROM user_settings WHERE user_id = ?1")
                .bind(user_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row
            .map(|(model, voice, speed)| UserSettings {
                model,
                voice: voice.map(|v| v as i32),
                speed: speed.map(|s| s as f32),
            })
            .unwrap_or_default())
    }

    /// 사용자 설정을 통째로 저장한다 (값 검증은 호출하는 쪽에서 한다).
    pub async fn save_settings(&self, user_id: UserId, s: &UserSettings) -> anyhow::Result<()> {
        sqlx::query(
            "INSERT INTO user_settings (user_id, model, voice_id, speed, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(user_id) DO UPDATE SET model = excluded.model,
               voice_id = excluded.voice_id, speed = excluded.speed, updated_at = excluded.updated_at",
        )
        .bind(user_id)
        .bind(&s.model)
        .bind(s.voice.map(i64::from))
        .bind(s.speed.map(f64::from))
        .bind(now_secs())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// 모든 로그인 세션 삭제 (관리자용 `revoke-sessions`). 지운 개수를 돌려준다.
    pub async fn delete_all_sessions(&self) -> anyhow::Result<u64> {
        Ok(sqlx::query("DELETE FROM auth_sessions")
            .execute(&self.pool)
            .await?
            .rows_affected())
    }

    pub async fn delete_expired_sessions(&self) -> anyhow::Result<u64> {
        Ok(
            sqlx::query("DELETE FROM auth_sessions WHERE expires_at <= ?1")
                .bind(now_secs())
                .execute(&self.pool)
                .await?
                .rows_affected(),
        )
    }
}

#[async_trait]
impl ConversationStore for Db {
    async fn recent(&self, user_id: UserId, limit: usize) -> anyhow::Result<Vec<ChatMessage>> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT role, content FROM
               (SELECT id, role, content FROM messages WHERE user_id = ?1 ORDER BY id DESC LIMIT ?2)
             ORDER BY id",
        )
        .bind(user_id)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await?;
        let mut msgs: Vec<ChatMessage> = rows
            .into_iter()
            .map(|(role, content)| Ok(ChatMessage::new(parse_role(&role)?, content)))
            .collect::<anyhow::Result<_>>()?;
        // 잘린 경계에서 assistant 메시지로 시작하지 않도록 한다.
        while msgs.first().is_some_and(|m| m.role != Role::User) {
            msgs.remove(0);
        }
        Ok(msgs)
    }

    async fn all(&self, user_id: UserId) -> anyhow::Result<Vec<StoredMessage>> {
        let rows: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT role, content, created_at FROM messages WHERE user_id = ?1 ORDER BY id",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|(role, content, created_at)| {
                Ok(StoredMessage {
                    role: parse_role(&role)?,
                    content,
                    created_at,
                })
            })
            .collect()
    }

    async fn append_turn(
        &self,
        user_id: UserId,
        user: &str,
        assistant: &str,
    ) -> anyhow::Result<()> {
        let now = now_secs();
        let mut tx = self.pool.begin().await?;
        for (role, content) in [("user", user), ("assistant", assistant)] {
            sqlx::query(
                "INSERT INTO messages (user_id, role, content, created_at) VALUES (?1, ?2, ?3, ?4)",
            )
            .bind(user_id)
            .bind(role)
            .bind(content)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

fn parse_role(s: &str) -> anyhow::Result<Role> {
    match s {
        "user" => Ok(Role::User),
        "assistant" => Ok(Role::Assistant),
        other => anyhow::bail!("알 수 없는 메시지 역할: {other}"),
    }
}

/// 암호학적으로 안전한 난수 32바이트 → 16진수 64자
pub fn random_token() -> anyhow::Result<String> {
    let mut buf = [0u8; 32];
    getrandom::fill(&mut buf).map_err(|e| anyhow::anyhow!("난수 생성 실패: {e}"))?;
    Ok(hex(&buf))
}

fn hash_token(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(unix)]
fn restrict_permissions(path: &Path, mode: u32) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .with_context(|| format!("권한 설정 실패: {}", path.display()))
}

#[cfg(not(unix))]
fn restrict_permissions(_: &Path, _: u32) -> anyhow::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn settings_default_empty_then_saved_per_user() {
        let db = Db::open_in_memory().await.unwrap();
        let a = db.upsert_user("a").await.unwrap();
        let b = db.upsert_user("b").await.unwrap();
        assert_eq!(db.settings(a).await.unwrap(), UserSettings::default());
        let s = UserSettings {
            model: Some("gemma4:12b".into()),
            voice: Some(3),
            speed: Some(1.2),
        };
        db.save_settings(a, &s).await.unwrap();
        assert_eq!(db.settings(a).await.unwrap(), s);
        assert_eq!(db.settings(b).await.unwrap(), UserSettings::default());
        // 덮어쓰기 (None = 기본값으로 되돌림)
        let s2 = UserSettings {
            voice: Some(5),
            ..Default::default()
        };
        db.save_settings(a, &s2).await.unwrap();
        assert_eq!(db.settings(a).await.unwrap(), s2);
    }

    #[tokio::test]
    async fn user_upsert_is_idempotent() {
        let db = Db::open_in_memory().await.unwrap();
        let a = db.upsert_user("sub-1").await.unwrap();
        let b = db.upsert_user("sub-1").await.unwrap();
        let c = db.upsert_user("sub-2").await.unwrap();
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[tokio::test]
    async fn sessions_resolve_expire_and_delete() {
        let db = Db::open_in_memory().await.unwrap();
        let uid = db.upsert_user("sub").await.unwrap();
        let token = db
            .create_session(uid, Duration::from_secs(60))
            .await
            .unwrap();
        assert_eq!(token.len(), 64);
        assert_eq!(db.session_user(&token).await.unwrap(), Some(uid));
        assert_eq!(db.session_user("wrong").await.unwrap(), None);

        db.delete_session(&token).await.unwrap();
        assert_eq!(db.session_user(&token).await.unwrap(), None);

        let expired = db.create_session(uid, Duration::ZERO).await.unwrap();
        assert_eq!(db.session_user(&expired).await.unwrap(), None);
        assert_eq!(db.delete_expired_sessions().await.unwrap(), 1);
    }

    #[tokio::test]
    async fn conversation_is_per_user_and_recent_starts_with_user() {
        let db = Db::open_in_memory().await.unwrap();
        let a = db.upsert_user("a").await.unwrap();
        let b = db.upsert_user("b").await.unwrap();
        for i in 0..3 {
            db.append_turn(a, &format!("q{i}"), &format!("a{i}"))
                .await
                .unwrap();
        }
        db.append_turn(b, "bq", "ba").await.unwrap();

        assert_eq!(db.all(a).await.unwrap().len(), 6);
        assert_eq!(db.all(b).await.unwrap().len(), 2);

        // 최근 3개 = a1, q2, a2 → assistant로 시작하므로 a1 제거
        let recent = db.recent(a, 3).await.unwrap();
        assert_eq!(
            recent,
            vec![
                ChatMessage::new(Role::User, "q2"),
                ChatMessage::new(Role::Assistant, "a2"),
            ]
        );
        assert_eq!(db.recent(a, 4).await.unwrap().len(), 4);
    }

    #[tokio::test]
    async fn file_db_persists_and_is_private() {
        let dir = std::env::temp_dir().join(format!("evo-db-test-{}", random_token().unwrap()));
        let path = dir.join("test.db");
        {
            let db = Db::open(&path).await.unwrap();
            let uid = db.upsert_user("sub").await.unwrap();
            db.append_turn(uid, "질문", "답변").await.unwrap();
        }
        let db = Db::open(&path).await.unwrap();
        let uid = db.upsert_user("sub").await.unwrap();
        assert_eq!(db.all(uid).await.unwrap()[0].content, "질문");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&dir), 0o700);
            assert_eq!(mode(&path), 0o600);
        }
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }
}
