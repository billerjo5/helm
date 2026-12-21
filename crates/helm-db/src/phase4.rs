use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::str::FromStr;

use anyhow::{anyhow, Context, Result};
use chrono::{Duration as ChronoDuration, Utc};
use helm_core::*;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{Connection, Executor, Row, SqliteConnection};
use uuid::Uuid;

use crate::{generate_secret_token, hash_secret_token, Database};

impl Database {
    // ─── Plugins ─────────────────────────────────────────────────────────────

    pub async fn list_plugins(&self) -> Result<Vec<PluginRecord>> {
        let rows = sqlx::query("SELECT * FROM plugins ORDER BY name ASC")
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(row_to_plugin).collect()
    }

    pub async fn get_plugin(&self, id: &str) -> Result<Option<PluginRecord>> {
        let row = sqlx::query("SELECT * FROM plugins WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(row_to_plugin).transpose()
    }

    pub async fn get_plugin_by_slug(&self, slug: &str) -> Result<Option<PluginRecord>> {
        let row = sqlx::query("SELECT * FROM plugins WHERE slug = ?")
            .bind(slug.trim())
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(row_to_plugin).transpose()
    }

    pub async fn create_plugin(&self, req: CreatePluginRequest) -> Result<PluginRecord> {
        let slug = req.slug.trim().to_string();
        validate_plugin_slug(&slug).map_err(|e| anyhow!(e))?;
        let name = req.name.trim().to_string();
        if name.is_empty() {
            return Err(anyhow!("Plugin name is required"));
        }
        let timeout_secs = req.timeout_secs.clamp(1, 600);
        let now = Utc::now().to_rfc3339();
        let id = Uuid::new_v4().to_string();
        let entrypoint = req
            .entrypoint
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        sqlx::query(
            r#"
            INSERT INTO plugins (
                id, slug, name, description, runtime, script_content, entrypoint,
                timeout_secs, enabled, created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&id)
        .bind(&slug)
        .bind(&name)
        .bind(&req.description)
        .bind(req.runtime.as_str())
        .bind(&req.script_content)
        .bind(&entrypoint)
        .bind(timeout_secs as i64)
        .bind(if req.enabled { 1i64 } else { 0i64 })
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await
        .with_context(|| format!("create plugin '{slug}'"))?;

        Ok(PluginRecord {
            id,
            slug,
            name,
            description: req.description,
            runtime: req.runtime,
            script_content: req.script_content,
            entrypoint,
            timeout_secs,
            enabled: req.enabled,
            last_run_at: None,
            last_status: None,
            last_message: None,
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub async fn update_plugin(
        &self,
        id: &str,
        req: UpdatePluginRequest,
    ) -> Result<Option<PluginRecord>> {
        let Some(mut rec) = self.get_plugin(id).await? else {
            return Ok(None);
        };
        if let Some(v) = req.name {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                return Err(anyhow!("Plugin name cannot be empty"));
            }
            rec.name = trimmed.to_string();
        }
        if let Some(v) = req.description {
            rec.description = v;
        }
        if let Some(v) = req.runtime {
            rec.runtime = v;
        }
        if let Some(v) = req.script_content {
            rec.script_content = v;
        }
        if let Some(v) = req.entrypoint {
            rec.entrypoint = v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        }
        if let Some(v) = req.timeout_secs {
            rec.timeout_secs = v.clamp(1, 600);
        }
        if let Some(v) = req.enabled {
            rec.enabled = v;
        }
        rec.updated_at = Utc::now().to_rfc3339();

        sqlx::query(
            r#"
            UPDATE plugins SET
                name = ?, description = ?, runtime = ?, script_content = ?,
                entrypoint = ?, timeout_secs = ?, enabled = ?, updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(&rec.name)
        .bind(&rec.description)
        .bind(rec.runtime.as_str())
        .bind(&rec.script_content)
        .bind(&rec.entrypoint)
        .bind(rec.timeout_secs as i64)
        .bind(if rec.enabled { 1i64 } else { 0i64 })
        .bind(&rec.updated_at)
        .bind(&rec.id)
        .execute(&self.pool)
        .await?;

        Ok(Some(rec))
    }

    pub async fn record_plugin_run(&self, id: &str, status: &str, message: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE plugins SET last_run_at = ?, last_status = ?, last_message = ?, updated_at = ? WHERE id = ?",
        )
        .bind(&now)
        .bind(status)
        .bind(message)
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn delete_plugin(&self, id: &str) -> Result<bool> {
        let res = sqlx::query("DELETE FROM plugins WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    // ─── Integrations ────────────────────────────────────────────────────────

    pub async fn list_integrations(&self) -> Result<Vec<IntegrationRecord>> {
        let rows = sqlx::query("SELECT * FROM integrations ORDER BY created_at ASC")
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|r| row_to_integration_with_secret(r).map(|i| i.record))
            .collect()
    }

    pub async fn list_integrations_with_secrets(&self) -> Result<Vec<IntegrationWithSecret>> {
        let rows = sqlx::query("SELECT * FROM integrations ORDER BY created_at ASC")
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(row_to_integration_with_secret).collect()
    }

    pub async fn get_integration_with_secret(
        &self,
        id: &str,
    ) -> Result<Option<IntegrationWithSecret>> {
        let row = sqlx::query("SELECT * FROM integrations WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(row_to_integration_with_secret).transpose()
    }

    pub async fn get_integration_by_name_with_secret(
        &self,
        name: &str,
    ) -> Result<Option<IntegrationWithSecret>> {
        let row = sqlx::query("SELECT * FROM integrations WHERE LOWER(name) = LOWER(?) LIMIT 1")
            .bind(name.trim())
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(row_to_integration_with_secret).transpose()
    }

    pub async fn create_integration(
        &self,
        req: CreateIntegrationRequest,
    ) -> Result<IntegrationRecord> {
        let name = req.name.trim().to_string();
        if name.is_empty() {
            return Err(anyhow!("Integration name is required"));
        }
        let url = req.url.trim().to_string();
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return Err(anyhow!("Integration URL must start with http:// or https://"));
        }
        let now = Utc::now().to_rfc3339();
        let id = Uuid::new_v4().to_string();
        let api_key = req.api_key.trim().to_string();
        let config = if req.config.is_null() {
            serde_json::json!({})
        } else {
            req.config
        };

        sqlx::query(
            r#"
            INSERT INTO integrations (
                id, name, kind, enabled, url, api_key, events_json, config_json,
                created_at, updated_at
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&id)
        .bind(&name)
        .bind(req.kind.as_str())
        .bind(if req.enabled { 1i64 } else { 0i64 })
        .bind(&url)
        .bind(&api_key)
        .bind(serde_json::to_string(&req.events)?)
        .bind(config.to_string())
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;

        Ok(IntegrationRecord {
            id,
            name,
            kind: req.kind,
            enabled: req.enabled,
            url,
            has_api_key: !api_key.is_empty(),
            api_key_hint: mask_secret_hint(&api_key),
            events: req.events,
            config,
            last_triggered_at: None,
            last_status: None,
            last_message: None,
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub async fn update_integration(
        &self,
        id: &str,
        req: UpdateIntegrationRequest,
    ) -> Result<Option<IntegrationRecord>> {
        let Some(mut item) = self.get_integration_with_secret(id).await? else {
            return Ok(None);
        };
        if let Some(v) = req.name {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                return Err(anyhow!("Integration name cannot be empty"));
            }
            item.record.name = trimmed.to_string();
        }
        if let Some(v) = req.kind {
            item.record.kind = v;
        }
        if let Some(v) = req.enabled {
            item.record.enabled = v;
        }
        if let Some(v) = req.url {
            let trimmed = v.trim();
            if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
                return Err(anyhow!("Integration URL must start with http:// or https://"));
            }
            item.record.url = trimmed.to_string();
        }
        if req.clear_api_key.unwrap_or(false) {
            item.api_key.clear();
        } else if let Some(v) = req.api_key {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                item.api_key = trimmed.to_string();
            }
        }
        if let Some(v) = req.events {
            item.record.events = v;
        }
        if let Some(v) = req.config {
            item.record.config = v;
        }
        item.record.has_api_key = !item.api_key.is_empty();
        item.record.api_key_hint = mask_secret_hint(&item.api_key);
        item.record.updated_at = Utc::now().to_rfc3339();

        sqlx::query(
            r#"
            UPDATE integrations SET
                name = ?, kind = ?, enabled = ?, url = ?, api_key = ?,
                events_json = ?, config_json = ?, updated_at = ?
            WHERE id = ?
            "#,
        )
        .bind(&item.record.name)
        .bind(item.record.kind.as_str())
        .bind(if item.record.enabled { 1i64 } else { 0i64 })
        .bind(&item.record.url)
        .bind(&item.api_key)
        .bind(serde_json::to_string(&item.record.events)?)
        .bind(item.record.config.to_string())
        .bind(&item.record.updated_at)
        .bind(&item.record.id)
        .execute(&self.pool)
        .await?;

        Ok(Some(item.record))
    }

    pub async fn record_integration_result(
        &self,
        id: &str,
        status: &str,
        message: &str,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE integrations SET last_triggered_at = ?, last_status = ?, last_message = ?, updated_at = ? WHERE id = ?",
        )
        .bind(&now)
        .bind(status)
        .bind(message)
        .bind(&now)
        .bind(id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn delete_integration(&self, id: &str) -> Result<bool> {
        let res = sqlx::query("DELETE FROM integrations WHERE id = ?")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    // ─── Auth: Users, Sessions & API Keys ────────────────────────────────────

    pub async fn count_users(&self) -> Result<i64> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(&self.pool)
            .await?;
        Ok(count)
    }

    pub async fn is_auth_enabled(&self) -> Result<bool> {
        let val = self.get_setting("auth_enabled").await?;
        if let Some(explicit) = val.and_then(|v| v.as_bool()) {
            return Ok(explicit);
        }
        Ok(self.count_users().await? > 0)
    }

    pub async fn set_auth_enabled(&self, enabled: bool) -> Result<()> {
        self.set_setting("auth_enabled", &serde_json::json!(enabled))
            .await
    }

    /// Atomically create the initial admin user ONLY if the `users` table is currently empty.
    pub async fn create_initial_admin_user(
        &self,
        username: &str,
        password_hash: &str,
    ) -> Result<Option<UserRecord>> {
        let mut tx = self.pool.begin().await?;
        let existing: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(&mut *tx)
            .await?;
        if existing > 0 {
            tx.rollback().await?;
            return Ok(None);
        }
        let now = Utc::now().to_rfc3339();
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            r#"
            INSERT INTO users (id, username, password_hash, role, created_at, updated_at, last_login_at)
            VALUES (?, ?, ?, 'admin', ?, ?, ?)
            "#,
        )
        .bind(&id)
        .bind(username)
        .bind(password_hash)
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            r#"
            INSERT INTO settings (key, value_json, updated_at) VALUES ('auth_enabled', 'true', ?)
            ON CONFLICT(key) DO UPDATE SET value_json = 'true', updated_at = excluded.updated_at
            "#,
        )
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(Some(UserRecord {
            id,
            username: username.to_string(),
            role: UserRole::Admin,
            created_at: now.clone(),
            updated_at: now.clone(),
            last_login_at: Some(now),
            must_change_password: false,
            sso_only: false,
        }))
    }

    pub async fn create_user(
        &self,
        username: &str,
        password_hash: &str,
        role: UserRole,
    ) -> Result<UserRecord> {
        let now = Utc::now().to_rfc3339();
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            r#"
            INSERT INTO users (id, username, password_hash, role, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&id)
        .bind(username)
        .bind(password_hash)
        .bind(role.as_str())
        .bind(&now)
        .bind(&now)
        .execute(&self.pool)
        .await?;

        Ok(UserRecord {
            id,
            username: username.to_string(),
            role,
            created_at: now.clone(),
            updated_at: now,
            last_login_at: None,
            must_change_password: false,
            sso_only: false,
        })
    }

    pub async fn list_users(&self) -> Result<Vec<UserRecord>> {
        let rows = sqlx::query("SELECT * FROM users ORDER BY created_at ASC")
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|r| row_to_user_with_password(r).map(|u| u.user))
            .collect()
    }

    pub async fn get_user_by_id_with_password(&self, id: &str) -> Result<Option<UserWithPassword>> {
        let row = sqlx::query("SELECT * FROM users WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(row_to_user_with_password).transpose()
    }

    pub async fn get_user_by_username_with_password(
        &self,
        username: &str,
    ) -> Result<Option<UserWithPassword>> {
        let row = sqlx::query("SELECT * FROM users WHERE LOWER(username) = LOWER(?)")
            .bind(username.trim())
            .fetch_optional(&self.pool)
            .await?;
        row.as_ref().map(row_to_user_with_password).transpose()
    }

    pub async fn update_user_password(
        &self,
        user_id: &str,
        password_hash: &str,
        keep_session_hash: Option<&str>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "UPDATE users SET password_hash = ?, must_change_password = 0, updated_at = ? WHERE id = ?",
        )
            .bind(password_hash)
            .bind(&now)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        if let Some(keep) = keep_session_hash {
            sqlx::query("DELETE FROM user_sessions WHERE user_id = ? AND token_hash != ?")
                .bind(user_id)
                .bind(keep)
                .execute(&mut *tx)
                .await?;
        } else {
            sqlx::query("DELETE FROM user_sessions WHERE user_id = ?")
                .bind(user_id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn touch_user_login(&self, user_id: &str) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        sqlx::query("UPDATE users SET last_login_at = ? WHERE id = ?")
            .bind(&now)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Delete a user only if doing so leaves at least one admin user in the database.
    pub async fn delete_user(&self, user_id: &str) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let target_role: Option<String> =
            sqlx::query_scalar("SELECT role FROM users WHERE id = ?")
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(role) = target_role else {
            tx.rollback().await?;
            return Ok(false);
        };
        if role.eq_ignore_ascii_case("admin") {
            let admin_count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE LOWER(role) = 'admin'
                        AND (password_hash <> '!oidc-only' OR
                        (SELECT password_hash FROM users WHERE id=?) = '!oidc-only')")
                    .bind(user_id)
                    .fetch_one(&mut *tx)
                    .await?;
            if admin_count <= 1 {
                tx.rollback().await?;
                return Err(anyhow!("Cannot delete the last remaining admin user"));
            }
        }
        let res = sqlx::query("DELETE FROM users WHERE id = ?")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(res.rows_affected() > 0)
    }

    pub async fn create_session(&self, user_id: &str, ttl_days: i64) -> Result<String> {
        self.create_session_with_method(user_id, ttl_days, "password", None)
            .await
    }

    pub async fn create_session_with_method(
        &self,
        user_id: &str,
        ttl_days: i64,
        auth_method: &str,
        auth_provider: Option<&str>,
    ) -> Result<String> {
        let raw_token = generate_secret_token("hlm_sess");
        let token_hash = hash_secret_token(&raw_token);
        let now = Utc::now();
        let expires_at = (now + ChronoDuration::days(ttl_days.clamp(1, 90))).to_rfc3339();
        let id = Uuid::new_v4().to_string();

        // Opportunistic cleanup of expired sessions
        let _ = sqlx::query("DELETE FROM user_sessions WHERE expires_at <= ?")
            .bind(now.to_rfc3339())
            .execute(&self.pool)
            .await;

        sqlx::query(
            r#"
            INSERT INTO user_sessions (id, user_id, token_hash, expires_at, created_at, auth_method, auth_provider)
            VALUES (?, ?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(&id)
        .bind(user_id)
        .bind(&token_hash)
        .bind(&expires_at)
        .bind(now.to_rfc3339())
        .bind(auth_method)
        .bind(auth_provider)
        .execute(&self.pool)
        .await?;

        Ok(raw_token)
    }

    pub async fn get_oidc_config(&self) -> Result<OidcStoredConfig> {
        let Some(val) = self.get_setting("oidc_config").await? else {
            return Ok(OidcStoredConfig::default());
        };
        Ok(serde_json::from_value(val).unwrap_or_default())
    }

    pub async fn set_oidc_config(&self, cfg: &OidcStoredConfig) -> Result<()> {
        let val = serde_json::to_value(cfg)?;
        self.set_setting("oidc_config", &val).await?;
        // Keep the multi-provider catalog's `"oidc"` slot synchronized while preserving its `allow_new_signins`.
        let mut providers = self.get_sso_providers_stored().await?;
        let prev_allow = providers
            .get("oidc")
            .map(|p| p.allow_new_signins)
            .unwrap_or(true);
        let mut synced = SsoProviderStoredConfig::from_legacy_oidc(cfg);
        synced.allow_new_signins = prev_allow;
        providers.insert("oidc".to_string(), synced);
        let pval = serde_json::to_value(&providers)?;
        self.set_setting("sso_providers", &pval).await
    }

    /// Resolve or auto-provision a user linked strictly by `(issuer, subject)`.
    /// Never attaches an unlinked OIDC subject to an existing local password account.
    #[allow(clippy::too_many_arguments)]
    pub async fn resolve_or_provision_oidc_user(
        &self,
        issuer: &str,
        subject: &str,
        preferred_username: &str,
        email: Option<&str>,
        mapped_role: UserRole,
        auto_provision: bool,
        sync_role_on_login: bool,
    ) -> Result<Option<UserRecord>> {
        let now = Utc::now().to_rfc3339();
        let mut tx = self.pool.begin().await?;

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
                let mut user = row_to_user_with_password(&r)?.user;
                let mut final_role = user.role;
                if sync_role_on_login && user.role != mapped_role {
                    let allow_change = if user.role == UserRole::Admin && mapped_role != UserRole::Admin {
                        let admin_count: i64 =
                            sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE role = 'admin'")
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
                    "UPDATE oidc_identities SET email = ?, updated_at = ? WHERE issuer = ? AND subject = ?",
                )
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

        if !auto_provision {
            tx.rollback().await?;
            return Ok(None);
        }

        // Sanitize candidate username to Helm's [a-zA-Z0-9._-] charset and ensure uniqueness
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
        // Sentinel non-PHC hash ensures local Argon2 password verification always rejects this user.
        sqlx::query(
            r#"
            INSERT INTO users (id, username, password_hash, role, created_at, updated_at, last_login_at)
            VALUES (?, ?, '!oidc-only', ?, ?, ?, ?)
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
            INSERT INTO oidc_identities (issuer, subject, user_id, email, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?, ?)
            "#,
        )
        .bind(issuer)
        .bind(subject)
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

    /// Atomically issue a session ONLY if the user's stored `password_hash` still matches the
    /// hash verified during login, preventing a concurrent password change from being bypassed by
    /// an in-flight login attempt.
    pub async fn create_session_if_password_matches(
        &self,
        user_id: &str,
        expected_password_hash: &str,
        ttl_days: i64,
    ) -> Result<Option<String>> {
        let mut tx = self.pool.begin().await?;
        let current_hash: Option<String> =
            sqlx::query_scalar("SELECT password_hash FROM users WHERE id = ?")
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await?;
        if current_hash.as_deref() != Some(expected_password_hash) {
            tx.rollback().await?;
            return Ok(None);
        }

        let raw_token = generate_secret_token("hlm_sess");
        let token_hash = hash_secret_token(&raw_token);
        let now = Utc::now();
        let expires_at = (now + ChronoDuration::days(ttl_days.clamp(1, 90))).to_rfc3339();
        let id = Uuid::new_v4().to_string();

        let _ = sqlx::query("DELETE FROM user_sessions WHERE expires_at <= ?")
            .bind(now.to_rfc3339())
            .execute(&mut *tx)
            .await;

        sqlx::query(
            r#"
            INSERT INTO user_sessions (id, user_id, token_hash, expires_at, created_at, auth_method, auth_provider)
            VALUES (?, ?, ?, ?, ?, 'password', NULL)
            "#,
        )
        .bind(&id)
        .bind(user_id)
        .bind(&token_hash)
        .bind(&expires_at)
        .bind(now.to_rfc3339())
        .execute(&mut *tx)
        .await?;

        sqlx::query("UPDATE users SET last_login_at = ? WHERE id = ?")
            .bind(now.to_rfc3339())
            .bind(user_id)
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;
        Ok(Some(raw_token))
    }

    pub async fn validate_session(&self, raw_token: &str) -> Result<Option<UserRecord>> {
        Ok(self
            .validate_session_with_meta(raw_token)
            .await?
            .map(|s| s.user))
    }

    pub async fn validate_session_with_meta(
        &self,
        raw_token: &str,
    ) -> Result<Option<crate::access::SessionAuthRecord>> {
        let trimmed = raw_token.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let token_hash = hash_secret_token(trimmed);
        let now = Utc::now().to_rfc3339();
        let row = sqlx::query(
            r#"
            SELECT u.*, s.auth_method AS session_auth_method, s.auth_provider AS session_auth_provider
            FROM user_sessions s
            JOIN users u ON u.id = s.user_id
            WHERE s.token_hash = ? AND s.expires_at > ?
            "#,
        )
        .bind(&token_hash)
        .bind(&now)
        .fetch_optional(&self.pool)
        .await?;
        let Some(r) = row else {
            return Ok(None);
        };
        let user = row_to_user_with_password(&r)?.user;
        let auth_method: String = r
            .try_get("session_auth_method")
            .unwrap_or_else(|_| "password".to_string());
        let auth_provider: Option<String> = r.try_get("session_auth_provider").ok().flatten();
        Ok(Some(crate::access::SessionAuthRecord {
            user,
            auth_method,
            auth_provider,
        }))
    }

    pub async fn delete_session_by_token(&self, raw_token: &str) -> Result<()> {
        let token_hash = hash_secret_token(raw_token.trim());
        sqlx::query("DELETE FROM user_sessions WHERE token_hash = ?")
            .bind(&token_hash)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn create_api_key(
        &self,
        req: CreateApiKeyRequest,
        created_by: Option<&str>,
    ) -> Result<CreateApiKeyResponse> {
        let name = super::access::key_label(&req.name)?.to_owned();
        if req.expires_in_days.is_some_and(|days| !(0..=36500).contains(&days)) {
            return Err(anyhow!("Expiry must be between 0 and 36500 days or omitted"));
        }
        let raw_key = generate_secret_token("hlm_key");
        let key_prefix: String = raw_key.chars().take(14).collect();
        let key_hash = hash_secret_token(&raw_key);
        let now = Utc::now();
        let created_at = now.to_rfc3339();
        let expires_at = req
            .expires_in_days
            .filter(|d| *d > 0)
            .map(|d| (now + ChronoDuration::days(d)).to_rfc3339());
        let id = Uuid::new_v4().to_string();

        let inserted = sqlx::query(
            r#"
            INSERT INTO api_keys (
                id, name, key_prefix, key_hash, scope, created_by,
                expires_at, revoked, created_at
            ) SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8
            WHERE NOT EXISTS (SELECT 1 FROM api_keys WHERE trim(name)=?2 COLLATE NOCASE)
            "#,
        )
        .bind(&id)
        .bind(&name)
        .bind(&key_prefix)
        .bind(&key_hash)
        .bind(req.scope.as_str())
        .bind(created_by)
        .bind(&expires_at)
        .bind(&created_at)
        .execute(&self.pool)
        .await?;

        if inserted.rows_affected() == 0 {
            return Err(anyhow!("An API key already has this name"));
        }
        Ok(CreateApiKeyResponse {
            api_key: raw_key,
            record: ApiKeyRecord {
                id,
                name,
                key_prefix,
                scope: req.scope,
                created_by: created_by.map(str::to_string),
                expires_at,
                last_used_at: None,
                revoked: false,
                created_at,
                env_managed: false,
            },
        })
    }

    pub async fn list_api_keys(&self) -> Result<Vec<ApiKeyRecord>> {
        let rows = sqlx::query("SELECT * FROM api_keys ORDER BY created_at DESC")
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(row_to_api_key).collect()
    }

    pub async fn validate_api_key(&self, raw_key: &str) -> Result<Option<ApiKeyRecord>> {
        let trimmed = raw_key.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let key_hash = hash_secret_token(trimmed);
        let now = Utc::now().to_rfc3339();
        let row = sqlx::query(
            r#"
            SELECT * FROM api_keys
            WHERE key_hash = ? AND revoked = 0 AND (expires_at IS NULL OR expires_at > ?)
            "#,
        )
        .bind(&key_hash)
        .bind(&now)
        .fetch_optional(&self.pool)
        .await?;
        let Some(rec) = row.as_ref().map(row_to_api_key).transpose()? else {
            return Ok(None);
        };
        let _ = sqlx::query("UPDATE api_keys SET last_used_at = ? WHERE id = ?")
            .bind(&now)
            .bind(&rec.id)
            .execute(&self.pool)
            .await;
        Ok(Some(rec))
    }

    pub async fn delete_api_key(&self, id: &str) -> Result<bool> {
        let existing = sqlx::query("SELECT name, env_managed FROM api_keys WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        let Some(row) = existing else {
            return Ok(false);
        };
        let name: String = row.get("name");
        if super::access::is_reserved_internal_key_name(&name) {
            return Err(anyhow!("Internal node API keys cannot be deleted"));
        }
        if row.get::<i64, _>("env_managed") != 0 {
            return Err(anyhow!(
                "Environment-managed API keys cannot be deleted while configured via HELM_API_KEY"
            ));
        }
        let res = sqlx::query("DELETE FROM api_keys WHERE id = ? AND env_managed = 0")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    // ─── Safe Live SQLite Restore ────────────────────────────────────────────

    /// Validate a backup SQLite file and atomically restore application tables into the live WAL
    /// database without invalidating active `SqlitePool` file descriptors.
    ///
    /// By default (`include_auth == false`), live authentication tables (`users`, `user_sessions`,
    /// `api_keys`) and the `auth_enabled` setting are preserved so restoring an older snapshot
    /// cannot silently reopen an authenticated instance or resurrect invalidated sessions. Even
    /// when `include_auth == true`, `user_sessions` are cleared so old sessions are never
    /// resurrected.
    pub async fn restore_from(&self, backup_path: &Path, include_auth: bool) -> Result<usize> {
        if !backup_path.is_file() {
            return Err(anyhow!("Backup file not found: {}", backup_path.display()));
        }

        // 1. Validate backup integrity on an isolated read-only connection first.
        let ro_url = format!("sqlite://{}", backup_path.display());
        let ro_opts = SqliteConnectOptions::from_str(&ro_url)?
            .read_only(true)
            .create_if_missing(false);
        let mut ro_conn = SqliteConnection::connect_with(&ro_opts)
            .await
            .with_context(|| format!("open backup {}", backup_path.display()))?;
        let check: String = sqlx::query_scalar("PRAGMA integrity_check")
            .fetch_one(&mut ro_conn)
            .await?;
        if !check.eq_ignore_ascii_case("ok") {
            let _ = ro_conn.close().await;
            return Err(anyhow!("Backup integrity check failed: {check}"));
        }
        let has_libraries: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'libraries'",
        )
        .fetch_one(&mut ro_conn)
        .await?;
        let _ = ro_conn.close().await;
        if has_libraries == 0 {
            return Err(anyhow!(
                "Backup file is not a valid Helm database (missing 'libraries' table)"
            ));
        }

        // 2. Attach backup on a dedicated pool connection and copy intersected tables atomically.
        let mut conn = self.pool.acquire().await?;
        conn.execute("PRAGMA foreign_keys = OFF").await?;

        let escaped_path = backup_path.to_string_lossy().replace('\'', "''");
        let attach_sql = format!("ATTACH DATABASE '{escaped_path}' AS restore_src");
        if let Err(e) = conn.execute(attach_sql.as_str()).await {
            let _ = conn.execute("PRAGMA foreign_keys = ON").await;
            return Err(e.into());
        }

        let copy_result: Result<usize> = async {
            let main_tables: Vec<String> = sqlx::query_scalar(
                "SELECT name FROM main.sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name != '_sqlx_migrations'",
            )
            .fetch_all(&mut *conn)
            .await?;
            let src_tables: HashSet<String> = sqlx::query_scalar(
                "SELECT name FROM restore_src.sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name != '_sqlx_migrations'",
            )
            .fetch_all(&mut *conn)
            .await?
            .into_iter()
            .collect();

            let mut table_cols: HashMap<String, Vec<String>> = HashMap::new();
            for tbl in &main_tables {
                if !src_tables.contains(tbl) {
                    continue;
                }
                let q_tbl = quote_ident(tbl);
                let main_cols: Vec<String> = sqlx::query(&format!("PRAGMA main.table_info({q_tbl})"))
                    .fetch_all(&mut *conn)
                    .await?
                    .into_iter()
                    .map(|r| r.get::<String, _>("name"))
                    .collect();
                let src_cols: HashSet<String> =
                    sqlx::query(&format!("PRAGMA restore_src.table_info({q_tbl})"))
                        .fetch_all(&mut *conn)
                        .await?
                        .into_iter()
                        .map(|r| r.get::<String, _>("name"))
                        .collect();
                let common: Vec<String> = main_cols
                    .into_iter()
                    .filter(|c| src_cols.contains(c))
                    .collect();
                if !common.is_empty() {
                    table_cols.insert(tbl.clone(), common);
                }
            }

            conn.execute("BEGIN IMMEDIATE").await?;
            let tx_res: Result<usize> = async {
                let mut restored_tables = 0usize;
                for tbl in &main_tables {
                    // Never resurrect old sessions from snapshots
                    if tbl == "user_sessions" {
                        if include_auth {
                            conn.execute("DELETE FROM main.\"user_sessions\"").await?;
                        }
                        continue;
                    }
                    // Preserve live users, API keys & OIDC/SSO identity bindings unless explicit auth rollback was requested
                    if !include_auth
                        && matches!(
                            tbl.as_str(),
                            "users" | "api_keys" | "oidc_identities" | "sso_pending_links"
                        )
                    {
                        continue;
                    }

                    let q_tbl = quote_ident(tbl);
                    if !include_auth && tbl == "settings" {
                        // Preserve live auth/OIDC/SSO settings while restoring all other settings
                        conn.execute(
                            "DELETE FROM main.\"settings\" WHERE key NOT IN ('auth_enabled', 'oidc_config', 'sso_providers', 'auth_signing_secret_digest')",
                        )
                        .await?;
                        if let Some(cols) = table_cols.get(tbl) {
                            let col_list = cols
                                .iter()
                                .map(|c| quote_ident(c))
                                .collect::<Vec<_>>()
                                .join(", ");
                            let sql = format!(
                                "INSERT INTO main.\"settings\" ({col_list}) SELECT {col_list} FROM restore_src.\"settings\" WHERE key NOT IN ('auth_enabled', 'oidc_config', 'sso_providers', 'auth_signing_secret_digest')"
                            );
                            conn.execute(sql.as_str()).await?;
                            restored_tables += 1;
                        }
                        continue;
                    }

                    conn.execute(format!("DELETE FROM main.{q_tbl}").as_str())
                        .await?;
                    if let Some(cols) = table_cols.get(tbl) {
                        let col_list = cols
                            .iter()
                            .map(|c| quote_ident(c))
                            .collect::<Vec<_>>()
                            .join(", ");
                        let sql = format!(
                            "INSERT INTO main.{q_tbl} ({col_list}) SELECT {col_list} FROM restore_src.{q_tbl}"
                        );
                        conn.execute(sql.as_str()).await?;
                        restored_tables += 1;
                    }
                }
                let fk_violations = sqlx::query("PRAGMA main.foreign_key_check")
                    .fetch_all(&mut *conn)
                    .await?;
                if !fk_violations.is_empty() {
                    return Err(anyhow!(
                        "Backup restore aborted: {} foreign key violation(s) detected",
                        fk_violations.len()
                    ));
                }
                Ok(restored_tables)
            }
            .await;

            match tx_res {
                Ok(n) => {
                    conn.execute("COMMIT").await?;
                    Ok(n)
                }
                Err(e) => {
                    let _ = conn.execute("ROLLBACK").await;
                    Err(e)
                }
            }
        }
        .await;

        let detach_res = conn.execute("DETACH DATABASE restore_src").await;
        let _ = conn.execute("PRAGMA foreign_keys = ON").await;
        if detach_res.is_err() {
            // Drop dirty connection instead of returning it to the pool
            let raw = conn.detach();
            let _ = raw.close().await;
            if copy_result.is_ok() {
                return Err(anyhow!("Restored data but failed to detach backup database"));
            }
        } else {
            let _ = conn.execute("PRAGMA wal_checkpoint(TRUNCATE)").await;
        }

        if copy_result.is_ok() {
            // Re-run batched track-metadata backfill if restoring from a snapshot created prior
            // to migration 0013 (where the backfill marker setting was absent).
            if let Err(err) = self.backfill_track_filter_metadata().await {
                tracing::warn!(%err, "Post-restore track filter metadata backfill failed");
            }
        }

        copy_result
    }
}

fn quote_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

fn row_to_plugin(r: &sqlx::sqlite::SqliteRow) -> Result<PluginRecord> {
    Ok(PluginRecord {
        id: r.get("id"),
        slug: r.get("slug"),
        name: r.get("name"),
        description: r.get("description"),
        runtime: PluginRuntime::from_str_lossy(r.get("runtime")),
        script_content: r.get("script_content"),
        entrypoint: r.get("entrypoint"),
        timeout_secs: (r.get::<i64, _>("timeout_secs").max(1)) as u64,
        enabled: r.get::<i64, _>("enabled") != 0,
        last_run_at: r.get("last_run_at"),
        last_status: r.get("last_status"),
        last_message: r.get("last_message"),
        created_at: r.get("created_at"),
        updated_at: r.get("updated_at"),
    })
}

fn row_to_integration_with_secret(r: &sqlx::sqlite::SqliteRow) -> Result<IntegrationWithSecret> {
    let api_key: String = r.get("api_key");
    let events: Vec<String> =
        serde_json::from_str(r.get("events_json")).unwrap_or_default();
    let config: serde_json::Value =
        serde_json::from_str(r.get("config_json")).unwrap_or_else(|_| serde_json::json!({}));
    Ok(IntegrationWithSecret {
        record: IntegrationRecord {
            id: r.get("id"),
            name: r.get("name"),
            kind: IntegrationKind::from_str_lossy(r.get("kind")),
            enabled: r.get::<i64, _>("enabled") != 0,
            url: r.get("url"),
            has_api_key: !api_key.is_empty(),
            api_key_hint: mask_secret_hint(&api_key),
            events,
            config,
            last_triggered_at: r.get("last_triggered_at"),
            last_status: r.get("last_status"),
            last_message: r.get("last_message"),
            created_at: r.get("created_at"),
            updated_at: r.get("updated_at"),
        },
        api_key,
    })
}

pub(super) fn row_to_user_with_password(r: &sqlx::sqlite::SqliteRow) -> Result<UserWithPassword> {
    Ok(UserWithPassword {
        user: UserRecord {
            id: r.get("id"),
            username: r.get("username"),
            role: UserRole::from_str_lossy(r.get("role")),
            created_at: r.get("created_at"),
            updated_at: r.get("updated_at"),
            last_login_at: r.get("last_login_at"),
            must_change_password: r
                .try_get::<i64, _>("must_change_password")
                .map(|v| v != 0)
                .unwrap_or(false),
            sso_only: r
                .try_get::<i64, _>("sso_only")
                .map(|v| v != 0)
                .unwrap_or(false),
        },
        password_hash: r.get("password_hash"),
    })
}

pub(super) fn row_to_api_key(r: &sqlx::sqlite::SqliteRow) -> Result<ApiKeyRecord> {
    Ok(ApiKeyRecord {
        id: r.get("id"),
        name: r.get("name"),
        key_prefix: r.get("key_prefix"),
        scope: ApiKeyScope::from_str_lossy(r.get("scope")),
        created_by: r.get("created_by"),
        expires_at: r.get("expires_at"),
        last_used_at: r.get("last_used_at"),
        revoked: r.get::<i64, _>("revoked") != 0,
        created_at: r.get("created_at"),
        env_managed: r
            .try_get::<i64, _>("env_managed")
            .map(|v| v != 0)
            .unwrap_or(false),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn plugins_integrations_auth_and_backup_restore_roundtrip() {
        let dir = TempDir::new().unwrap();
        let db = Database::connect(&dir.path().join("helm.db")).await.unwrap();

        // 1. Plugin CRUD + slug validation
        let plugin = db
            .create_plugin(CreatePluginRequest {
                slug: "size-gate".into(),
                name: "Size Gate".into(),
                description: "Checks file size".into(),
                runtime: PluginRuntime::Python3,
                script_content: "print('{\"branch\":\"pass\"}')".into(),
                entrypoint: None,
                timeout_secs: 30,
                enabled: true,
            })
            .await
            .unwrap();
        assert_eq!(plugin.slug, "size-gate");
        assert!(db
            .create_plugin(CreatePluginRequest {
                slug: "../bad".into(),
                name: "Bad".into(),
                description: String::new(),
                runtime: PluginRuntime::Bash,
                script_content: String::new(),
                entrypoint: None,
                timeout_secs: 10,
                enabled: true,
            })
            .await
            .is_err());

        // 2. Integration secret masking & preservation on update
        let integ = db
            .create_integration(CreateIntegrationRequest {
                name: "My Sonarr".into(),
                kind: IntegrationKind::Sonarr,
                enabled: true,
                url: "http://127.0.0.1:8989".into(),
                api_key: "super_secret_key_9999".into(),
                events: vec!["on_job_completed".into()],
                config: serde_json::json!({}),
            })
            .await
            .unwrap();
        assert!(integ.has_api_key);
        assert_eq!(integ.api_key_hint.as_deref(), Some("••••9999"));

        let updated = db
            .update_integration(
                &integ.id,
                UpdateIntegrationRequest {
                    name: Some("Sonarr Prod".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.name, "Sonarr Prod");
        let with_secret = db
            .get_integration_with_secret(&integ.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(with_secret.api_key, "super_secret_key_9999");

        // 3. Initial admin setup, sessions, API keys, and last-admin protection
        assert!(!db.is_auth_enabled().await.unwrap());
        let admin = db
            .create_initial_admin_user("admin", "hash-1")
            .await
            .unwrap()
            .expect("first admin should succeed");
        assert!(db
            .create_initial_admin_user("attacker", "hash-2")
            .await
            .unwrap()
            .is_none());
        assert!(db.is_auth_enabled().await.unwrap());
        assert!(db.delete_user(&admin.id).await.is_err());

        let sess = db.create_session(&admin.id, 7).await.unwrap();
        assert_eq!(
            db.validate_session(&sess).await.unwrap().unwrap().username,
            "admin"
        );
        db.delete_session_by_token(&sess).await.unwrap();
        assert!(db.validate_session(&sess).await.unwrap().is_none());

        let key = db
            .create_api_key(
                CreateApiKeyRequest {
                    name: "CI Read".into(),
                    scope: ApiKeyScope::Read,
                    expires_in_days: Some(30),
                },
                Some(&admin.id),
            )
            .await
            .unwrap();
        assert!(key.api_key.starts_with("hlm_key_"));
        let valid_key = db.validate_api_key(&key.api_key).await.unwrap().unwrap();
        assert_eq!(valid_key.scope, ApiKeyScope::Read);

        // 4. Hot backup + mutation + atomic live restore
        let backup_file = dir.path().join("snap.db");
        let backup_size = db.backup_to(&backup_file).await.unwrap();
        assert!(backup_size > 0);

        // Mutate live DB after backup
        db.delete_plugin(&plugin.id).await.unwrap();
        assert!(db.get_plugin(&plugin.id).await.unwrap().is_none());

        // Restore live DB from backup (preserving auth state by default)
        let restored = db.restore_from(&backup_file, false).await.unwrap();
        assert!(restored >= 4);
        assert!(db.get_plugin(&plugin.id).await.unwrap().is_some());
        // Verify revoked session was NOT resurrected by restore
        assert!(db.validate_session(&sess).await.unwrap().is_none());
    }
}
