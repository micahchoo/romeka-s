# Deploying Romeka S

One container runs everything. Inside it, `romeka serve` answers on
`127.0.0.1:8123` and Caddy terminates TLS on `:80` and `:443`, serves the admin
SPA out of the image, serves the media files out of the store volume once the
server allows each one, and forwards `/api`, `/api-context`, `/assets`, `/s`, `/health` and `/ready` to the
server. Only 80 and 443 leave the container.

Three volumes hold the state:

| Volume | Inside the container | What it holds |
| --- | --- | --- |
| `romeka-db` | `/db` | `romeka.db` with its `-wal` and `-shm` sidecars |
| `romeka-files` | `/data` | the store root `files/`, holding `original/` and the thumbnail directories |
| `romeka-caddy` | `/srv/caddy` | the ACME account and the certificate, and for a week the admin files of each replaced image, so a page that was open during an upgrade goes on |

`docker compose down` keeps all three. `docker compose down --volumes` destroys
them, so take a backup first.

Every setting lives in `deploy/.env`, and `deploy/.env.example` documents each
one. The numbered procedures below are for a deployment that already exists,
except the first one.

## Every setting, and who reads it

| Variable | Read by | Notes |
| --- | --- | --- |
| `ROMEKA_DOMAIN` | Caddy | the name the certificate is issued for |
| `ROMEKA_BASE_URL` | the server | the public origin; the entrypoint passes it as `--base-url`, and the command line wins over the environment |
| `ROMEKA_ACME_EMAIL` | Caddy | the ACME account contact; an empty value stops the origin from parsing its config |
| `ROMEKA_TRUSTED_PROXIES` | Caddy | the proxies in front whose `X-Forwarded-For` is believed, as CIDR ranges or `private_ranges`. Empty trusts none. Caddy sets `X-Real-IP` from the result, which is the address the login limit counts |
| `ROMEKA_HTTP_PORT`, `ROMEKA_HTTPS_PORT` | compose | the host ports to publish; the container listens on 80 and 443 |
| `ROMEKA_IMAGE` | compose | the tag to run, which is what a rollback changes |
| `ROMEKA_ADMIN_EMAIL`, `ROMEKA_ADMIN_NAME`, `ROMEKA_ADMIN_PASSWORD` | the entrypoint | the first administrator, read only by an install |
| `ROMEKA_TITLE`, `ROMEKA_TIME_ZONE`, `ROMEKA_LOCALE` | the entrypoint | written by an install; the install rewrites them every time it runs |
| `ROMEKA_LOG` | the server | `off`, `error`, `warn`, `info`, `debug` or `trace` |
| `ROMEKA_MAX_BODY_BYTES` | the server | the request body cap; Caddy sets no smaller one |
| `ROMEKA_REQUEST_TIMEOUT_SECS` | the server | seconds a request may run before the server answers 408; an upload that keeps arriving, the create of an item or a media, and a delete start them again |
| `ROMEKA_SMTP_HOST`, `ROMEKA_SMTP_PORT`, `ROMEKA_SMTP_USER`, `ROMEKA_SMTP_PASSWORD`, `ROMEKA_SMTP_TLS`, `ROMEKA_MAIL_FROM` | the server | mail; with no host the messages go to the log |
| `ROMEKA_DB`, `ROMEKA_STORE` | the entrypoint and the server | the database file and the store root, which the volumes in `compose.yaml` are mounted at. The entrypoint passes the store as `serve --store`, and the server passes it on to every job process. `ROMEKA_STORE` is always a path, never the backend |
| `ROMEKA_STORE_BACKEND` | the server and every job | `local` (the default) or `s3`. With `s3` the files go to the bucket below, and `ROMEKA_STORE` holds nothing |
| `ROMEKA_S3_ENDPOINT`, `ROMEKA_S3_BUCKET`, `ROMEKA_S3_REGION`, `ROMEKA_S3_ACCESS_KEY`, `ROMEKA_S3_SECRET_KEY`, `ROMEKA_S3_PUBLIC_BASE`, `ROMEKA_S3_URL_TTL_SECS` | the server and every job | the bucket, its key pair, an optional CDN for plain URLs, and the signed URL lifetime (default 14400 seconds, enough for one long video; at most one week). [`docs/operator-guide.md`](../docs/operator-guide.md), Object storage, gives the URL rules and the bucket policy. `compose.yaml` passes each of them from `.env` |
| `ROMEKA_ARCHIVE_DIR` | `compose.archive.yaml` | the host folder the import reads, mounted read-only at `/archive`; used only with that file |
| `ROMEKA_ARCHIVE_ROOTS`, `ROMEKA_ARCHIVE_ROOT` | the server and every job | the server folders an import may read. `ROMEKA_ARCHIVE_ROOTS` holds `name=path` pairs separated by `;`; `ROMEKA_ARCHIVE_ROOT` is the root named `archive`. `compose.archive.yaml` sets `ROMEKA_ARCHIVE_ROOT` to `/archive`; neither compose file passes `ROMEKA_ARCHIVE_ROOTS`, so add it to the `environment` block for more roots. With no root, the Import page still takes files and lists uploaded from the browser |
| `ROMEKA_OFFICE_IMAGE`, `ROMEKA_OFFICE_INTERVAL_SECS` | `compose.office.yaml` | the office worker's image tag (build it from the same commit as `ROMEKA_IMAGE`) and the seconds between its full passes, which also retry failed copies (default 3600); it looks for new files each minute; used only with that file |
| `ROMEKA_API_HOST`, `ROMEKA_API_PORT` | the server and Caddy | the loopback address the server binds and the origin forwards to. The image sets `127.0.0.1:8123`; they are not in the compose environment block, so setting them in `.env` changes nothing. |
| `ROMEKA_CONFIG` | the server | names a JSON config file. This deployment does not set it: the variables above cover every key it can hold. |
| `ROMEKA_MODE` | the entrypoint | `serve` (the default), `install`, or `upgrade`, which installs and then serves; set per command, not in `.env`. [`PORTAINER.md`](PORTAINER.md) uses `upgrade` |
| `ROMEKA_DATABASE_URL` | the server and every job | a MySQL or MariaDB database instead of the SQLite file. When it is set, the entrypoint installs and serves with it and ignores `ROMEKA_DB`. `compose.yaml` does not pass it from `.env`: add it to the `romeka` service's environment. `compose.yaml` carries a commented MySQL service that shows how. The office worker of `compose.office.yaml` always opens the SQLite file at `ROMEKA_DB`. To run on a server, read [`docs/operator-guide.md`](../docs/operator-guide.md), MySQL and MariaDB; `romeka backup` below refuses a MySQL database |

