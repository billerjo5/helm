-- Account access hardening: startup provisioning, temporary password resets,
-- SSO-only accounts, session auth-method tracking, multi-provider SSO identities,
-- pending provider email links, and environment-managed API key markers.

ALTER TABLE users ADD COLUMN must_change_password INTEGER NOT NULL DEFAULT 0;
ALTER TABLE users ADD COLUMN sso_only INTEGER NOT NULL DEFAULT 0;

ALTER TABLE user_sessions ADD COLUMN auth_method TEXT NOT NULL DEFAULT 'password';
ALTER TABLE user_sessions ADD COLUMN auth_provider TEXT;

ALTER TABLE oidc_identities ADD COLUMN provider_id TEXT;
CREATE INDEX IF NOT EXISTS idx_oidc_identities_provider ON oidc_identities(provider_id);

CREATE TABLE IF NOT EXISTS sso_pending_links (
    provider_id TEXT NOT NULL,
    email_lower TEXT NOT NULL,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at TEXT NOT NULL,
    PRIMARY KEY (provider_id, email_lower)
);

CREATE INDEX IF NOT EXISTS idx_sso_pending_links_user ON sso_pending_links(user_id);

ALTER TABLE api_keys ADD COLUMN env_managed INTEGER NOT NULL DEFAULT 0;
