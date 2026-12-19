use std::collections::BTreeMap;

use crate::{hash_secret_token, Database};
use anyhow::{anyhow, ensure, Result};
use chrono::Utc;
use helm_core::{
    ApiKeyRecord, ApiKeyScope, LinkedSsoIdentity, PendingSsoAssignment, SsoProviderKind,
    SsoProviderStoredConfig, UserLoginMethodsView, UserRecord, UserRole,
};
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
        let Some(view) = self.detailed_login_methods(id).await? else {
            return Ok(None);
        };
        let providers: Vec<serde_json::Value> = view
            .providers
            .iter()
            .map(|p| {
                serde_json::json!({
                    "providerId": p.provider_id,
                    "issuer": p.issuer,
                    "email": p.email,
                })
            })
            .collect();
        let mut obj = serde_json::Map::new();
        obj.insert("password".to_string(), serde_json::json!(view.password));
        obj.insert("providers".to_string(), serde_json::Value::Array(providers));
        if view.sso_only {
            obj.insert("ssoOnly".to_string(), serde_json::json!(true));
        }
        if view.must_change_password {
            obj.insert("mustChangePassword".to_string(), serde_json::json!(true));
        }
        if !view.pending_providers.is_empty() {
            obj.insert(
                "pendingProviders".to_string(),
                serde_json::to_value(&view.pending_providers)?,
            );
        }
        Ok(Some(serde_json::Value::Object(obj)))
    }

    pub async fn detailed_login_methods(&self, id: &str) -> Result<Option<UserLoginMethodsView>> {
        let user_row = sqlx::query(
            "SELECT role, password_hash, must_change_password, sso_only FROM users WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(user_row) = user_row else {
            return Ok(None);
        };
        let role: String = user_row.get("role");
        let password_hash: String = user_row.get("password_hash");
        let has_password = password_hash != "!oidc-only";
        let must_change_password = user_row
            .try_get::<i64, _>("must_change_password")
            .map(|v| v != 0)
            .unwrap_or(false);
        let sso_only = user_row
            .try_get::<i64, _>("sso_only")
            .map(|v| v != 0)
            .unwrap_or(false);

        let linked_rows = sqlx::query(
            "SELECT COALESCE(provider_id, 'oidc') AS provider_id, issuer, email FROM oidc_identities WHERE user_id = ? ORDER BY issuer ASC",
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await?;
        let providers: Vec<LinkedSsoIdentity> = linked_rows
            .into_iter()
            .map(|r| LinkedSsoIdentity {
                provider_id: r.get("provider_id"),
                issuer: r.get("issuer"),
                email: r.get("email"),
            })
            .collect();

        let pending_rows = sqlx::query(
            "SELECT provider_id, email_lower FROM sso_pending_links WHERE user_id = ? ORDER BY provider_id ASC, email_lower ASC",
        )
        .bind(id)
        .fetch_all(&self.pool)
        .await?;
        let pending_providers: Vec<PendingSsoAssignment> = pending_rows
            .into_iter()
            .map(|r| PendingSsoAssignment {
                provider_id: r.get("provider_id"),
                email: r.get("email_lower"),
            })
            .collect();

        let can_disable_password = if !has_password || providers.is_empty() {
            false
        } else if role.eq_ignore_ascii_case("admin") {
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM users WHERE id <> ? AND LOWER(role) = 'admin' AND password_hash <> '!oidc-only')",
            )
            .bind(id)
            .fetch_one(&self.pool)
            .await?
        } else {
            true
        };

        Ok(Some(UserLoginMethodsView {
            password: has_password,
            sso_only,
            must_change_password,
            can_disable_password,
            providers,
            pending_providers,
        }))
    }

    // ─── Multi-provider SSO Configuration Storage ────────────────────────────

    pub async fn get_sso_providers_stored(&self) -> Result<BTreeMap<String, SsoProviderStoredConfig>> {
        let mut map: BTreeMap<String, SsoProviderStoredConfig> = match self
            .get_setting("sso_providers")
            .await?
        {
            Some(val) => serde_json::from_value(val).unwrap_or_default(),
            None => BTreeMap::new(),
        };

        // Ensure built-in provider slots exist.
        for (id, kind) in [
            ("google", SsoProviderKind::Google),
            ("entra", SsoProviderKind::Entra),
            ("github", SsoProviderKind::Github),
            ("oidc", SsoProviderKind::Oidc),
        ] {
            map.entry(id.to_string())
                .or_insert_with(|| SsoProviderStoredConfig::default_for(id, kind));
        }

        // Mirror legacy `oidc_config` into `"oidc"` if `oidc` hasn't been explicitly stored in `sso_providers`.
        let has_explicit_oidc_in_map = self
            .get_setting("sso_providers")
            .await?
            .and_then(|v| v.as_object().map(|o| o.contains_key("oidc")))
            .unwrap_or(false);
        if !has_explicit_oidc_in_map {
            let legacy = self.get_oidc_config().await?;
            map.insert(
                "oidc".to_string(),
                SsoProviderStoredConfig::from_legacy_oidc(&legacy),
            );
        }

        Ok(map)
    }

    pub async fn set_sso_provider_stored(&self, cfg: &SsoProviderStoredConfig) -> Result<()> {
        let mut map = self.get_sso_providers_stored().await?;
        map.insert(cfg.id.clone(), cfg.clone());
        let val = serde_json::to_value(&map)?;
        self.set_setting("sso_providers", &val).await?;
        if cfg.id == "oidc" {
            let legacy = cfg.to_legacy_oidc();
            let legacy_val = serde_json::to_value(&legacy)?;
            self.set_setting("oidc_config", &legacy_val).await?;
        }
        Ok(())
    }

    // ─── Account Linking, Unlinking & Per-User Login Methods ─────────────────

    pub async fn link_sso_identity(
        &self,
        user_id: &str,
        provider_id: &str,
        issuer: &str,
        subject: &str,
        email: Option<&str>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let user_exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE id = ?)")
                .bind(user_id)
                .fetch_one(&mut *tx)
                .await?;
        ensure!(user_exists, "User not found");

        let existing_owner: Option<String> = sqlx::query_scalar(
            "SELECT user_id FROM oidc_identities WHERE issuer = ? AND subject = ?",
        )
        .bind(issuer)
        .bind(subject)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(owner) = existing_owner {
            ensure!(
                owner == user_id,
                "This external SSO identity is already linked to another Helm account"
            );
            sqlx::query(
                "UPDATE oidc_identities SET provider_id = ?, email = ?, updated_at = ? WHERE issuer = ? AND subject = ?",
            )
            .bind(provider_id)
            .bind(email)
            .bind(&now)
            .bind(issuer)
            .bind(subject)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                r#"
                INSERT INTO oidc_identities (issuer, subject, provider_id, user_id, email, created_at, updated_at)
                VALUES (?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(issuer)
            .bind(subject)
            .bind(provider_id)
            .bind(user_id)
            .bind(email)
            .bind(&now)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }

        // Clean up any fulfilled pending assignment for this user & provider.
        sqlx::query("DELETE FROM sso_pending_links WHERE user_id = ? AND LOWER(provider_id) = LOWER(?)")
            .bind(user_id)
            .bind(provider_id)
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;
        Ok(())
    }

    /// Detach a linked SSO identity or pending assignment while strictly protecting the user's
    /// last remaining sign-in method.
    pub async fn unlink_sso_identity(
        &self,
        user_id: &str,
        provider_or_issuer: &str,
    ) -> Result<bool> {
        let key = provider_or_issuer.trim();
        ensure!(!key.is_empty(), "Provider identifier is required");
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let pw_hash: Option<String> =
            sqlx::query_scalar("SELECT password_hash FROM users WHERE id = ?")
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(pw_hash) = pw_hash else {
            tx.rollback().await?;
            return Ok(false);
        };
        let has_local = pw_hash != "!oidc-only";

        let matched_linked: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM oidc_identities WHERE user_id = ? AND (LOWER(COALESCE(provider_id, 'oidc')) = LOWER(?) OR issuer = ?)",
        )
        .bind(user_id)
        .bind(key)
        .bind(key)
        .fetch_one(&mut *tx)
        .await?;
        let matched_pending: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sso_pending_links WHERE user_id = ? AND LOWER(provider_id) = LOWER(?)",
        )
        .bind(user_id)
        .bind(key)
        .fetch_one(&mut *tx)
        .await?;

        if matched_linked == 0 && matched_pending == 0 {
            tx.rollback().await?;
            return Ok(false);
        }

        let remaining_linked: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM oidc_identities WHERE user_id = ? AND NOT (LOWER(COALESCE(provider_id, 'oidc')) = LOWER(?) OR issuer = ?)",
        )
        .bind(user_id)
        .bind(key)
        .bind(key)
        .fetch_one(&mut *tx)
        .await?;
        let remaining_pending: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sso_pending_links WHERE user_id = ? AND LOWER(provider_id) <> LOWER(?)",
        )
        .bind(user_id)
        .bind(key)
        .fetch_one(&mut *tx)
        .await?;

        if matched_linked > 0 {
            ensure!(
                has_local || remaining_linked > 0,
                "Cannot unlink the last remaining sign-in method; enable local password or link another provider first"
            );
        } else {
            ensure!(
                has_local || remaining_linked > 0 || remaining_pending > 0,
                "Cannot remove the last remaining sign-in method for this account"
            );
        }

        sqlx::query(
            "DELETE FROM oidc_identities WHERE user_id = ? AND (LOWER(COALESCE(provider_id, 'oidc')) = LOWER(?) OR issuer = ?)",
        )
        .bind(user_id)
        .bind(key)
        .bind(key)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM sso_pending_links WHERE user_id = ? AND LOWER(provider_id) = LOWER(?)",
        )
        .bind(user_id)
        .bind(key)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM user_sessions WHERE user_id = ? AND auth_method = 'sso' AND LOWER(COALESCE(auth_provider, '')) = LOWER(?)",
        )
        .bind(user_id)
        .bind(key)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(true)
    }

    pub async fn disable_user_password_login(&self, user_id: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let row = sqlx::query("SELECT role, password_hash FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(row) = row else {
            return Err(anyhow!("User not found"));
        };
        let role: String = row.get("role");
        let pw_hash: String = row.get("password_hash");
        if pw_hash == "!oidc-only" {
            tx.commit().await?;
            return Ok(());
        }
        let linked_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM oidc_identities WHERE user_id = ?")
                .bind(user_id)
                .fetch_one(&mut *tx)
                .await?;
        ensure!(
            linked_count > 0,
            "Link at least one SSO provider before disabling local password login"
        );
        if role.eq_ignore_ascii_case("admin") {
            let another_local_admin: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM users WHERE id <> ? AND LOWER(role) = 'admin' AND password_hash <> '!oidc-only')",
            )
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await?;
            ensure!(
                another_local_admin,
                "Keep at least one administrator with local password login enabled"
            );
        }
        sqlx::query(
            "UPDATE users SET password_hash = '!oidc-only', must_change_password = 0, updated_at = ? WHERE id = ?",
        )
        .bind(&now)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM user_sessions WHERE user_id = ? AND auth_method = 'password'",
        )
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn enable_user_password_login(
        &self,
        user_id: &str,
        password_hash: &str,
        admin_override: bool,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let row = sqlx::query("SELECT sso_only FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(row) = row else {
            return Err(anyhow!("User not found"));
        };
        let sso_only = row.get::<i64, _>("sso_only") != 0;
        if !admin_override && sso_only {
            return Err(anyhow!(
                "This account is restricted to SSO-only sign-in by an administrator"
            ));
        }
        sqlx::query(
            "UPDATE users SET password_hash = ?, must_change_password = 0, sso_only = CASE WHEN ? THEN 0 ELSE sso_only END, updated_at = ? WHERE id = ?",
        )
        .bind(password_hash)
        .bind(admin_override)
        .bind(&now)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn create_user_with_login_methods(
        &self,
        username: &str,
        password_hash: Option<&str>,
        role: UserRole,
        sso_only: bool,
        sso_assignments: &[(String, String)],
    ) -> Result<UserRecord> {
        let effective_hash = if sso_only {
            "!oidc-only"
        } else {
            password_hash.unwrap_or("!oidc-only")
        };
        let has_local = effective_hash != "!oidc-only";
        ensure!(
            has_local || !sso_assignments.is_empty(),
            "Account must have a local password or at least one assigned SSO provider"
        );

        let now = Utc::now().to_rfc3339();
        let id = Uuid::new_v4().to_string();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query(
            r#"
            INSERT INTO users (id, username, password_hash, role, created_at, updated_at, must_change_password, sso_only)
            VALUES (?, ?, ?, ?, ?, ?, 0, ?)
            "#,
        )
        .bind(&id)
        .bind(username)
        .bind(effective_hash)
        .bind(role.as_str())
        .bind(&now)
        .bind(&now)
        .bind(if sso_only { 1i64 } else { 0i64 })
        .execute(&mut *tx)
        .await?;

        for (provider_id, email) in sso_assignments {
            let pid = provider_id.trim().to_ascii_lowercase();
            let em = email.trim().to_ascii_lowercase();
            ensure!(
                !pid.is_empty() && em.contains('@'),
                "SSO assignment requires a valid provider ID and email address"
            );
            let existing: Option<String> = sqlx::query_scalar(
                "SELECT user_id FROM sso_pending_links WHERE provider_id = ? AND email_lower = ?",
            )
            .bind(&pid)
            .bind(&em)
            .fetch_optional(&mut *tx)
            .await?;
            ensure!(
                existing.is_none(),
                "Provider '{}' email '{}' is already assigned to another account",
                pid,
                em
            );
            sqlx::query(
                "INSERT INTO sso_pending_links (provider_id, email_lower, user_id, created_at) VALUES (?, ?, ?, ?)",
            )
            .bind(&pid)
            .bind(&em)
            .bind(&id)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok(UserRecord {
            id,
            username: username.to_string(),
            role,
            created_at: now.clone(),
            updated_at: now,
            last_login_at: None,
            must_change_password: false,
            sso_only,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_user_login_methods_admin(
        &self,
        user_id: &str,
        password_login_enabled: Option<bool>,
        new_password_hash: Option<&str>,
        sso_only: Option<bool>,
        assign_providers: &[(String, String)],
        remove_providers: &[String],
    ) -> Result<Option<UserLoginMethodsView>> {
        let now = Utc::now().to_rfc3339();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let row = sqlx::query("SELECT role, password_hash, sso_only FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(row) = row else {
            tx.rollback().await?;
            return Ok(None);
        };
        let role: String = row.get("role");
        let old_hash: String = row.get("password_hash");
        let old_had_local = old_hash != "!oidc-only";
        let old_sso_only = row.get::<i64, _>("sso_only") != 0;

        // 1. Apply provider removals first
        for rem in remove_providers {
            let key = rem.trim();
            if key.is_empty() {
                continue;
            }
            sqlx::query(
                "DELETE FROM oidc_identities WHERE user_id = ? AND (LOWER(COALESCE(provider_id, 'oidc')) = LOWER(?) OR issuer = ?)",
            )
            .bind(user_id)
            .bind(key)
            .bind(key)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "DELETE FROM sso_pending_links WHERE user_id = ? AND LOWER(provider_id) = LOWER(?)",
            )
            .bind(user_id)
            .bind(key)
            .execute(&mut *tx)
            .await?;
        }

        // 2. Apply pending provider email assignments
        for (provider_id, email) in assign_providers {
            let pid = provider_id.trim().to_ascii_lowercase();
            let em = email.trim().to_ascii_lowercase();
            ensure!(
                !pid.is_empty() && em.contains('@'),
                "SSO assignment requires a valid provider ID and email address"
            );
            let conflict: Option<String> = sqlx::query_scalar(
                "SELECT user_id FROM sso_pending_links WHERE provider_id = ? AND email_lower = ?",
            )
            .bind(&pid)
            .bind(&em)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some(owner) = conflict {
                ensure!(
                    owner == user_id,
                    "Provider '{}' email '{}' is already assigned to another account",
                    pid,
                    em
                );
            } else {
                // Replace any previous pending email for the same user + provider
                sqlx::query(
                    "DELETE FROM sso_pending_links WHERE user_id = ? AND provider_id = ?",
                )
                .bind(user_id)
                .bind(&pid)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "INSERT INTO sso_pending_links (provider_id, email_lower, user_id, created_at) VALUES (?, ?, ?, ?)",
                )
                .bind(&pid)
                .bind(&em)
                .bind(user_id)
                .bind(&now)
                .execute(&mut *tx)
                .await?;
            }
        }

        // 3. Determine target sso_only & password_hash
        let next_sso_only = sso_only.unwrap_or(old_sso_only);
        if next_sso_only && password_login_enabled == Some(true) {
            return Err(anyhow!(
                "Cannot simultaneously enforce SSO-only and enable local password login"
            ));
        }
        let next_hash = if next_sso_only || password_login_enabled == Some(false) {
            "!oidc-only".to_string()
        } else if password_login_enabled == Some(true) {
            if old_had_local && new_password_hash.is_none() {
                old_hash.clone()
            } else if let Some(h) = new_password_hash {
                h.to_string()
            } else {
                return Err(anyhow!(
                    "Provide a new password when re-enabling local password login"
                ));
            }
        } else {
            old_hash.clone()
        };
        let next_has_local = next_hash != "!oidc-only";

        // 4. Enforce invariants before commit
        let linked_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM oidc_identities WHERE user_id = ?")
                .bind(user_id)
                .fetch_one(&mut *tx)
                .await?;
        let pending_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM sso_pending_links WHERE user_id = ?")
                .bind(user_id)
                .fetch_one(&mut *tx)
                .await?;
        ensure!(
            next_has_local || linked_count > 0 || pending_count > 0,
            "Account must retain at least one sign-in method (local password or SSO provider)"
        );

        if old_had_local && !next_has_local && role.eq_ignore_ascii_case("admin") {
            let another_local_admin: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM users WHERE id <> ? AND LOWER(role) = 'admin' AND password_hash <> '!oidc-only')",
            )
            .bind(user_id)
            .fetch_one(&mut *tx)
            .await?;
            ensure!(
                another_local_admin,
                "Keep at least one administrator with local password login enabled"
            );
        }

        sqlx::query(
            "UPDATE users SET password_hash = ?, sso_only = ?, must_change_password = CASE WHEN ? THEN 0 ELSE must_change_password END, updated_at = ? WHERE id = ?",
        )
        .bind(&next_hash)
        .bind(if next_sso_only { 1i64 } else { 0i64 })
        .bind(!next_has_local || new_password_hash.is_some())
        .bind(&now)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;

        if !next_has_local {
            sqlx::query(
                "DELETE FROM user_sessions WHERE user_id = ? AND auth_method = 'password'",
            )
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        self.detailed_login_methods(user_id).await
    }

    /// Resolve an existing SSO identity, fulfill an admin-created pending provider email assignment
    /// (requires a verified email from the provider), or auto-provision a new SSO-only user.
    #[allow(clippy::too_many_arguments)]
    pub async fn resolve_or_provision_sso_user(
        &self,
        provider_id: &str,
        issuer: &str,
        subject: &str,
        preferred_username: &str,
        email: Option<&str>,
        email_is_verified: bool,
        mapped_role: UserRole,
        auto_provision: bool,
        sync_role_on_login: bool,
    ) -> Result<Option<UserRecord>> {
        let now = Utc::now().to_rfc3339();
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        // 1. Exact (issuer, subject) lookup
        let existing_link: Option<String> = sqlx::query_scalar(
            "SELECT user_id FROM oidc_identities WHERE issuer = ? AND subject = ?",
        )
        .bind(issuer)
        .bind(subject)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some(user_id) = existing_link {
            let row = sqlx::query("SELECT * FROM users WHERE id = ?")
                .bind(&user_id)
                .fetch_optional(&mut *tx)
                .await?;
            if let Some(r) = row {
                let mut user = super::phase4::row_to_user_with_password(&r)?.user;
                let mut final_role = user.role;
                if sync_role_on_login && user.role != mapped_role {
                    let allow_change =
                        if user.role == UserRole::Admin && mapped_role != UserRole::Admin {
                            let admin_count: i64 = sqlx::query_scalar(
                                "SELECT COUNT(*) FROM users WHERE role = 'admin'",
                            )
                            .fetch_one(&mut *tx)
                            .await?;
                            admin_count > 1
                        } else {
                            true
                        };
                    if allow_change {
                        final_role = mapped_role;
                    }
                }
                sqlx::query(
                    "UPDATE users SET role = ?, last_login_at = ?, updated_at = ? WHERE id = ?",
                )
                .bind(final_role.as_str())
                .bind(&now)
                .bind(&now)
                .bind(&user_id)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE oidc_identities SET provider_id = ?, email = ?, updated_at = ? WHERE issuer = ? AND subject = ?",
                )
                .bind(provider_id)
                .bind(email)
                .bind(&now)
                .bind(issuer)
                .bind(subject)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                user.role = final_role;
                user.last_login_at = Some(now.clone());
                user.updated_at = now;
                return Ok(Some(user));
            }
        }

        // 2. Fulfill admin-assigned pending email linkage ONLY when provider verified the email
        if email_is_verified {
            if let Some(em) = email.map(str::trim).filter(|s| !s.is_empty()) {
                let em_lower = em.to_ascii_lowercase();
                let pending_user_id: Option<String> = sqlx::query_scalar(
                    "SELECT user_id FROM sso_pending_links WHERE LOWER(provider_id) = LOWER(?) AND email_lower = ?",
                )
                .bind(provider_id)
                .bind(&em_lower)
                .fetch_optional(&mut *tx)
                .await?;

                if let Some(user_id) = pending_user_id {
                    if let Some(r) = sqlx::query("SELECT * FROM users WHERE id = ?")
                        .bind(&user_id)
                        .fetch_optional(&mut *tx)
                        .await?
                    {
                        let mut user = super::phase4::row_to_user_with_password(&r)?.user;
                        sqlx::query(
                            r#"
                            INSERT INTO oidc_identities (issuer, subject, provider_id, user_id, email, created_at, updated_at)
                            VALUES (?, ?, ?, ?, ?, ?, ?)
                            "#,
                        )
                        .bind(issuer)
                        .bind(subject)
                        .bind(provider_id)
                        .bind(&user_id)
                        .bind(email)
                        .bind(&now)
                        .bind(&now)
                        .execute(&mut *tx)
                        .await?;
                        sqlx::query(
                            "DELETE FROM sso_pending_links WHERE LOWER(provider_id) = LOWER(?) AND email_lower = ?",
                        )
                        .bind(provider_id)
                        .bind(&em_lower)
                        .execute(&mut *tx)
                        .await?;
                        sqlx::query(
                            "UPDATE users SET last_login_at = ?, updated_at = ? WHERE id = ?",
                        )
                        .bind(&now)
                        .bind(&now)
                        .bind(&user_id)
                        .execute(&mut *tx)
                        .await?;
                        tx.commit().await?;
                        user.last_login_at = Some(now.clone());
                        user.updated_at = now;
                        return Ok(Some(user));
                    }
                }
            }
        }

        // 3. Auto-provision a new SSO-only user when permitted
        if !auto_provision {
            tx.rollback().await?;
            return Ok(None);
        }

        let mut base: String = preferred_username
            .trim()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if base.len() < 3 {
            base = format!("sso_{}", &Uuid::new_v4().simple().to_string()[..8]);
        }
        if base.len() > 48 {
            base.truncate(48);
        }

        let mut candidate = base.clone();
        let mut attempt = 0u32;
        loop {
            let taken: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE LOWER(username) = LOWER(?)")
                    .bind(&candidate)
                    .fetch_one(&mut *tx)
                    .await?;
            if taken == 0 {
                break;
            }
            attempt += 1;
            if attempt == 1 {
                candidate = format!("{base}-sso");
            } else if attempt <= 5 {
                candidate = format!("{base}-sso-{attempt}");
            } else {
                candidate = format!(
                    "{}-{}",
                    &base[..base.len().min(40)],
                    &Uuid::new_v4().simple().to_string()[..8]
                );
                break;
            }
        }

        let user_id = Uuid::new_v4().to_string();
        sqlx::query(
            r#"
            INSERT INTO users (id, username, password_hash, role, created_at, updated_at, last_login_at, must_change_password, sso_only)
            VALUES (?, ?, '!oidc-only', ?, ?, ?, ?, 0, 0)
            "#,
        )
        .bind(&user_id)
        .bind(&candidate)
        .bind(mapped_role.as_str())
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            r#"
            INSERT INTO oidc_identities (issuer, subject, provider_id, user_id, email, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(issuer)
        .bind(subject)
        .bind(provider_id)
        .bind(&user_id)
        .bind(email)
        .bind(&now)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(Some(UserRecord {
            id: user_id,
            username: candidate,
            role: mapped_role,
            created_at: now.clone(),
            updated_at: now.clone(),
            last_login_at: Some(now),
            must_change_password: false,
            sso_only: false,
        }))
    }
}