An empty value in `.env` means "not configured". The entrypoint drops the empty
ones before it starts the server, because the server reads any value that is
present: an empty `ROMEKA_SMTP_HOST` would build a relay at the empty address.

## What you need

- A server that runs Docker with the compose plugin (`docker --version` and
  `docker compose version`).
- A domain whose A or AAAA record points at that server.
- Ports 80 and 443 reachable from the internet. Caddy answers the ACME challenge
  on 80 and serves the site on 443.
- An email address for certificate-expiry notices.

## 1. First deployment, to a signed-in administrator

1. Copy the settings and edit them:

   ```
   cd deploy
   cp .env.example .env
   ```

   Set `ROMEKA_DOMAIN` to your domain, `ROMEKA_BASE_URL` to the same origin
   with its scheme, `ROMEKA_ACME_EMAIL` to your address, and the three
   `ROMEKA_ADMIN_*` values to the account you want to sign in with.

2. Start it:

   ```
   docker compose up --detach --build
   ```

   The first start of an empty deployment writes the schema, the four default
   vocabularies, the Base Resource template and the first administrator. It logs
   `romeka: /db/romeka.db has no user, installing` while it does. If this start is
   cut short, the next one finishes the installation.

3. Wait for the health check to pass:

   ```
   docker compose ps
   ```

   `STATUS` reads `Up ... (healthy)` within a minute of the container starting.

