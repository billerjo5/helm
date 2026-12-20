#!/usr/bin/env bash
set -euo pipefail

HELM_BIN="${HELM_BIN:-/usr/local/bin/helm}"

log() {
    printf '[helm-entrypoint] %s\n' "$*" >&2
}

die() {
    printf '[helm-entrypoint] ERROR: %s\n' "$*" >&2
    exit 1
}

# 1. Optional UMASK for newly created media/state files (WRK-248 / WRK-249)
if [ -n "${UMASK:-}" ]; then
    if [[ "$UMASK" =~ ^[0-7]{3,4}$ ]]; then
        umask "$UMASK"
    else
        die "Invalid UMASK '${UMASK}' (expected octal such as 002 or 022)"
    fi
fi

# 2. Container schedule timezone (WRK-250)
if [ -n "${TZ:-}" ]; then
    export TZ
    if [[ "$TZ" != *".."* && -f "/usr/share/zoneinfo/${TZ}" ]]; then
        if [ "$(id -u)" -eq 0 ] && [ -w /etc ]; then
            ln -snf "/usr/share/zoneinfo/${TZ}" /etc/localtime
            printf '%s\n' "$TZ" > /etc/timezone
        fi
    else
        log "Warning: TZ='${TZ}' was not found under /usr/share/zoneinfo; schedule times may fall back to UTC"
    fi
fi

# 3. FFmpeg version selection (WRK-247)
if [ -z "${HELM_FFMPEG_PATH:-}" ] && [ -n "${HELM_FFMPEG_VERSION:-}" ]; then
    req_ver="${HELM_FFMPEG_VERSION}"
    req_lower="$(printf '%s' "$req_ver" | tr '[:upper:]' '[:lower:]')"
    if [ "$req_lower" != "system" ] && [ "$req_lower" != "default" ]; then
        matched_bin=""
        for candidate in \
            "/opt/helm/ffmpeg/${req_ver}/bin/ffmpeg" \
            "/opt/helm/ffmpeg/${req_ver}/ffmpeg" \
            "/usr/local/bin/ffmpeg-${req_ver}" \
            "/usr/bin/ffmpeg-${req_ver}"; do
            if [ -x "$candidate" ]; then
                matched_bin="$candidate"
                break
            fi
        done

        if [ -n "$matched_bin" ]; then
            export HELM_FFMPEG_PATH="$matched_bin"
            log "Selected FFmpeg version '${req_ver}' at ${HELM_FFMPEG_PATH}"
            if [ -z "${HELM_FFPROBE_PATH:-}" ]; then
                cand_dir="$(dirname "$matched_bin")"
                if [ -x "${cand_dir}/ffprobe" ]; then
                    export HELM_FFPROBE_PATH="${cand_dir}/ffprobe"
                elif [ -x "${cand_dir}/ffprobe-${req_ver}" ]; then
                    export HELM_FFPROBE_PATH="${cand_dir}/ffprobe-${req_ver}"
                fi
            fi
        else
            sys_ffmpeg="$(command -v ffmpeg || true)"
            sys_ver_line=""
            if [ -n "$sys_ffmpeg" ]; then
                sys_ver_line="$("$sys_ffmpeg" -version 2>/dev/null | head -n 1 || true)"
            fi
            if [ -n "$sys_ver_line" ] && printf '%s\n' "$sys_ver_line" | grep -Eq "^ffmpeg version n?${req_ver}(\.|[^0-9]|$)"; then
                log "System FFmpeg satisfies HELM_FFMPEG_VERSION=${req_ver}: ${sys_ver_line}"
            else
                die "Requested HELM_FFMPEG_VERSION='${req_ver}' not found (system: '${sys_ver_line:-none}'). Install it into /opt/helm/ffmpeg/${req_ver}/bin/ffmpeg, build with --build-arg FFMPEG_STATIC_URL=..., or set HELM_FFMPEG_PATH explicitly."
            fi
        fi
    fi
fi

# 4. Declare container execution mode (disables self-exec binary replacement)
export HELM_IN_CONTAINER="${HELM_IN_CONTAINER:-true}"

# 5. Resolve container role mode: all | server | node (WRK-021, WRK-253)
role="$(printf '%s' "${HELM_ROLE:-all}" | tr '[:upper:]' '[:lower:]')"
if [ "$#" -gt 0 ] && [ "$1" = "helm" ]; then
    shift
fi

