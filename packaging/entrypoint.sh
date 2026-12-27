#!/usr/bin/env bash
# Start Romeka S: install the database when it is absent, serve it on loopback,
# and run Caddy in front for TLS, the admin SPA and the media bytes.
#
# ROMEKA_MODE=install runs the install and the schema migrations against an
# existing database and stops, which is what DEPLOY.md's upgrade procedure uses.
# ROMEKA_MODE=upgrade runs the same install and then serves, for a host such as
# Portainer where a one-off container is awkward to start (deploy/PORTAINER.md).
#
# The same script is the container entrypoint, so every setting it reads is an
# environment variable the deployment sets (see deploy/.env.example).
set -euo pipefail

DB="${ROMEKA_DB:-/db/romeka.db}"
STORE="${ROMEKA_STORE:-/data/files}"
DIST="${ROMEKA_DIST:-/srv/dist}"
CADDYFILE="${ROMEKA_CADDYFILE:-/etc/caddy/Caddyfile}"
HOST="${ROMEKA_API_HOST:-127.0.0.1}"
PORT="${ROMEKA_API_PORT:-8123}"
BASE_URL="${ROMEKA_BASE_URL:-}"
DOMAIN="${ROMEKA_DOMAIN:-}"

# A container that cannot say where it is cannot serve cookies or JSON-LD links.
if [ -z "$BASE_URL" ]; then
    echo "romeka: ROMEKA_BASE_URL is not set" >&2
    exit 1
fi
if [ -z "$DOMAIN" ]; then
    echo "romeka: ROMEKA_DOMAIN is not set" >&2
    exit 1
fi
# Caddy's `email` option needs a value to parse, so an empty contact is a
# configuration error rather than a silent default addressed to a stranger.
if [ -z "${ROMEKA_ACME_EMAIL:-}" ]; then
    echo "romeka: ROMEKA_ACME_EMAIL is not set" >&2
    exit 1
fi
if [ ! -d "$DIST" ]; then
    echo "romeka: missing the admin bundle at $DIST" >&2
    exit 1
fi
if [ ! -f "$CADDYFILE" ]; then
    echo "romeka: missing the origin config at $CADDYFILE" >&2
    exit 1
fi

# An empty value in the environment means "not configured", but the server reads
# any value present, empty or not: an empty ROMEKA_SMTP_HOST would build a relay
# at "" and log an error on every start. Drop the empty ones so absence reaches
# the server as absence.
for name in ROMEKA_LOG ROMEKA_MAX_BODY_BYTES ROMEKA_REQUEST_TIMEOUT_SECS \
    ROMEKA_SMTP_HOST ROMEKA_SMTP_PORT ROMEKA_SMTP_USER ROMEKA_SMTP_PASSWORD \
    ROMEKA_SMTP_TLS ROMEKA_MAIL_FROM ROMEKA_ARCHIVE_ROOT ROMEKA_DATABASE_URL; do
    if [ -z "${!name:-}" ]; then
        unset "$name"
    fi
done

# A MySQL or MariaDB URL replaces the SQLite file. `-d` must then be absent,
# because clap refuses a path and a URL together and the path would win.
if [ -n "${ROMEKA_DATABASE_URL:-}" ]; then
    DB_ARGS=()
    DB_LABEL="the database at ${ROMEKA_DATABASE_URL##*@}"
else
    DB_ARGS=(-d "$DB")
    DB_LABEL="$DB"
fi

mkdir -p "$(dirname "$DB")" "$STORE"
# The server reads and writes the store as `files` relative to its working
# directory, so it starts in the store's parent and that is the path it serves.
cd "$(dirname "$STORE")"

# `romeka install` creates the schema, seeds the default vocabularies and the
# Base Resource template, writes the first global_admin, and runs the schema
# migrations, which is what an upgrade is. It also rewrites the settings rows it
# owns, installation_title among them, so it is not run on every start: a restart
# would undo every settings change an administrator made.
install() {
    for name in ROMEKA_ADMIN_EMAIL ROMEKA_ADMIN_NAME ROMEKA_ADMIN_PASSWORD; do
        if [ -z "${!name:-}" ]; then
            echo "romeka: $name is not set, so there is no administrator to create" >&2
            exit 1
        fi
    done
    romeka install "${DB_ARGS[@]}" \
        --email "$ROMEKA_ADMIN_EMAIL" \
        --name "$ROMEKA_ADMIN_NAME" \
        --password "$ROMEKA_ADMIN_PASSWORD" \
        --title "${ROMEKA_TITLE:-Romeka S}" \
        --time-zone "${ROMEKA_TIME_ZONE:-UTC}" \
        --locale "${ROMEKA_LOCALE:-en}"
}

