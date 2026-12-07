#!/usr/bin/env node
/**
 * Checks all Tdarr API endpoints used by Tdarr Helm against the live Tdarr server's
 * OpenAPI 3.0.3 schema (/api/v2/public/api-docs/json).
 * Run after updating Tdarr to immediately detect any renamed or removed endpoints.
 */
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const TDARR_URL = (process.env.TDARR_SERVER_URL || 'http://127.0.0.1:8266').replace(/\/+$/, '');

// Parse REQUIRED_API_PATHS directly from src/api/tdarr.ts so there is a single source of truth
const src = fs.readFileSync(path.join(__dirname, '../src/api/tdarr.ts'), 'utf8');
const matches = [...src.matchAll(/\{\s*method:\s*'(\w+)',\s*path:\s*'([^']+)',\s*feature:\s*'([^']+)'\s*\}/g)];

if (matches.length === 0) {
  console.error('Could not parse REQUIRED_API_PATHS from src/api/tdarr.ts');
  process.exit(2);
}

const statusRes = await fetch(`${TDARR_URL}/api/v2/status`);
const status = await statusRes.json();
const specRes = await fetch(`${TDARR_URL}/api/v2/public/api-docs/json`);
const spec = await specRes.json();

console.log(`Tdarr Server: v${status.version} (${status.serverEngine || 'unknown'}) at ${TDARR_URL}`);
console.log(`OpenAPI paths published: ${Object.keys(spec.paths || {}).length}`);
console.log(`Checking ${matches.length} required endpoints...\n`);

let missing = 0;
for (const [, method, ep, feature] of matches) {
  const pathSpec = spec.paths?.[ep];
  const ok = Boolean(pathSpec && method.toLowerCase() in pathSpec);
  if (!ok) {
    missing++;
    console.log(`  [MISSING] ${method.toUpperCase()} ${ep}  (${feature})`);
  }
}

if (missing === 0) {
  console.log(`ALL ${matches.length}/${matches.length} required Tdarr API endpoints verified OK.`);
  process.exit(0);
} else {
  console.log(`\n${missing} endpoint(s) missing or changed after Tdarr update.`);
  process.exit(1);
}
