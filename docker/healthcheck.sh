#!/usr/bin/env bash
set -euo pipefail

HELM_BIN="${HELM_BIN:-/usr/local/bin/helm}"
role="$(printf '%s' "${HELM_ROLE:-}" | tr '[:upper:]' '[:lower:]')"

is_node_mode=false
if [ "$role" = "node" ]; then
    is_node_mode=true
elif [ -r /proc/1/cmdline ] && tr '\0' ' ' < /proc/1/cmdline | grep -Eq '(^|/)helm[[:space:]]+node([[:space:]]|$)'; then
    is_node_mode=true
fi

if [ "$is_node_mode" = "true" ]; then
    node_data_dir="${HELM_NODE_DATA_DIR:-}"
    if [ -z "$node_data_dir" ] && [ -n "${HELM_HOME:-}" ]; then
        node_data_dir="${HELM_HOME}/data"
    fi
    if [ -z "$node_data_dir" ]; then
        if [ -d /node-data ]; then
            node_data_dir="/node-data"
        else
            node_data_dir="/data"
        fi
    fi
    exec "$HELM_BIN" node healthcheck \
        --data-dir "$node_data_dir" \
        --max-age-secs "${HELM_NODE_HEALTH_MAX_AGE_SECS:-45}"
fi

port="${HELM_PORT:-8484}"
base_path="${HELM_BASE_PATH:-}"
base_path="${base_path%/}"
if [ -n "$base_path" ] && [[ "$base_path" != /* ]]; then
    base_path="/${base_path}"
fi

host_raw="${HELM_HOST:-0.0.0.0}"
case "$host_raw" in
    "::1"|"[::1]")
        url="http://[::1]:${port}${base_path}/health"
        ;;
    *)
        url="http://127.0.0.1:${port}${base_path}/health"
        ;;
esac

exec curl -fsS --max-time 4 "$url" >/dev/null