4. Read the log if it does not:

   ```
   docker compose logs --follow romeka
   ```

5. Check the origin is answering:

   ```
   curl -fsS https://collections.example.org/health
   ```

   The answer is `{"status":"ok"}`.

6. Open `https://collections.example.org/` and sign in with the administrator
   address and password from `.env`.

`ROMEKA_BASE_URL` must be the origin the browser uses, scheme and port
included, and it must match `ROMEKA_DOMAIN`. The session cookie is
`SameSite=Lax`, so the server accepts a cookie-carrying write only from that
origin, and the server refuses to answer a cookie write from any other one with
403. Every JSON-LD `@id` is built from it too. A wrong base URL looks like a
server bug: the page loads and sign-in fails. `deploy/smoke.sh` fails on exactly
that check.

## 2. TLS

There is no certificate step. Caddy requests one for `ROMEKA_DOMAIN` from Let's
Encrypt the first time it starts, answers the challenge on port 80, renews it
before it expires, and stores the account and the certificate in the
`romeka-caddy` volume. Two consequences:

- Keep the `romeka-caddy` volume. Losing it means every certificate is reissued,
  and a certificate authority rate-limits that.
- Port 80 must stay reachable. It carries the challenge and the redirect to
  HTTPS.

To see what Caddy holds:

```
docker compose exec romeka ls /srv/caddy/data/caddy/certificates
```

If no certificate arrives:

1. Check the name resolves here: `dig +short collections.example.org`.
2. Check nothing else holds 80 or 443 on the host: `docker compose ps` and
   `sudo ss -ltnp | grep -E ':(80|443)'`.
3. Read the reason in the log: `docker compose logs romeka | grep -i -E 'certificate|acme|error'`.

For a local deployment with no public name, set `ROMEKA_DOMAIN=localhost` and
`ROMEKA_BASE_URL=https://localhost:<published port>`. Caddy issues an internal
certificate that no public authority signed, so a browser warns; `deploy/smoke.sh`
uses `curl --insecure` and needs no warning-free certificate.

## 3. Mail

Mail is optional. With no `ROMEKA_SMTP_HOST` the server writes the invitation
and the password-reset link to its log and returns the link to the administrator
who asked for it, so a deployment with no relay still onboards users.

To send mail, set the block in `.env` and recreate the container:

```
ROMEKA_SMTP_HOST=smtp.example.org
ROMEKA_SMTP_PORT=587
ROMEKA_SMTP_USER=mailer
ROMEKA_SMTP_PASSWORD=
ROMEKA_SMTP_TLS=starttls
ROMEKA_MAIL_FROM=no-reply@collections.example.org
```

```
docker compose up --detach
```

Then use the "forgot password" link on the sign-in page and watch for the
message:

```
docker compose logs --follow romeka | grep -i mail
```

## 4. Backup

1. Take a backup:

   ```
   ./backup.sh
   ```

   It writes `backup-<UTC stamp>.tar` in this directory and prints what it holds.
   The service keeps serving while it runs, and people can add and delete
   records. `romeka backup` reads the store, then copies the database through one
   SQLite read transaction (`VACUUM INTO`), then adds the files that came since,
   and checks that the archive holds the file of every media row in that copy.

   The archive can also hold files of records that somebody deleted while the
   backup ran, private ones too. A sweep finds them after a restore. It skips
   files younger than ten minutes, and a restore writes every file anew, so wait
   ten minutes after the restore. Then `romeka media sweep` lists them and
   `romeka media sweep --delete` removes them.

   A store that has lost a file is refused with the name of the file. Put the
   file back, or delete its media, and run the backup again.

