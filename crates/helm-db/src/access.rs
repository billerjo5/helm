use crate::Database;
use anyhow::{ensure, Result};
use chrono::Utc;
use helm_core::{ApiKeyRecord, UserRecord, UserRole};
use sqlx::Row;

pub(crate) fn key_label(raw: &str) -> Result<&str> {
    let name = raw.trim();
    ensure!(
        !name.is_empty() && name.chars().count() <= 100 && !name.chars().any(char::is_control),
        "Use 1 to 100 printable characters for the API key name"
    );
    Ok(name)
}

impl Database {
    /// The uniqueness check and write share one SQLite statement. Existing
    /// duplicate labels from previous versions can still be renamed by ID.
    pub async fn rename_api_key(&self, id: &str, name: &str) -> Result<Option<ApiKeyRecord>> {
        let name = key_label(name)?;
        let row = sqlx::query(
            "UPDATE api_keys SET name=?1 WHERE id=?2 AND NOT EXISTS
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
