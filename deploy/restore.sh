#!/usr/bin/env bash
# Replace the database and the media store from an archive backup.sh wrote.
#
#     cd deploy && ./restore.sh backup-20261017T120000Z.tar
#
# The service is stopped for the restore: it replaces the database file and
# mirrors the store, and a running server holds the database open. Everything
# the archive holds is checked against its manifest before anything is written,
# and the store is mirrored, so a file the archive does not hold is removed.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")"

archive="${1:-}"
if [ -z "$archive" ] || [ ! -f "$archive" ]; then
    echo "restore: usage: ./restore.sh ARCHIVE" >&2
    exit 1
fi

# The archive is read into the database volume over stdin. A bind mount of the
# host directory would need that directory and the file in it to be readable by
# the container's user, which an operator's own backup directory often is not.
# The name is hidden, and the copy is removed again whatever ends this script: the
# service writes to the same volume, and a full disk stops it.
staged='$(dirname "$ROMEKA_DB")/.restore-archive.tar'
remove_staged() {
    docker compose run --rm --no-deps --entrypoint /bin/sh -T romeka \
        -c "rm -f $staged" \
        || echo "restore: could not remove .restore-archive.tar from the database volume" >&2
}
trap remove_staged EXIT

echo "restore: reading $archive into the container"
if ! docker compose run --rm --no-deps --entrypoint /bin/sh -T romeka \
    -c "cat > $staged" < "$archive"; then
    echo "restore: $archive could not be read into the container and nothing was changed" >&2
    exit 1
fi

# The office worker uses the same database and store, when the compose files name it.
echo "restore: stopping the service"
# shellcheck disable=SC2046
docker compose stop romeka $(docker compose config --services | grep -x office-worker || true)

# The database and store paths come from the container's own environment, which
# is what .env sets, so this script and the service cannot disagree about them.
status=0
docker compose run --rm --no-deps --entrypoint /bin/sh -T romeka \
    -c "exec romeka restore --database \"\$ROMEKA_DB\" --store \"\$ROMEKA_STORE\" --in $staged --force" \
    || status=$?

remove_staged
trap - EXIT

# Exit 3 is an archive that was refused before anything changed, so the old state can serve.
if [ "$status" -ne 0 ] && [ "$status" -ne 3 ]; then
    echo "restore: the restore failed part way, so the service stays stopped" >&2
    exit "$status"
fi

echo "restore: starting the service"
docker compose up --detach

if [ "$status" -ne 0 ]; then
    echo "restore: $archive was refused and nothing was changed" >&2
    exit 1
fi
echo "restore: restored $archive; watch the log with docker compose logs --follow romeka"
