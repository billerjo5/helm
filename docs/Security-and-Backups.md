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

### Optional OpenID Connect (OIDC / External SSO)

Helm supports optional OpenID Connect SSO alongside local break-glass authentication (configured under **System → Security → External SSO (OpenID Connect / OIDC)** or `GET/PUT /api/v1/auth/oidc/config`):
- **Standards-Compliant Flow:** Auto-discovers `{issuerUrl}/.well-known/openid-configuration`, enforces **PKCE (`S256`)**, validates `state` against both a one-time server store and `HttpOnly` cookie, verifies asymmetric ID token signatures (`RS256`/`ES256`/`PS256`/`EdDSA`) directly against `jwks_uri` (blocking `alg: none` and symmetric downgrade attacks), and verifies `iss`, `aud`, `exp`, and `nonce`.
- **Anti-Hijack Identity Linking:** External identities are bound strictly by `(issuer, subject)` in `oidc_identities`. Auto-provisioned SSO accounts never take over existing local password accounts (deriving a `-sso` suffix on username collision) and receive a non-loginable sentinel hash (`!oidc-only`).
- **Group-to-Role Mapping:** Map any OIDC claim (default `groups`) to Helm `admin`, `operator`, or `defaultRole` (`viewer`/`operator`/`admin`), with optional role sync on login (respecting last-admin protection).
- **Break-Glass Safety:** Local username/password sign-in remains available on the sign-in screen even when OIDC is enabled.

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
helm ctl user get USER_ID
helm ctl user login-methods USER_ID
helm ctl user set-role USER_ID operator
helm ctl api-key list
helm ctl api-key create reporting --scope read --expires-in-days 30
helm ctl api-key rename KEY_ID weekly-reports
helm ctl sso providers
helm ctl sso list
```

The CLI reads a new password from redirected input. Protect the file and delete it when finished. The CLI defaults new users to viewer and new keys to read. Only key creation returns the secret. Renaming changes the label alone. Labels are trimmed and must be unique ignoring ASCII case. The delete commands take the user ID or key ID.

Use `helm ctl sso set < provider.json` to replace the OIDC configuration. The JSON follows `PUT /api/v1/auth/oidc/config`. Omitted secrets are retained only for the same issuer and client ID. Configuration reads redact secrets.