2. Name the archive when you want a fixed name:

   ```
   ./backup.sh /srv/backups/romeka.tar
   ```

3. Look inside one without restoring it:

   ```
   tar --list --file backup-20261017T120000Z.tar
   ```

4. Copy it off the machine. The archive is the whole state, so it is the only
   thing a disaster recovery needs besides `.env` and this directory.

A nightly backup needs one line in the operator's crontab:

```
0 3 * * * cd /srv/romeka-s/deploy && ./backup.sh /srv/backups/romeka-$(date +\%F).tar >> /var/log/romeka-backup.log 2>&1
```

The dashboard tells an administrator when a backup failed, when there is no new
one for 8 days, when stored files are missing, and when a job failed. For a mail
as well, on a host where cron can send mail, add this line. It says nothing when
all is well:

```
0 8 * * * cd /srv/romeka-s/deploy && docker compose exec -T romeka sh -c 'romeka check --database "$ROMEKA_DB" --store "$ROMEKA_STORE"' > /dev/null
```

`backup.sh` refuses to overwrite an archive, so a repeated name fails loudly
instead of replacing a good backup.

## 5. Restore

Restore replaces the database and mirrors the store, so it is a rollback to the
moment the archive was taken. The service is stopped for the duration, because
restore replaces the database file and a running server holds it open.

1. Take a fresh backup first, so the state you are about to replace is not lost:

   ```
   ./backup.sh before-restore.tar
   ```

2. Restore:

   ```
   ./restore.sh backup-20261017T120000Z.tar
   ```

   The script stops the service (and the office worker, when `COMPOSE_FILE` in
   `.env` names `compose.office.yaml`; stop it yourself when you name the files
   with `-f`), verifies every checksum in the archive against
   the bytes it holds, writes the database and the store, and starts the service
   again. The store is mirrored rather than merged, so a file that was uploaded
   after the archive was taken is removed. If the archive lacks a file that a
   media row names, as one of an older version can, the restore prints its name
   and goes on.

   If a checksum is wrong, nothing is changed: the script starts the service
   again with the data it had, and exits 1. If the restore fails later, when it
   has begun to write, the service stays stopped. Correct the cause and run the
   script again. A full disk before that point also changes nothing.

   A restore that was killed leaves its unpacked archive in the files volume, and
   the next restore prints its name. When no other restore runs, delete it with
   the name it printed:

   ```
   docker compose run --rm --no-deps --entrypoint rm romeka -r /data/.romeka-restore-...
   ```

   A backup from before an upgrade needs the migrations of the image that you run
   now. The server does not start without them. If its log says that migrations
   are missing, run step 3 of procedure 6.

3. Check it is healthy and the accounts are back:

   ```
   docker compose ps
   docker compose exec romeka romeka user list -d /db/romeka.db
   ```

4. Sign in and check the content that changed last is back.

To move a deployment to another machine, install the repository and `.env` on
the new server, run `docker compose up --detach --build` with the empty volumes,
then run `./restore.sh` with the archive. Do not skip the restore: the new
machine starts empty.

## 6. Upgrade

An upgrade is a new image plus the schema migrations, in that order, with the
service stopped for the migration.

1. Back up, and keep that archive under a name you will recognise:

   ```
   ./backup.sh before-upgrade-4.4.0.tar
   ```

2. Build or fetch the new image under a new tag, and set `ROMEKA_IMAGE` in
   `.env` to it. Building from source on the server keeps the previous image
   tagged and available for a rollback:

   ```
   docker build --file ../packaging/Dockerfile --tag romeka-s:4.4.0 ..
   ```

   Then `ROMEKA_IMAGE=romeka-s:4.4.0` in `.env`.

