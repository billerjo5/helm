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

---

## Hot SQLite Backups & Live Restore

Under **System → Database Backups**:
- **Create Hot Backup (`POST /api/v1/system/backup`):** Uses SQLite `VACUUM INTO` to generate a consistent, compacted point-in-time snapshot without stopping active workers or locking out readers.
- **Download / Delete:** Download any `.db` snapshot directly or remove old snapshots.
- **Live Transactional Restore (`POST /api/v1/system/backups/{name}/restore`):**
  1. Verifies no jobs are currently active.
  2. Automatically creates a **pre-restore safety backup** first.
  3. Validates the target SQLite snapshot schema integrity.
  4. Atomically replaces the live tables inside a transaction and reloads in-memory state — no server restart required.
