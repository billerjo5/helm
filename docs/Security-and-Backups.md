# Security, Authentication & Backups

## Optional Local Authentication

Out of the box, Helm starts in **open homelab mode** (`authEnabled: false`) with zero login wall. You can enable full local authentication at any time under **System → Security & Optional Local Authentication**.

### Security Model
- **Password Hashing:** Argon2id with unique per-user salts.
- **Sessions:** `HttpOnly`, `SameSite=Lax` session cookies with automatic expiration.
- **CSRF Protection:** Cookie-authenticated mutating requests enforce `Origin` / `Referer` host validation.
- **Login Rate Limiting:** Sliding-window per-client IP throttling on `/api/v1/auth/login`.
- **RBAC Roles:**
  - `admin` — Full control (users, API keys, auth mode, backups/restore, nodes, settings, plugins, integrations, libraries, flows).
  - `operator` — Manage libraries, files, staging verdicts, jobs, flows, automations, and scans.
  - `viewer` — Read-only access to dashboards, files, jobs, logs, flows, and analytics.

### Startup Provisioning & Administrator Recovery

You can configure authentication non-interactively via environment variables (or equivalent `helm server` flags):

- `HELM_AUTH_MODE`: Set to `required` (`enabled`/`true`) to reject unauthenticated API requests immediately on a fresh installation, or `open` (`disabled`/`false`) to start with authentication paused.
- `HELM_AUTH_SECRET`: Optional persistent HMAC-SHA256 signing secret (at least 16 characters) for session cookies. Keeping the same secret preserves sessions across restarts; rotating the secret automatically revokes all prior sessions.
- `HELM_ADMIN_USERNAME` / `HELM_ADMIN_PASSWORD`: Seed an initial administrator account only when zero users exist. Subsequent password changes are preserved across restarts.
- `HELM_RESET_ADMIN_PASSWORD`: Recover a forgotten administrator password at startup without modifying libraries or media. Supply the replacement password directly (min 8 characters) or set `HELM_RESET_ADMIN_PASSWORD=true` alongside `HELM_ADMIN_PASSWORD`. Recovery restores local administrator login and revokes existing sessions for that account.
- `HELM_API_KEY` (with optional `HELM_API_KEY_NAME` and `HELM_API_KEY_SCOPE=read|write|admin`, default `admin`): Preconfigure an environment-managed server API key at startup (min 16 characters). Only the SHA-256 hash is stored; secrets are never logged.

### Temporary Password Resets & Reserved Key Names

- Administrators can issue a one-time temporary password for any local account via **System → Users → Reset Password**, `POST /api/v1/auth/users/{id}/reset-password`, or `helm ctl user reset-password <id>`.
- Issuing a temporary password immediately revokes all existing sessions for that user and requires them to set a new personal password via `POST /api/v1/auth/change-password` (or `helm ctl user passwd --username <name>`) before accessing other endpoints.
- Reserved internal node key names (`internal-node`, `embedded-node`, `helm-internal`, `helm-internal-node`, `node-internal`, `internal`, `system-internal`, or names prefixed with `internal:` / `system:`) cannot be used or renamed via API key management. Environment-managed API keys provisioned via `HELM_API_KEY` are read-only while configured in the environment.

### Scoped API Keys

Generate scoped API keys under **System → API Keys** (`POST /api/v1/auth/api-keys`):
- **Scopes:** `read`, `write`, `admin`
- **Optional expiration:** Set lifetime in days or non-expiring.
- **Storage:** Only SHA-256 hashes are stored in SQLite; the plaintext key (`hlm_key_...`) is shown once at creation.
- **Usage:** Send via either header:
  ```bash
  curl -H "X-Api-Key: hlm_key_..." http://localhost:8484/api/v1/dashboard
  # or
  curl -H "Authorization: Bearer hlm_key_..." http://localhost:8484/api/v1/dashboard
  ```

### Multi-Provider Federated Sign-In (Google, Microsoft Entra, GitHub & Custom OIDC)

Helm supports running multiple federated identity providers simultaneously alongside local break-glass authentication under **System → Security → Federated Sign-In Providers (SSO)** (`GET /api/v1/auth/sso/providers`, `PUT /api/v1/auth/sso/providers/{provider}`), while keeping legacy single-OIDC routes (`GET/PUT /api/v1/auth/oidc/config`, `/api/v1/auth/oidc/login`, `/api/v1/auth/oidc/callback`) fully backwards compatible:

