use crate::{hash_secret_token, Database};
use anyhow::{anyhow, ensure, Result};
use chrono::Utc;
use helm_core::{ApiKeyRecord, ApiKeyScope, UserRecord, UserRole};
use sqlx::Row;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct SessionAuthRecord {
    pub user: UserRecord,
    pub auth_method: String,
    pub auth_provider: Option<String>,
}

pub fn is_reserved_internal_key_name(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "internal-node"
            | "helm-internal"
            | "helm-internal-node"
            | "embedded-node"
            | "node-internal"
            | "internal"
            | "system-internal"
    ) || lower.starts_with("internal:")
        || lower.starts_with("system:")
        || lower.starts_with("helm-internal:")
}

pub(crate) fn key_label(raw: &str) -> Result<&str> {
    let name = raw.trim();
    ensure!(
        !name.is_empty() && name.chars().count() <= 100 && !name.chars().any(char::is_control),
        "Use 1 to 100 printable characters for the API key name"
    );
    ensure!(
        !is_reserved_internal_key_name(name),
        "API key name '{}' is reserved for internal node credentials",
        name
    );
    Ok(name)
}

impl Database {
    /// The uniqueness check and write share one SQLite statement. Existing
    /// duplicate labels from previous versions can still be renamed by ID.
    pub async fn rename_api_key(&self, id: &str, name: &str) -> Result<Option<ApiKeyRecord>> {
        let name = key_label(name)?;
        let existing = sqlx::query("SELECT name, env_managed FROM api_keys WHERE id=?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        let Some(existing_row) = existing else {
            return Ok(None);
        };
        let existing_name: String = existing_row.get("name");
        ensure!(
            !is_reserved_internal_key_name(&existing_name),
            "Internal node API keys cannot be renamed"
        );
        ensure!(
            existing_row.get::<i64, _>("env_managed") == 0,
            "Environment-managed API keys cannot be renamed while configured via HELM_API_KEY"
        );
        let row = sqlx::query(
            "UPDATE api_keys SET name=?1 WHERE id=?2 AND env_managed=0 AND NOT EXISTS
            (SELECT 1 FROM api_keys WHERE id<>?2 AND trim(name)=?1 COLLATE NOCASE)
            RETURNING *",
        )
        .bind(name)
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        if row.is_none() {
            let exists: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM api_keys WHERE id=?)")
                    .bind(id)
                    .fetch_one(&self.pool)
                    .await?;
            ensure!(!exists, "An API key already has this name");
        }
        row.as_ref().map(super::phase4::row_to_api_key).transpose()
    }

    pub async fn upsert_startup_api_key(
        &self,
        name: &str,
        raw_key: &str,
        scope: ApiKeyScope,
    ) -> Result<ApiKeyRecord> {
        let name = key_label(name)?;
        let trimmed_key = raw_key.trim();
        ensure!(
            trimmed_key.len() >= 16,
            "HELM_API_KEY must be at least 16 characters"
        );
        let key_hash = hash_secret_token(trimmed_key);
        let key_prefix: String = trimmed_key.chars().take(14).collect();
        let now = Utc::now().to_rfc3339();

        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        // 1. If a key with the exact hash already exists, ensure it's active and env_managed.
        if let Some(row) = sqlx::query("SELECT * FROM api_keys WHERE key_hash = ?")
            .bind(&key_hash)
            .fetch_optional(&mut *tx)
            .await?
        {
            let id: String = row.get("id");
            sqlx::query(
                "UPDATE api_keys SET scope = ?, revoked = 0, expires_at = NULL, env_managed = 1 WHERE id = ?",
            )
            .bind(scope.as_str())
            .bind(&id)
            .execute(&mut *tx)
            .await?;
            let updated = sqlx::query("SELECT * FROM api_keys WHERE id = ?")
                .bind(&id)
                .fetch_one(&mut *tx)
                .await?;
            tx.commit().await?;
            return super::phase4::row_to_api_key(&updated);
        }

        // 2. If a previous env-managed key exists with this name, rotate its hash in place.
        if let Some(row) =
            sqlx::query("SELECT id FROM api_keys WHERE trim(name) = ? COLLATE NOCASE")
                .bind(name)
                .fetch_optional(&mut *tx)
                .await?
        {
            let id: String = row.get("id");
            sqlx::query(
                "UPDATE api_keys SET key_prefix = ?, key_hash = ?, scope = ?, revoked = 0, expires_at = NULL, env_managed = 1 WHERE id = ?",
            )
            .bind(&key_prefix)
            .bind(&key_hash)
            .bind(scope.as_str())
            .bind(&id)
            .execute(&mut *tx)
            .await?;
            let updated = sqlx::query("SELECT * FROM api_keys WHERE id = ?")
                .bind(&id)
                .fetch_one(&mut *tx)
                .await?;
            tx.commit().await?;
            return super::phase4::row_to_api_key(&updated);
        }

        // 3. Insert a new startup API key record (only SHA-256 hash stored).
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            r#"
            INSERT INTO api_keys (
                id, name, key_prefix, key_hash, scope, created_by,
                expires_at, revoked, created_at, env_managed
            ) VALUES (?, ?, ?, ?, ?, NULL, NULL, 0, ?, 1)
            "#,
        )
        .bind(&id)
        .bind(name)
        .bind(&key_prefix)
        .bind(&key_hash)
        .bind(scope.as_str())
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        let inserted = sqlx::query("SELECT * FROM api_keys WHERE id = ?")
            .bind(&id)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        super::phase4::row_to_api_key(&inserted)
    }

    pub async fn clear_env_managed_api_keys(&self, keep_key_hash: Option<&str>) -> Result<()> {
        if let Some(keep) = keep_key_hash {
            sqlx::query("UPDATE api_keys SET env_managed = 0 WHERE env_managed = 1 AND key_hash != ?")
                .bind(keep)
                .execute(&self.pool)
                .await?;
        } else {
            sqlx::query("UPDATE api_keys SET env_managed = 0 WHERE env_managed = 1")
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }

    pub async fn revoke_all_sessions(&self) -> Result<u64> {
        let res = sqlx::query("DELETE FROM user_sessions")
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected())
    }

    /// Administratively reset a user's local password, optionally forcing a password change on
    /// next sign-in, and revoking all existing sessions for that account atomically.
    pub async fn reset_user_password(
        &self,
        user_id: &str,
        password_hash: &str,
        must_change_password: bool,
    ) -> Result<Option<UserRecord>> {
        let now = Utc::now().to_rfc3339();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let existing = sqlx::query("SELECT sso_only FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(row) = existing else {
            tx.rollback().await?;
            return Ok(None);
        };
        if row.get::<i64, _>("sso_only") != 0 {
            tx.rollback().await?;
            return Err(anyhow!(
                "Cannot reset local password for an SSO-only account; disable SSO-only restriction first"
            ));
        }
        sqlx::query(
            "UPDATE users SET password_hash = ?, must_change_password = ?, updated_at = ? WHERE id = ?",
        )
        .bind(password_hash)
        .bind(if must_change_password { 1i64 } else { 0i64 })
        .bind(&now)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM user_sessions WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        let updated = sqlx::query("SELECT * FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await?;
        let user = super::phase4::row_to_user_with_password(&updated)?.user;
        tx.commit().await?;
        Ok(Some(user))
    }

    /// Recover a forgotten administrator password at startup without modifying media or libraries.
    /// Targets `preferred_username` if found, otherwise the oldest existing admin user, or creates
    /// a new admin account if no users exist yet. Always revokes existing sessions for that user.
    pub async fn recover_admin_password(
        &self,
        preferred_username: Option<&str>,
        password_hash: &str,
    ) -> Result<UserRecord> {
        let now = Utc::now().to_rfc3339();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let target_id: Option<String> = if let Some(uname) = preferred_username
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            sqlx::query_scalar("SELECT id FROM users WHERE LOWER(username) = LOWER(?)")
                .bind(uname)
                .fetch_optional(&mut *tx)
                .await?
        } else {
            None
        };

        let target_id = match target_id {
            Some(id) => Some(id),
            None => {
                sqlx::query_scalar(
                    "SELECT id FROM users WHERE LOWER(role) = 'admin' ORDER BY created_at ASC LIMIT 1",
                )
                .fetch_optional(&mut *tx)
                .await?
            }
        };

        let user_id = if let Some(id) = target_id {
            sqlx::query(
                "UPDATE users SET role = 'admin', password_hash = ?, must_change_password = 0, sso_only = 0, updated_at = ? WHERE id = ?",
            )
            .bind(password_hash)
            .bind(&now)
            .bind(&id)
            .execute(&mut *tx)
            .await?;
            sqlx::query("DELETE FROM user_sessions WHERE user_id = ?")
                .bind(&id)
                .execute(&mut *tx)
                .await?;
            id
        } else {
            let username = preferred_username
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("admin");
            let id = Uuid::new_v4().to_string();
            sqlx::query(
                r#"
                INSERT INTO users (id, username, password_hash, role, created_at, updated_at, last_login_at, must_change_password, sso_only)
                VALUES (?, ?, ?, 'admin', ?, ?, NULL, 0, 0)
                "#,
            )
            .bind(&id)
            .bind(username)
            .bind(password_hash)
            .bind(&now)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                r#"
                INSERT INTO settings (key, value_json, updated_at) VALUES ('auth_enabled', 'true', ?)
                ON CONFLICT(key) DO NOTHING
                "#,
            )
            .bind(&now)
            .execute(&mut *tx)
            .await?;
            id
        };

        let row = sqlx::query("SELECT * FROM users WHERE id = ?")
            .bind(&user_id)
            .fetch_one(&mut *tx)
            .await?;
        let user = super::phase4::row_to_user_with_password(&row)?.user;
        tx.commit().await?;
        Ok(user)
    }

    pub async fn set_user_role(&self, id: &str, role: UserRole) -> Result<Option<UserRecord>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let row = sqlx::query("SELECT role,password_hash FROM users WHERE id=?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(row) = row else { return Ok(None) };
        let old: String = row.get("role");
        if old != role.as_str() {
            if old == "admin" {
                let local = row.get::<String, _>("password_hash") != "!oidc-only";
                let another: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM users
                    WHERE id<>? AND role='admin' AND (NOT ? OR password_hash <> '!oidc-only'))",
                )
                .bind(id)
                .bind(local)
                .fetch_one(&mut *tx)
                .await?;
                ensure!(
                    another,
                    "Keep at least one administrator with the same login fallback"
                );
            }
            sqlx::query("UPDATE users SET role=?,updated_at=? WHERE id=?")
                .bind(role.as_str())
                .bind(Utc::now().to_rfc3339())
                .bind(id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM user_sessions WHERE user_id=?")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        let row = sqlx::query("SELECT * FROM users WHERE id=?")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        let user = super::phase4::row_to_user_with_password(&row)?.user;
        tx.commit().await?;
        Ok(Some(user))
    }

    pub async fn login_methods(&self, id: &str) -> Result<Option<serde_json::Value>> {
        let rows = sqlx::query("SELECT u.password_hash != '!oidc-only' AS local, o.issuer, o.email
            FROM users u LEFT JOIN oidc_identities o ON u.id=o.user_id WHERE u.id=? ORDER BY o.issuer")
            .bind(id).fetch_all(&self.pool).await?;
        let Some(user) = rows.first() else {
            return Ok(None);
        };
        let providers: Vec<_> = rows
            .iter()
            .filter_map(|r| {
                let issuer = r.get::<Option<String>, _>("issuer")?;
                Some(
                    serde_json::json!({"issuer":issuer,"email":r.get::<Option<String>,_>("email")}),
                )
            })
            .collect();
        Ok(Some(
            serde_json::json!({"password":user.get::<bool,_>("local"), "providers":providers}),
        ))
    }
}
