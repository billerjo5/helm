# Import libraries from Tdarr

Choose **Import from Tdarr** in Libraries. Use an administrator account if authentication is enabled. In open mode, anyone with console access can use these controls.

## Pick a source

- **Local backup** reads the most recently modified `Backup-version-*.zip` in the first available backup directory. Set `HELM_TDARR_BACKUPS` to the backup directory visible to Helm. Otherwise Helm checks `/tdarr/Backups`, `/app/server/Tdarr/Backups`, then `$HOME/docker/tdarr/server/Tdarr/Backups`. For Docker, mount just the backup directory read-only at `/tdarr/Backups`. Check the backup date before importing.
- **Upload** accepts a Tdarr ZIP containing `DB2/SQL/database.db` or JSON with `libraries` and optionally `flows` arrays. The original ZIP or JSON must fit in 32 MiB and the database in 256 MiB. Each collection is limited to 512 records and 32 MiB. Upload only trusted backups to a trusted Helm instance. A ZIP may contain credentials and private metadata. Helm reads the two configuration tables from a temporary copy and discards the archive.
- **Configured server** reads the URL from `HELM_TDARR_URL`. Use HTTPS on a network. Set `HELM_TDARR_API_KEY` if required by the [Tdarr API](https://docs.tdarr.io/docs/api/). Restart Helm after changing the environment. The client sends only `getAll` requests for `LibrarySettingsJSONDB` and `FlowsJSONDB` to `/api/v2/cruddb`. It refuses redirects.

## Review before enabling

1. Preview the library list and read every warning. Helm never executes scripts or installs plugins during preview. A blocked workflow requires an explicit settings-only import, which disables transcoding and health checks. Recreate unsupported processing rules in Helm before enabling them.
2. Map source, cache and optional output directories to existing absolute paths on the **Helm server**. Folder-to-folder libraries require an output directory, including for settings-only imports. Helm remaps absolute exclusions under a single source when the mount changes. Keep the original paths for libraries with multiple sources and rooted exclusions, or upload a corrected configuration. Container paths can differ. Use a dedicated Helm cache. Keep sources separate from other sources, cache and output directories. Directory checks do not prove worker mount access or available write space.
3. Import the selected libraries. Helm creates the entire batch in one transaction. Each library starts paused with manual staging enabled, no expiry, no automatic quarantine, and both startup scans and folder watching off. Repeated Tdarr library IDs are marked as duplicates. IDs are shared across sources, so check for collisions if migrating several servers.
4. Review the configuration and run a sample on disposable copies first. Keep the original system available. Stop Tdarr processing on those paths before unpausing the corresponding Helm libraries. Check scan and worker settings before turning on automation.

**Undo** removes the batch only while every library is still present, paused, unedited and unused, with no indexed media, jobs or automation references. Helm keeps the import receipt and configuration history. Undo never deletes media. Once a batch has been used, review each library individually.

The importer reads Flow metadata to identify compatibility issues. This release does not import executable Flows, plugin code, node registrations, credentials, jobs, queues or historical statistics. Tdarr itself is left unchanged.

## API

All four endpoints are under `/api/v1/tdarr`. Authentication follows the normal administrator rules.

| Method and path | Purpose |
| --- | --- |
| GET `/status` | Local backup availability and the latest 50 receipts |
| POST `/preview` | Send `{"source":"local"}`, `{"source":"server"}` or `{"source":"upload","data":"<base64>"}` |
| POST `/apply` | Send the preview token and selected items, including path mappings and settings-only decisions |
| POST `/undo` | Send `{"id":"<batch ID>"}` |

Preview tokens live in server memory for up to 15 minutes. Only the latest 16 previews are retained. Restarting Helm invalidates pending previews. A successful apply consumes the whole preview, so preview again to select additional libraries.

Example apply request

```json
{
  "token": "<preview token>",
  "items": [{
    "id": "<Tdarr library ID>",
    "sourcePaths": ["/media/movies"],
    "cacheDir": "/cache/helm",
    "outputDir": null,
    "settingsOnly": true
  }]
}
```