- **Built-in Providers:**
  - **Google (`google`):** OIDC with PKCE (`S256`) + JWKS verification and guided **Google OAuth JSON import** (`POST /api/v1/auth/sso/providers/google/import-json`) that extracts `client_id` / `client_secret` and validates `redirect_uris` against Helm's expected callback URL (`/api/v1/auth/sso/google/callback`).
  - **Microsoft Entra (`entra`):** Dedicated tenant selector (`common`, `organizations`, `consumers`, or a specific Directory GUID/domain) with Entra v2.0 discovery and `{tenantid}` / `tid` claim verification.
  - **GitHub (`github`):** Standard GitHub OAuth 2.0 flow with PKCE (`S256`), CSRF state validation, and `/user/emails` verified-email checks.
  - **Custom OIDC (`oidc` or custom slug):** Connects Authentik, Authelia, Keycloak, Okta, or any OpenID Connect issuer via `/.well-known/openid-configuration`, asymmetric JWKS signature verification (blocking `alg: none` and symmetric downgrade attacks), `iss`/`aud`/`exp`/`nonce` verification, and optional group-to-role mapping.
- **Per-Provider New Sign-In Gating:** Toggle `allowNewSignins` independently on each provider to pause new sign-ins for one provider without affecting others.
- **Environment-Managed Providers:** Configure providers via `HELM_SSO_GOOGLE_*`, `HELM_SSO_ENTRA_*`, `HELM_SSO_GITHUB_*`, or `HELM_SSO_OIDC_*` (`_CLIENT_ID`, `_CLIENT_SECRET`, `_TENANT_ID`, `_ISSUER_URL`, `_REDIRECT_URI`, `_ALLOW_NEW_SIGNINS`, `_REQUIRE_VERIFIED_EMAIL`, `_DEFAULT_ROLE`, `_AUTO_PROVISION`). Environment-managed providers appear as read-only (`envManaged: true`) in the API and UI and cannot be edited while managed via environment variables.
- **Account Linking, Pending Assignments & SSO-Only Enforcement:**
  - Signed-in users can link additional SSO providers (`GET/POST /api/v1/auth/sso/{provider}/link`), unlink secondary providers (`POST /api/v1/auth/sso/{provider}/unlink`), or disable/re-enable their own local password login (`POST /api/v1/auth/password-login/disable`, `POST /api/v1/auth/password-login/enable`).
  - Administrators can pre-assign provider email addresses (`PUT /api/v1/auth/users/{id}/login-methods`) or create SSO-only users (`POST /api/v1/auth/users` with `ssoOnly: true`). A pending provider email binds automatically on the user's next verified SSO sign-in without hijacking unrelated local accounts.
  - Helm strictly protects every user's **last remaining sign-in method** (blocking unlinking the last provider or disabling local password without a linked SSO provider) and preserves at least one local break-glass administrator. Users marked `ssoOnly` cannot re-enable local password login.
  - `/api/v1/auth/status` reports the current login identity, `authMethod` (`password`, `sso`, or `api_key`), active `authProvider` / `authProviderName`, and all enabled public `ssoProviders`.

---

## Hot SQLite Backups, Scheduled Rotation & Live Restore

Under **System → Database Backups & Live Restore** (admin only):
- **Create Hot Backup (`POST /api/v1/system/backup`):** Uses SQLite `VACUUM INTO` (via atomic temp-file swap) to generate a consistent, compacted point-in-time manual snapshot (`helm-*.db`) without stopping active workers or locking out readers.
- **Scheduled Rotating Backups (`GET/PUT /api/v1/system/backups/schedule`, `POST /api/v1/system/backups/run-scheduled`):**
  - Opt-in (`enabled: false` by default).
  - Configure interval (`1–720` hours, e.g. hourly, 6h, 12h, daily 24h, weekly 168h), preferred server-local hour (`0–23` for daily/multi-day schedules), and retention count (`1–365`, default `7`).
  - Scheduled snapshots use the `auto-*.db` prefix. Automatic rotation deletes only the oldest `auto-*.db` files once the retention limit is exceeded; **manual (`helm-*.db`) and pre-restore safety (`pre-restore-*.db`) snapshots are never pruned automatically.**
  - Schedules persist across restarts and catch up automatically if the server was offline during a scheduled window.
- **Download / Delete:** Download any `.db` snapshot directly or remove old snapshots.
- **Live Transactional Restore (`POST /api/v1/system/backups/{name}/restore`):**
  1. Verifies no jobs or file operations are currently active.
  2. Automatically creates a **pre-restore safety backup** (`pre-restore-*.db`) first.
  3. Validates the target SQLite snapshot schema integrity.
  4. Atomically replaces the live tables inside a transaction and reloads in-memory state — no server restart required.

---

## Per-Item Configuration Revision History & Selective Rollback

Every **Library** and **Flow** automatically retains up to **50 revisions** in SQLite (`config_revisions`):
- On an upgraded database, the first edit to a pre-existing Flow or Library automatically snapshots its pre-edit state as Revision #1 (`Baseline before edit`) so even your first edit is reversible.
- Open **History** from any Flow card, the Flow Studio toolbar, or the Library editor to inspect prior revisions with summaries and timestamps.
- Clicking **Restore** (`POST /api/v1/flows/{id}/revisions/{revision}/restore` or `POST /api/v1/libraries/{id}/revisions/{revision}/restore`) validates the snapshot against live constraints (sub-flow references, path safety, active jobs, staged/quarantined files) and reverts **only that single Flow or Library** without touching unrelated settings, recording a new revision entry so rollbacks themselves can be undone.

