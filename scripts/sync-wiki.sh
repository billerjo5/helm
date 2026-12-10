#!/usr/bin/env bash
set -euo pipefail

# Mirrors versioned docs/*.md from this repository into the GitHub Wiki (*.wiki.git).
# Usage: ./scripts/sync-wiki.sh [wiki-remote-url]

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DOCS_DIR="$REPO_ROOT/docs"

if [[ ! -d "$DOCS_DIR" ]]; then
  echo "docs/ directory not found at $DOCS_DIR" >&2
  exit 1
fi

if [[ $# -ge 1 ]]; then
  WIKI_URL="$1"
else
  ORIGIN_URL="$(git -C "$REPO_ROOT" remote get-url origin)"
  WIKI_URL="${ORIGIN_URL%.git}.wiki.git"
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

echo "Cloning wiki from $WIKI_URL..."
if ! git clone "$WIKI_URL" "$TMP_DIR/wiki" 2>/dev/null; then
  echo "Wiki repository appears uninitialized; initializing fresh local wiki repo..."
  mkdir -p "$TMP_DIR/wiki"
  git -C "$TMP_DIR/wiki" init -b master
  git -C "$TMP_DIR/wiki" remote add origin "$WIKI_URL"
fi

# Replace markdown files cleanly from docs/
find "$TMP_DIR/wiki" -maxdepth 1 -type f -name '*.md' -delete
cp "$DOCS_DIR"/*.md "$TMP_DIR/wiki/"

# Rewrite intra-doc .md links to GitHub Wiki page links (e.g. (Getting-Started.md) -> (Getting-Started))
python3 - "$TMP_DIR/wiki" <<'PY'
import pathlib, re, sys
root = pathlib.Path(sys.argv[1])
pattern = re.compile(r'\]\(([A-Za-z0-9_-]+)\.md(#[^)]+)?\)')
for md in root.glob('*.md'):
    text = md.read_text(encoding='utf-8')
    updated = pattern.sub(lambda m: f']({m.group(1)}{m.group(2) or ""})', text)
    if updated != text:
        md.write_text(updated, encoding='utf-8')
PY

cd "$TMP_DIR/wiki"
git add -A
if git diff --cached --quiet; then
  echo "GitHub Wiki is already up to date with docs/."
  exit 0
fi

HEAD_SHA="$(git -C "$REPO_ROOT" rev-parse --short HEAD 2>/dev/null || echo 'local')"
git commit -m "Sync Knowledgebase from docs/ ($HEAD_SHA)"
git push origin HEAD
echo "GitHub Wiki synced successfully."