# Whether the first install is still to do. An install makes the administrator last, so a database
# without a user is a new one, or one whose first start was cut short. A database that cannot be
# read is not a new one: the server says what is wrong with it. One that has no user on purpose is
# served as it is when .env names no administrator.
first_start() {
    if [ -z "${ROMEKA_DATABASE_URL:-}" ] && [ ! -s "$DB" ]; then
        return 0
    fi
    local users
    if users="$(romeka user list "${DB_ARGS[@]}" 2>&1)"; then
        [ "$users" = "no users" ] && [ -n "${ROMEKA_ADMIN_EMAIL:-}" ]
    else
        # What SQLite, and what MySQL and MariaDB, say of a table that is not there.
        case "$users" in
            *"no such table"* | *"doesn't exist"*) return 0 ;;
            *) return 1 ;;
        esac
    fi
}

case "${ROMEKA_MODE:-serve}" in
    serve)
        if first_start; then
            echo "romeka: $DB_LABEL has no user, installing" >&2
            install
        fi
        ;;
    install)
        # DEPLOY.md's upgrade runs this against an existing database, in a
        # one-off container, with the service stopped.
        echo "romeka: installing into $DB_LABEL" >&2
        install
        exit 0
        ;;
    upgrade)
        # The migrations run before the server starts, so no request meets the
        # old schema. Every start in this mode rewrites the settings rows the
        # install owns, so the mode is set back to serve once the upgrade is up.
        echo "romeka: upgrading $DB_LABEL, then serving" >&2
        install
        ;;
    *)
        echo "romeka: ROMEKA_MODE must be serve, install or upgrade, not ${ROMEKA_MODE:-}" >&2
        exit 1
        ;;
esac

# The files are for the pages that are open during the next upgrade, and this server does not need
# them. So a full disk is no reason to refuse the start.
romeka-keep-bundle "$DIST" "${ROMEKA_KEPT_BUNDLES:-/srv/caddy/bundles}" \
    || echo "romeka: the admin files of this image were not kept for open pages" >&2

echo "romeka: serving $HOST:$PORT with base URL $BASE_URL, the origin on :80 and :443" >&2
# `--store` names the store the import and undo jobs write too: the server
# starts each job as `romeka job run` with this store, the database and
# ROMEKA_ARCHIVE_ROOT, so the job and the server read the same files.
#
# The server refuses to start when the store has none of the files the database
# names, which is a volume that is not mounted. ROMEKA_WITHOUT_FILES=1 serves anyway.
SERVE_ARGS=()
if [ -n "${ROMEKA_WITHOUT_FILES:-}" ]; then
    SERVE_ARGS=(--without-files)
fi
romeka serve "${DB_ARGS[@]}" --host "$HOST" --port "$PORT" --base-url "$BASE_URL" --store "$STORE" \
    "${SERVE_ARGS[@]}" &
serve_pid=$!

caddy run --config "$CADDYFILE" --adapter caddyfile &
caddy_pid=$!

# A server that runs and answers nothing ends no process, so no restart policy sees it. Ask it, as the
# image's HEALTHCHECK does, and kill it when it stays silent: only a KILL ends a process that hangs.
# /health and not /ready, because a restart does not bring back a database or a disk. The count begins
# with the first answer, so a server that takes long to start is left alone.
watch_server() {
    local answered="" misses=0
    while sleep "${ROMEKA_WATCH_SECS:-30}"; do
        if curl --silent --fail --noproxy '*' --max-time 10 --output /dev/null "http://$HOST:$PORT/health"; then
            answered=yes
            misses=0
        elif [ -n "$answered" ]; then
            misses=$((misses + 1))
        fi
        if [ "$misses" -ge "${ROMEKA_WATCH_MISSES:-5}" ]; then
            echo "romeka: the server gave no answer $misses times, so it is stopped" >&2
            kill -KILL "$serve_pid" 2>/dev/null || true
            return
        fi
    done
}
watch_server &
watch_pid=$!

# The TERM reaches the server, which passes it to each job it started and waits
# up to 50 s for them (an import run ends after the record in hand), so wait
# for it: once this script exits, the kernel kills whatever is left. The watch
# ends first, because a server that stops gives no answers.
shutdown() {
    kill "$watch_pid" "$serve_pid" "$caddy_pid" 2>/dev/null || true
    wait "$serve_pid" "$caddy_pid" 2>/dev/null || true
}
trap shutdown EXIT TERM INT

# Exit when either process dies, so the restart policy sees a stop rather than a
# half-dead service answering 502.
wait -n "$serve_pid" "$caddy_pid"