3. Stop the service and run the migration:

   ```
   docker compose stop romeka
   docker compose run --rm --no-deps -e ROMEKA_MODE=install romeka
   docker compose up --detach
   ```

   `ROMEKA_MODE=install` runs `romeka install` against the existing database,
   which applies the schema migrations, and stops without starting a server.
   The one-off container runs the new image, so the migrations are the new
   release's. If you leave this step out, the server does not start: its log
   names the migrations that are missing. Run this step then.

4. Check it: `docker compose ps`, then `curl -fsS https://collections.example.org/health`,
   then sign in.

`install` rewrites the settings rows it owns from `.env`: the installation
title, the administrator email, the time zone and the locale. Keep those values
accurate in `.env`, and expect a title you changed in the admin interface alone
to come back as `ROMEKA_TITLE`. The rows a server manages as content, the
users, the items and the media, are untouched, and an existing administrator's
password is not changed by an install.

## 7. Rollback

Rollback is the previous image plus the database from before the upgrade.

1. Point `.env` back at the previous image tag: `ROMEKA_IMAGE=romeka-s:4.3.0`.
2. Restore the archive from step 1 of the upgrade:

   ```
   ./restore.sh before-upgrade-4.4.0.tar
   ```

3. Check it: `docker compose ps`, then sign in.

If the upgrade changed no schema, step 2 is unnecessary and setting
`ROMEKA_IMAGE` back is the whole rollback. If it did, the log of the older
server tells you which of two cases you have:

- It starts and names the migrations it does not know. Those only added to the
  database. You can work, but what the newer version recorded there is not kept
  up to date. When in doubt, restore.
- It stops and says that it cannot work with the database. Do step 2, or go back
  to the newer image.

To go back to version 0.2.1 or older, always do step 2.

## 8. What this deployment expects of you

- The base URL is the site's origin. It drives the session cookie and every
  `@id`, and a mismatch breaks sign-in. See the end of procedure 1.
- The store is a volume and the origin serves it, so media bytes are only
  present if the store holds them. A restore mirrors the store, and an upgrade
  never touches it.
- Caddy asks the server about every `/files/` request before it serves the
  file (`forward_auth` to `GET /api/romeka/files/allow`). A file of a private
  item or media is served only to a signed-in user who may see it, or to a
  request whose query string carries that user's API key pair. Everyone else
  gets 403. A file that no media or asset row names is a 404, so a file left in
  the store after its row was deleted is no longer served. The same answer
  carries the media's stored type and, for an original, the `o:source` name as
  an inline `Content-Disposition`, so the extension never decides the type.
  Private files carry `Cache-Control: private` and `Vary: Cookie`; a public
  original carries `Cache-Control: public, max-age=31536000, immutable`, since
  its name is a content id no later write reuses. Every file carries
  `X-Content-Type-Options: nosniff`, and HTML, SVG and XML files carry
  `Content-Security-Policy: sandbox`. Measured on a loopback Caddy 2.11 with a
  release server, the check adds about 0.1 ms to a public JPEG.
- The proxy passes the `Origin`, `Referer` and `Cookie` headers through
  unchanged. If you put another proxy in front of this one, it must do the
  same, or every signed-in write is refused with 403.
- Two processes run in the container, the server and Caddy, and the entrypoint
  exits when either dies, so `restart: unless-stopped` restarts a half-dead
  service rather than leaving it answering 502.
- Nothing outside the three volumes and `/tmp` is written, and the container
  filesystem is read-only. An override that writes elsewhere needs a mount.
- Sessions live in the database, not in the container, so a restart does not
  sign anyone out.

Two processes run as a rule, and more while an import works. The server
starts each import job (a run, an undo, a rescan of a large folder, the unzip
of an uploaded ZIP) as `romeka job run <id>`, a child process with the same
database, store, base URL and archive roots, and the child exits when its job
ends. An archive folder is mounted read-only: an import reads it and writes
only to the store and the database.