if [ "$#" -eq 0 ]; then
    case "$role" in
        all)
            export HELM_INTERNAL_WORKER="${HELM_INTERNAL_WORKER:-true}"
            set -- server
            ;;
        server)
            export HELM_INTERNAL_WORKER="${HELM_INTERNAL_WORKER:-false}"
            set -- server --no-internal-worker
            ;;
        node)
            set -- node
            ;;
        *)
            die "Invalid HELM_ROLE '${HELM_ROLE}' (expected: all, server, or node)"
            ;;
    esac
elif [[ "$1" == -* ]]; then
    case "$role" in
        all)
            export HELM_INTERNAL_WORKER="${HELM_INTERNAL_WORKER:-true}"
            set -- server "$@"
            ;;
        server)
            export HELM_INTERNAL_WORKER="${HELM_INTERNAL_WORKER:-false}"
            set -- server --no-internal-worker "$@"
            ;;
        node)
            set -- node "$@"
            ;;
        *)
            die "Invalid HELM_ROLE '${HELM_ROLE}' (expected: all, server, or node)"
            ;;
    esac
fi

# 6. Non-root PUID/PGID ownership & privilege drop (WRK-248, WRK-249)
validate_uint() {
    [[ "$1" =~ ^[0-9]+$ ]] || die "Invalid $2='${1}' (must be a non-negative integer)"
}

puid="${PUID:-}"
pgid="${PGID:-}"
if [ -n "$puid" ]; then validate_uint "$puid" "PUID"; fi
if [ -n "$pgid" ]; then validate_uint "$pgid" "PGID"; fi

if [ "$(id -u)" -eq 0 ] && { [ -n "$puid" ] || [ -n "$pgid" ]; }; then
    target_uid="${puid:-1000}"
    target_gid="${pgid:-1000}"

    if [ "$target_uid" -ne 0 ] || [ "$target_gid" -ne 0 ]; then
        target_group="$(getent group "$target_gid" | cut -d: -f1 || true)"
        if [ -z "$target_group" ]; then
            if getent group helm >/dev/null 2>&1; then
                groupmod -o -g "$target_gid" helm
            else
                groupadd -o -g "$target_gid" helm
            fi
            target_group="helm"
        fi

        target_user="$(getent passwd "$target_uid" | cut -d: -f1 || true)"
        if [ -z "$target_user" ]; then
            if id -u helm >/dev/null 2>&1; then
                usermod -o -u "$target_uid" -g "$target_gid" helm
            else
                useradd -o -u "$target_uid" -g "$target_gid" -M -s /usr/sbin/nologin helm
            fi
            target_user="helm"
        fi

        # Preserve GPU render/video group access for VAAPI/QSV when /dev/dri is mounted
        if [ -d /dev/dri ]; then
            for dev in /dev/dri/renderD* /dev/dri/card*; do
                [ -e "$dev" ] || continue
                dev_gid="$(stat -c '%g' "$dev" 2>/dev/null || true)"
                if [ -n "$dev_gid" ] && [ "$dev_gid" != "0" ]; then
                    dev_grp="$(getent group "$dev_gid" | cut -d: -f1 || true)"
                    if [ -z "$dev_grp" ]; then
                        dev_grp="dri-${dev_gid}"
                        groupadd -o -g "$dev_gid" "$dev_grp" 2>/dev/null || true
                    fi
                    usermod -aG "$dev_grp" "$target_user" 2>/dev/null || true
                fi
            done
        fi

        # Ensure Helm-owned writable state directories exist and match PUID:PGID.
        # Intentionally never chown /media mounts.
        for dir_var in \
            "${HELM_HOME:-}" \
            "${HELM_DATA_DIR:-}" \
            "${HELM_LOGS_DIR:-}" \
            "${HELM_CACHE_DIR:-}" \
            "${HELM_NODE_DATA_DIR:-}" \
            "${HELM_NODE_CACHE_DIR:-}"; do
            if [ -n "$dir_var" ]; then
                mkdir -p "$dir_var"
                chown -R "${target_uid}:${target_gid}" "$dir_var"
            fi
        done

        if command -v gosu >/dev/null 2>&1; then
            exec gosu "${target_user}:${target_gid}" "$HELM_BIN" "$@"
        else
            die "PUID/PGID requested (${target_uid}:${target_gid}) but 'gosu' is not installed"
        fi
    fi
fi

exec "$HELM_BIN" "$@"