### Recover a deleted library or Flow

Open **Libraries → Recover deleted** and select the configuration and revision. Choose an unused name. Recovery creates a new ID and leaves the original revision history available. A recovered library starts paused. Check its folders and Flow before resuming. Other configurations, indexed files and jobs are left alone. References to the old ID do not follow the new copy.

Deleting a configuration retains its saved settings, including variables, in revision history. The deletion snapshot counts toward the 50 revisions per configuration. Earlier deletions whose revisions were already erased require a database backup.

Use `GET /api/v1/config-history` to list deleted configurations, then the usual library or Flow revisions endpoint to inspect the available versions. Send `{"name":"Recovered"}` to `POST /api/v1/config-history/{kind}/{id}/{revision}/recover`, where `kind` is `library` or `flow`.

### Backup progress and interruption recovery

Settings shows the current backup or restore stage and the last completed snapshot. The byte count is measured from the temporary file. The progress percentage is an estimate until the operation completes. An interrupted operation appears as stale after restart. Use **Reset Status** to clear the marker and clean up orphaned Helm temporary snapshots. Reset and deletion are blocked during active backup and restore operations. These actions require administrator access.

```sh
helm ctl backups create --background
helm ctl backups status --json
helm ctl backups list
helm ctl backups delete --kind scheduled --keep 5 --dry-run
```

A named deletion removes one file. Bulk deletion processes matches individually, so a failure can leave some files already removed. Omit `--kind` only if manual, scheduled and pre-restore snapshots should all be eligible. A dry run shows the current selection. A later invocation evaluates the available backups again.

## Managing access

With authentication enabled, account changes and API key management require an administrator. In System settings, choose **Sign-in methods** to inspect an account’s local password availability and provider bindings. Changing a role signs that account out on all devices. The server protects the last local administrator. If provider group synchronization is enabled, the next provider sign-in can change the role again.

The optional **Require a verified email** setting checks for a nonempty email and a Boolean `email_verified` claim in the provider’s ID token. Test the provider with a separate account and retain a local administrator. Existing configurations keep the option off until enabled. The provider issuer and subject still determine the identity.

Use `helm ctl` with your configured server and administrator key. Add `--json` for scripts.

```sh
helm ctl user list
helm ctl user create reviewer --role viewer < /path/to/password-file
helm ctl user create sso-viewer --role viewer --sso-only --sso google:reviewer@example.com
helm ctl user get USER_ID
helm ctl user login-methods USER_ID
helm ctl user login-methods USER_ID --sso github:reviewer@example.com --sso-only true
helm ctl user set-role USER_ID operator
helm ctl user reset-password USER_ID
helm ctl user passwd --username reviewer < /path/to/old-and-new-passwords
helm ctl api-key list
helm ctl api-key create reporting --scope read --expires-in-days 30
helm ctl api-key rename KEY_ID weekly-reports
helm ctl sso providers
helm ctl sso list
helm ctl sso set google --credentials /path/to/google-client.json --enabled true
helm ctl sso set entra --tenant organizations --client-id CLIENT_ID --client-secret-stdin --enabled true < /path/to/secret
helm ctl sso set github --client-id CLIENT_ID --client-secret-stdin --enabled true < /path/to/secret
helm ctl sso unlink github --user USER_ID
```

The CLI reads a new password from redirected input. Protect the file and delete it when finished. The CLI defaults new users to viewer and new keys to read. Only key creation returns the secret. Renaming changes the label alone. Labels are trimmed and must be unique ignoring ASCII case. Reserved internal node key names are rejected. The delete commands take the user ID or key ID.

Use `helm ctl sso set < provider.json` to replace the legacy OIDC configuration, or `helm ctl sso set <provider> ...` to manage `google`, `entra`, `github`, or `oidc` independently. Omitted secrets are retained only for the same issuer and client ID. Configuration reads redact secrets.

### Role & API Key Scope Enforcement and Interactive API Docs

- **Admin (`admin` role / `admin` key):** Full control over users, API keys, auth mode, SSO providers, node enrollment tokens (`/api/v1/nodes/tokens`), hot backups/restore, system settings/variables, plugins, integrations, libraries, and flows.
- **Operator (`operator` role / `write` key):** Manage libraries, scans, filesystem browsing (`/api/v1/fs/list`, `/api/v1/fs/check`), files, staging verdicts, jobs, flows, automations, and worker nodes. Blocked (`403`) from user/key/SSO admin endpoints, node enrollment tokens, backups, and plugin/integration/settings mutations.
- **Viewer (`viewer` role / `read` key):** Read-only access to dashboards, analytics, libraries, files, jobs, logs, flows, nodes, and interactive API docs (`/api/v1/docs`, `/api/v1/openapi.json`, `/api/v1/auth/verify`). Blocked (`403`) from all mutations, admin listings, node enrollment tokens, backups, and host filesystem browsing. Signed-in users of any role may still manage their own password and own SSO provider links.