Files uploaded from the browser go to the import's staging area,
`staging/<importId>/` in the store (local or the bucket), never under the
public `/files` prefix. The upload limits are the settings
`import_upload_max_file` (2 GB) and `import_upload_max_total` (50 GB per
import). `romeka serve` sweeps staging hourly: 30 days after an import is done
or undone, 7 days after a draft was last saved (`import_staging_keep_days`,
`import_draft_staging_keep_days`).

To let the import read a server folder, set `ROMEKA_ARCHIVE_DIR` in `.env` and
start with both files:

```
docker compose -f compose.yaml -f compose.archive.yaml up -d
```

To make PDF copies of office documents (DOC, DOCX, ODT, RTF, XLS, XLSX, ODS,
PPT, PPTX, ODP), add the office worker. It is a second container built from the
`office-tools` image, with LibreOffice, vips, libraw and ghostscript, and it
shares the database and store volumes. Each minute it looks for a copy the
server recorded as `needs soffice, not installed` (or another tool it has) and
makes it. Each `ROMEKA_OFFICE_INTERVAL_SECS` it also tries failed copies again:

```
docker compose -f compose.yaml -f compose.archive.yaml -f compose.office.yaml up -d
```

Stop the worker with the server before an upgrade's migration, because it
writes to the same database. Set `ROMEKA_IMAGE` and `ROMEKA_OFFICE_IMAGE` to
the same version: the two containers tell each other through a lock file
beside the database which of them works, and an old version does not hold it.

## 9. Troubleshooting

| Symptom | First check |
| --- | --- |
| `STATUS` is `unhealthy` | `docker compose logs --follow romeka`, then the `-wal` file in the database volume |
| The log says `the server gave no answer` | the server hung, so the container ended it and started again: read the lines before |
| The browser warns about the certificate | procedure 2, and whether `ROMEKA_DOMAIN` is the name in the address bar |
| Sign-in fails on a page that loads | `ROMEKA_BASE_URL` against the address bar, character for character |
| 403 on a save | `ROMEKA_BASE_URL`, then any proxy in front of this one rewriting `Origin` |
| 502 from the origin | the server is down: `docker compose logs romeka` |
| No mail | procedure 3, and whether the log transport is in use |
| The log says `the file store has none of the` files | the files volume is not mounted, or `ROMEKA_STORE` is wrong. Mount it: the container starts by itself. To serve the records without the files, start with `ROMEKA_WITHOUT_FILES=1` |
| The log says that a restore began and did not end | procedure 5, step 2: run `restore.sh` again |
| The container restarts in a loop | the first lines of `docker compose logs romeka`: a missing setting exits 1 before the server starts, and so does a database that lacks a migration (procedure 6, step 3) |

A shell in the container, for anything the CLI covers:

```
docker compose exec romeka bash
romeka key add -d /db/romeka.db --owner admin@example.org
```

## Files in this directory

| File | What it is |
| --- | --- |
| `compose.yaml` | the service, the volumes, the ports and the health check |
| `compose.archive.yaml` | a server folder for the import: the read-only `/archive` mount and `ROMEKA_ARCHIVE_ROOT` |
| `compose.office.yaml` | the office worker: the `office-tools` image, which makes office, RAW, 16-bit TIFF and PostScript copies the server image cannot |
| `Caddyfile` | TLS, the SPA, the media files behind the server's access check, and the routes Caddy forwards |
| `.env.example` | every setting, with its default and a one-line comment |
| `backup.sh` | procedure 4, as one command |
| `restore.sh` | procedure 5, as one command |
| `smoke.sh` | builds the image and proves the whole chain on a local port |
| `portainer/stack.yaml` | the same service as a Portainer stack: a published image, no build and no bind mount |
| `portainer/stack.proxy.yaml` | the Portainer stack behind a proxy that already terminates TLS |
| `PORTAINER.md` | the Portainer runbook |
| `DEPLOY.md` | this file |
