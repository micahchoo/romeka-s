# Operator guide

Audience: whoever starts, watches and backs up an installed instance.

For what an administrator does inside the application, read [`user-guide.md`](user-guide.md). For a
production deployment, with the image, the compose file, a TLS proxy and the rollback procedure, read
[`../deploy/DEPLOY.md`](../deploy/DEPLOY.md). This page is the process itself.

## What runs

One binary.

`romeka serve` answers the `/api` routes, the account routes (`/api/login`, `/api/logout`,
`/api/me`, `/api/password`, `/api/password/forgot`), the public site under `/s/` with its Logout
form at `/logout`, the bundled theme's
files under `/assets/`, and two probes: `/health` for liveness and `/ready`, which runs a query and
answers 503 while storage is unreachable ([`../crates/omeka-server/src/lib.rs`](../crates/omeka-server/src/lib.rs)).

It serves no admin bundle and no stored media bytes. A static origin in front serves the built admin
application at `/` and the media files under `/files/`, asking `GET /api/romeka/files/allow` first
whether each file may be served. That is the arrangement the packaged
deployment uses, and [`deploy/Caddyfile`](../deploy/Caddyfile) is the
working example. `web/admin/e2e/harness/proxy.ts` is another one, in Node.

## Flags, environment and the config file

`romeka serve` takes the address, the base URL, the database and the store. Everything else comes
from the environment or from a file: the log level, the body cap, the request timeout, the mail
settings and the archive roots.
Precedence is defaults, then the file, then the environment, then the two flags the command sets
itself ([`../crates/omeka-server/src/config.rs`](../crates/omeka-server/src/config.rs)).

| Flag | Default | Notes |
| --- | --- | --- |
| `-d PATH` | one of the two is required | the SQLite database file |
| `--database-url URL` | `ROMEKA_DATABASE_URL` | a MySQL or MariaDB database instead, `mysql://user:password@host:port/database`. See [MySQL and MariaDB](#mysql-and-mariadb) |
| `--host` | `127.0.0.1` | loopback unless you change it |
| `--port` | `8080` | |
| `--base-url` | `http://<host>:<port>` | the prefix of every `@id`, of every `Link`, and the origin a cookie write must match |
| `--store DIR` | `files` in the working directory | the file store root. The server passes it to every job process it starts |

| Variable | Default | What it sets |
| --- | --- | --- |
| `ROMEKA_CONFIG` | none | a config file to read after the defaults, before the environment |
| `ROMEKA_DATABASE_URL` | none | `--database-url` for every command that takes a database. Environment only, so the password stays out of `ps` |
| `ROMEKA_API_HOST`, `ROMEKA_API_PORT` | `127.0.0.1`, `8123` | the address, unless `--host` / `--port` overrides it |
| `ROMEKA_BASE_URL` | `http://localhost:8123` | unless `--base-url` overrides it |
| `ROMEKA_LOG` | `info` | the tracing filter |
| `ROMEKA_MAX_BODY_BYTES` | `268435456` | the request body cap, 256 MiB |
| `ROMEKA_REQUEST_TIMEOUT_SECS` | `30` | seconds a request may run; an upload that keeps arriving, the create of an item or a media, and a delete start them again |
| `ROMEKA_SMTP_HOST`, `ROMEKA_SMTP_PORT` | none | an SMTP relay. With no host, mail goes to the log |
| `ROMEKA_SMTP_USER`, `ROMEKA_SMTP_PASSWORD`, `ROMEKA_SMTP_TLS` | none, none, `starttls` | relay credentials and transport security |
| `ROMEKA_MAIL_FROM` | `no-reply@omeka.invalid` | the envelope sender |
| `ROMEKA_ARCHIVE_ROOTS` | none | the folders the archive import reads, as `name=path` pairs separated by `;` (config file key `archive_roots`, an object). Unset or empty, the Import page offers no server folder |
| `ROMEKA_ARCHIVE_ROOT` | none | one more root, named `archive` (config file key `archive_root`) |
| `ROMEKA_STORE_BACKEND` | `local` | `local` keeps files under `--store`; `s3` keeps them in the bucket below. Environment only, no config file key |
| `ROMEKA_S3_ENDPOINT` | none | the S3 service, such as `https://s3.eu-west-1.amazonaws.com` or `http://minio:9000`. Buckets are addressed path style. Required for `s3` |
| `ROMEKA_S3_BUCKET` | none | the bucket. Required for `s3` |
| `ROMEKA_S3_REGION` | `us-east-1` | the region the signatures name. MinIO accepts the default |
| `ROMEKA_S3_ACCESS_KEY`, `ROMEKA_S3_SECRET_KEY` | none | the key pair. Required for `s3`. The secret is never logged or printed |
| `ROMEKA_S3_PUBLIC_BASE` | none | where plain file URLs point instead of the bucket, such as a CDN in front of it |
| `ROMEKA_S3_URL_TTL_SECS` | `900` | how long a signed file URL stays valid, 1 to 604800 seconds |

Two traps. `--base-url` is not cosmetic: every resource link, every `@id` and the `Link` pagination
header are built from it, and the write path checks that a state-changing request carrying the
session cookie comes from that origin. A base URL that names a different host or scheme than the
browser uses breaks sign-in in a way that looks like a bug
([`../crates/omeka-api/src/origin.rs`](../crates/omeka-api/src/origin.rs)). And with no SMTP host the
invite and reset links are written to the request log and returned to the administrator, which is how
an installation without mail still onboards people.

## Data on disk

The database is one SQLite file. The process opens it with foreign keys on, a five second busy
timeout, write-ahead logging and a five connection pool
([`../crates/omeka-db/src/lib.rs`](../crates/omeka-db/src/lib.rs)). Because it is in WAL mode, recent
commits live in the `-wal` sidecar until a checkpoint, which is why the backup tool copies through
the database API rather than the filesystem.

Beside the database are two empty files, `romeka.db-derivatives.lock` and `romeka.db-fixity.lock`.
The derivative worker and the file check lock them while they run, which is how the server and a
second container see whether one is alive. Leave them where they are: a process that finds its file
gone makes another, and then two workers can run at once. They need no backup
([`../crates/omeka-db/src/worker_lock.rs`](../crates/omeka-db/src/worker_lock.rs)).

The file store is a directory tree, `files` beside the database by default:

```
original/<storage_id>.<extension>     the stored file, never changed
large/<storage_id>.jpg                one derivative per thumbnail type
medium/<storage_id>.jpg
square/<storage_id>.jpg
access/<storage_id>.<mp4|m4a|jpg|pdf> the access copy, when the original needs one
asset/<storage_id>.<extension>        an uploaded asset, such as a site logo
```

- `romeka install` is what applies the schema and the migrations. `romeka serve` does not migrate: it
  refuses a database that lacks a migration of its version, and names the migrations. Running `install`
  again against an existing database applies anything new and inserts nothing else, which makes it
  the upgrade step too.
- The server's store root is `--store`, or `files` in the process working directory without it. The
  import commands default their store to `files` beside the database file. Give `serve` and every
  import the same `--store`, or media rows will exist while their files 404
  ([`../crates/omeka-cli/src/commands/serve.rs`](../crates/omeka-cli/src/commands/serve.rs),
  [`../crates/omeka-cli/README.md`](../crates/omeka-cli/README.md)).

## MySQL and MariaDB

The same binary serves a MySQL 8.0 or MariaDB 11 database. Every command that takes `-d` takes the
address of a database server instead; only `backup` and `restore` refuse one. CI runs the storage
suite on MySQL 8.0, MariaDB 11.8 and SQLite, and every other suite on SQLite only. The other tests
for a database server are run by hand: the import suites, part of the server's route tests, and a
script that installs, serves, uploads, searches, imports and undoes
([`../crates/omeka-cli/scripts/mysql-smoke.py`](../crates/omeka-cli/scripts/mysql-smoke.py)).
Create the database first, with upstream's character set; `romeka install` creates the tables in
it, not the database itself:

```sql
CREATE DATABASE omeka CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
```

Then name it in a URL, on every command that takes `-d`. `mariadb://` is accepted as the same
thing. sqlx reads the connection options from the query string, such as `?ssl-mode=required`.

```
export ROMEKA_DATABASE_URL='mysql://romeka:secret@db:3306/omeka'
romeka install --email admin@example.org --name Admin --password '...'
romeka serve --host 0.0.0.0 --port 8123 --store /var/lib/romeka/files
```

- Prefer the variable to the flag. A flag is visible to every user of the host in `ps`; the variable
  is not, and the server hands the URL to each job process the same way.
- The URL's user needs `CREATE`, `ALTER`, `INDEX`, `DROP` and the row privileges on that database,
  because `install` applies the migrations. `serve` needs only the row privileges.
- An `install` that was stopped part way can be run again: it completes the migration that was
  stopped, then applies the rest.
- A database server has no folder to put `files` beside, so with no `--store` every command uses
  `files` in its working directory. Give every command the same `--store`.
- The schema is upstream's own `schema.sql`, created `IF NOT EXISTS`, plus the Romeka tables
  (`crates/omeka-db/migrations-mysql/`). Pointing `install` at an existing Omeka S database leaves
  upstream's tables as they are and adds the Romeka ones.
- `romeka backup` refuses a database server and writes nothing: back it up with the server's tools,
  such as `mysqldump --single-transaction omeka`, and back up the store as files. `romeka restore`
  refuses too, because its archive holds a SQLite file.
- Search ranks with InnoDB's full-text score, which orders matches differently from SQLite, and
  MySQL ignores words shorter than `innodb_ft_min_token_size` (3 by default)
  ([`../crates/omeka-db/README.md`](../crates/omeka-db/README.md), "Known differences").

## Object storage

With `ROMEKA_STORE_BACKEND=s3` every byte the local tree would hold goes to the bucket instead, under
the same keys (`original/<storage_id>.<extension>`, `large/...`, `medium/...`, `square/...`,
`access/...`, `asset/...`). `romeka serve`, the `romeka job run` children it starts and the file commands
(`media`, `thumbnails`, `sweep`) read the same variables, so they all reach the same bucket. A wrong
value stops the process at startup and names the variable. A wrong key or a missing bucket shows on
the first read or write as an `object store error` that names the S3 action and its status
([`../crates/omeka-server/src/config_store.rs`](../crates/omeka-server/src/config_store.rs),
[`../crates/omeka-media/src/store/s3.rs`](../crates/omeka-media/src/store/s3.rs)).

The API and the public site name each file with the URL its visibility allows
([`../crates/omeka-media/src/store/urls.rs`](../crates/omeka-media/src/store/urls.rs)):

| File | URL |
| --- | --- |
| an original, of any resource | signed, valid for `ROMEKA_S3_URL_TTL_SECS` |
| an access copy | signed, as an original is |
| a thumbnail of a media whose media and item are public | plain: `ROMEKA_S3_PUBLIC_BASE/<key>`, or the object in the bucket |
| a thumbnail of a private media, or of a media of a private item | signed |
| an asset (a site logo, a resource thumbnail) | plain |

A signed URL is produced only in a document or page the caller may see, so only that caller gets it.
It names the endpoint, so the browser must reach the endpoint. A plain URL answers only if anyone may
read its key, so give the bucket a policy that allows anonymous `s3:GetObject` on `large/*`,
`medium/*`, `square/*` and `asset/*`, and nothing on `original/*` or `access/*`; or put a CDN with its own read
access in front of those prefixes and name it in `ROMEKA_S3_PUBLIC_BASE`. The thumbnail of a private
resource lives under the same public prefixes, so its plain key is as private as its storage id, 40
random hex characters; the API and the site never render it plain. Add a lifecycle rule that aborts
incomplete multipart uploads after a day: a stream longer than 5 MiB goes up in parts, and a failed
upload that also fails to abort leaves its parts.

The key pair needs `s3:GetObject`, `s3:PutObject`, `s3:DeleteObject`, `s3:ListBucket` and
`s3:AbortMultipartUpload` on the bucket. Without `s3:ListBucket`, S3 answers 403 instead of 404 for a
missing object, and every existence check fails.

Backups (`romeka backup`, `deploy/backup.sh`) copy the local store only. With `s3`, back the bucket
up with the service's own tools (versioning, replication, `mc mirror`). You can leave out `iiif/`: it
holds the tiles made for the zoom viewer, and the server makes them again.

## Media derivatives

A media create stores the original and answers at once. The thumbnails and the access copy come
after, from the derivative worker. An access copy is a file a browser can show when it cannot show
the original: an H.264/AAC MP4 for video, an AAC M4A for audio, a full-size JPEG for camera RAW,
16-bit TIFF and other image types, or a PDF for an office document. The original stays as it
arrived ([`../crates/omeka-media/src/access.rs`](../crates/omeka-media/src/access.rs)).

- **The worker.** A media or item create through the API queues a row in
  `romeka_media_derivative` and starts the `Romeka\Job\MediaDerivatives` job, a `romeka job run` child like the import jobs
  below. One worker runs at a time for an install. A transcode stops between progress updates when
  an import starts ([`../crates/omeka-api/src/derivatives.rs`](../crates/omeka-api/src/derivatives.rs)).
- **After a restart.** A restart, or a kill for want of memory, cuts off the file that is being made.
  The next start of a worker queues it again: the start of the server, a create, or a pass of the
  office worker, which looks each minute. A file cut off in 3 runs is marked failed, with the
  reason, and Retry on its media page starts it again. A file check that was cut off is ended as
  `error` at the next start of the server or of a check.
- **The tools.** The worker runs `ffmpeg`, `ffprobe`, `pdftoppm`, `exiftool`, `vips` and `soffice`
  when the install has them. When a tool is absent, the media's row says so, as in
  `needs soffice, not installed`, and the media keeps its card. The tools each image carries are in
  [`../packaging/README.md`](../packaging/README.md).
- **The backfill.** `romeka media derivatives -d DB --store DIR` queues what each media is missing
  and then runs the worker. `--retry` queues again the rows a tool failed on or skipped; a row that
  failed 3 times stays failed. `--redo [video|audio|image|document]` makes ready copies again.
  `--media ID` does one media. `--waiting` makes only what waits for a tool that is here, and with
  nothing to do it reads the database once and prints nothing. The Retry on a media's admin page queues that media's access copy again
  (`POST /api/romeka/media/{id}/derivatives/retry`).
- **The office worker.** The server image has no LibreOffice. `deploy/compose.office.yaml` adds an
  `office-worker` service from the `office-tools` image, which has LibreOffice, `vips`, `libraw`
  and `ghostscript`. It runs `romeka media derivatives --waiting` each minute against the same
  database and store, so a new document has its copy a minute or so after its upload. Every
  `ROMEKA_OFFICE_INTERVAL_SECS` (3600 by default) it runs `--retry`, which also tries failed copies
  again. The two containers share one queue and one
  lock, so one of them works at a time, and each takes only the rows whose tools it has. Update the
  server image and the office image together: a version before this lock does not hold it, so the
  other container takes its live worker for a dead one and makes the same file twice.

```
cd deploy && docker compose -f compose.yaml -f compose.office.yaml up -d
```

The lock is a file beside a SQLite database. On MySQL and MariaDB there is none, and a worker is
known by its process id only, as before. There a file cut off by a restart stays "being made", a dead
job can block the next one while another process has its number, and a worker in another container
can be taken for a dead one.

## Jobs and the archive import

The admin's Import page adds files to Omeka from two places: a folder on the server, and the
person's own computer. This section is what you set up and watch. What a person does on the page
is in [`user-guide.md`](user-guide.md). The rules are in [`import-v2.md`](import-v2.md).

### Archive roots

A root is a named folder that the server reads and never writes. It may be mounted read-only.
Set the roots with `ROMEKA_ARCHIVE_ROOTS`, a list of `name=path` pairs separated by `;`:

```
ROMEKA_ARCHIVE_ROOTS='photos=/srv/photos;scans=/mnt/nas/scans'
```

- The config file key is `archive_roots`, an object of the same pairs. The variable replaces the
  file's value.
- `ROMEKA_ARCHIVE_ROOT` still works. It names one more root, called `archive`.
- Each name is used once. Each path is made absolute when the process starts, so a later change of
  the working directory cannot move a root.
- A plan names a source by root and a path inside it. If you move a folder, the person changes the
  path in the plan. You do not change the root.
- The server does not follow a symbolic link to a folder. It counts the links and the files whose
  names start with a dot, and shows the counts on Check.
- A global administrator and a site administrator may read every root.

With no root, the Import page still works for files from the person's computer. Its folder card says
how to set a root.

### The import jobs

An import runs as a job: a `job` row, started in a child process the server does not wait for.

| Class | What it does | Who starts it |
| --- | --- | --- |
| `Romeka\Job\ImportRun` | writes the items, media and item sets of an import | the Import page, `POST …/run` |
| `Romeka\Job\ImportUndo` | undoes an import | `POST …/undo` |
| `Romeka\Job\ImportScan` | reads a source of more than 20,000 files into the index | `POST …/scan` |
| `Romeka\Job\ImportUnzip` | unpacks an uploaded `.zip` into the import's staging area | the last `PATCH` of the upload |
| `Romeka\Job\ImportSweep` | removes staging files that no import needs | `romeka serve`, hourly, and an upload start |

The child is this command:

```
romeka job run <id> --database <db> --store <store> --base-url <base-url> [--archive-root <root>]
```

The child gets the server's database and store as absolute paths, so it reads and writes what the
server serves whatever its working directory. A MySQL database reaches the child as
`ROMEKA_DATABASE_URL` in its environment, not as `--database`. It reads `ROMEKA_ARCHIVE_ROOTS` and
`ROMEKA_CONFIG` from the environment it inherits, so keep both in the server's environment.
`--archive-root` carries only the root named `archive`. The child appends progress to the job's log,
which the Jobs page and `GET /api/romeka/jobs/{id}/log` show, and exits when the job ends.

These rules hold for every import job.

- One import or undo works at a time. The database checks this in one locked transaction, so two
  server processes on one database cannot start two. The second start answers 409 `busy` and the
  Import page links to the import that holds the lock.
- A run commits one item at a time with its media. A record that fails does not stop the others. It
  is listed in the import's summary with a reason, and the import ends `done` when any record was
  written and `run_failed` when none was.
- **Stop** (`POST …/stop`) asks the job to stop after the record in hand. The import ends
  `run_failed`, or `undo_failed` for an undo, so it can be run again or undone.
- After its last record the run decides which of the new films, sound files and pictures need a copy that a
  browser can play, and only then the import is `done`. `ffprobe` gets at most 10 seconds for each file.
  Stop works in that time too: what is decided stays, and the job decides the rest after the import has ended.
- A run or undo has the rights of the person who started it, as they are now. When that person is no longer
  an administrator, or the account is deactivated or deleted, the job stops after the record in hand and its
  log says why. The import ends as for a stop: an administrator can run it again or undo it. The server does
  not go on with it by itself. `romeka import undo` acts for the operator, not for an account.
- A job that stops working (killed, crashed, or its container restarted) leaves its import on
  `running` or `undoing`. The job writes a heartbeat every 10 seconds, also during one long file. Two minutes after the last
  heartbeat, the next read of the import records it as `run_failed` or `undo_failed` and its job as
  `error`. The import JSON carries `died`. Another import can start after that. No operator step
  marks a row by hand. A server that starts within those two minutes waits for them too, because the
  job can run in another container, and then goes on with the import. A server that is stopped in the
  usual way ends its import first, so the next start goes on with it at once.
- A job that hangs on a network share that does not answer stays `running`; stop the process or restart
  the server.
- To finish a stopped or dead import, use **Try again** on the Import page (`POST …/run` again). The
  run skips every record the first try wrote. A `done` import with failures can be run again the same
  way. Or undo it: an undo works from what the run wrote, so it also undoes a run that did not end.
- Do not start `romeka job run <id>` by hand for a job whose import still beats. The command
  refuses while the heartbeat is younger than two minutes.
- A killed worker can leave the bytes of the record it held. `romeka media sweep` lists them and
  `--delete` removes them ([`../crates/omeka-cli/README.md`](../crates/omeka-cli/README.md)).
- `DELETE /api/jobs/{id}` answers 409 while an import that is running or undoing holds the job.

An import ends in one of these states: `draft`, `running`, `done`, `run_failed`, `undoing`,
`undone`, `partly_undone`, `undo_failed`. `partly_undone` means the undo kept something that
someone changed or used after the import. It is not an error.

Any import can be undone, not only the last one. An undo keeps a resource that was edited, linked to
or added to since the import, and says why. An import that ran `delete` cannot be undone.

### Uploaded files

A person without access to the server adds files to an import from the browser. The files go to the
store under `staging/<importId>/`, never under `/files`, so the web server does not serve them.
Inside it, `files/<upload>` holds a finished file, `parts/<upload>.<offset>` holds the chunks of an
upload in progress, and `meta/` holds the names a ZIP entry had before they were decoded. The upload
is the tus 1.0 core protocol. A `PATCH` carries at most 64 MiB, and the browser sends smaller chunks.
Only the import's owner and global administrators may upload, and only into a draft.

A `.zip` is unpacked by the `ImportUnzip` job. Its log says what was left out and why. The job
leaves out an entry whose path leaves the folder, an absolute path, a symbolic link and an
unreadable entry. It reads a name without the UTF-8 flag as cp437. It refuses the whole ZIP, and
keeps nothing from it, in three cases. An entry unpacks to more than 100 times its size and more
than 10 MB. The files would pass the import's limit. The ZIP holds more than 100,000 entries.

`romeka serve` starts the sweep when it boots and then every hour. An upload start also starts it
when none started in the last hour. The sweep removes:

- the staging area of an import 30 days after it is `done` or `undone`, and 30 days after the last
  try of an import that stopped;
- the staging area of a draft 7 days after it was last saved;
- an upload that did not finish 24 hours after it began;
- parts and files that no upload names, one hour after they were written. The files are those of an
  unpack that was cut off; none goes while an unpack for the same import runs.

An import that is running or undoing keeps everything. The draft shows its date.

Six global settings bound the uploads and the fetches. `GET /api/settings` answers each one, and
`PATCH /api/settings` sets it (a whole number above zero; `null` restores the default):

| Setting | Default | What it bounds |
| --- | --- | --- |
| `import_upload_max_file` | 2147483648 (2 GiB) | One uploaded file, one file from a ZIP, one URL an import fetches |
| `import_upload_max_total` | 53687091200 (50 GiB) | All files of one import, uploads in progress counted |
| `import_staging_keep_days` | 30 | Days the files stay after an import is done or undone, or after its last attempt failed |
| `romeka_trash_days` | 30 | Days a bulk delete keeps its items and files in the trash before they are deleted for good |
| `import_draft_staging_keep_days` | 7 | Days a draft's files stay after it was last saved |
| `import_allow_private_urls` | off | When on, an import and the API may fetch from private addresses. It lifts the address check and nothing else |
| `media_type_whitelist`, `extension_whitelist`, `disable_file_validation` | upstream's lists | The file types an upload, the API and an import accept (below) |

Size the store for `import_upload_max_total` times the number of drafts in progress. The axum body
limit (`max_body_bytes`) does not bound an upload: a `PATCH` streams its body into the store.

### File types and URLs

The import checks each file against the file validation settings, as an upload is checked.
Upstream's default lists refuse `.nef`, `.heic`, `.flac`, `.svg`, `.json`, `.mkv` and `.gz`. A file
that fails the check is flagged `not-media` and left out by default. To import those files, widen the
lists with `PATCH /api/settings` (`media_type_whitelist`, `extension_whitelist`).

A row of a list may name a URL to fetch. Every fetch, in the import and in the API, passes one
guard. It allows `http` and `https`, and refuses a URL with a user name. It resolves the host once and
refuses loopback, link-local (`169.254.169.254` too), private, CGNAT and unique-local addresses. It
follows at most five redirects and checks each one. A fetch waits 60 seconds to connect and between
chunks of the body, ends at one hour, and takes a body of at most `import_upload_max_file`. Check
never fetches. Turn on `import_allow_private_urls` only when the server must reach its own network.

### Object storage and the import

With `ROMEKA_STORE_BACKEND=s3` the staging area, the stored `left.csv` (`imports/<id>/left.csv`) and
every imported file live in the bucket. The browser's chunks go to the bucket part by part, and
the ZIP job reads the archive by range, so the server does not hold a whole upload. Four notes:

- The key pair needs `s3:ListBucket`, because the sweep and the scan list prefixes.
- Give the bucket policy no anonymous read on `staging/*`, `imports/*`, `original/*` or `caption-undo/*` (the caption edition an undo brings back, which can hold a private media's text).
- The thumbnails of a private item sit under the same public prefixes as the others, so their
  plain key is as private as its 40 random hex characters. The API and the site never render it.
- `romeka backup` copies the local store only. Back up the bucket with the service's own tools.

More is in [Object storage](#object-storage).

### MySQL

The import also runs on a MySQL 8.0 or MariaDB 11 database: the Import page, its jobs and
`romeka import run`, `undo`, `list` and `template`. Give the server and each command the address as in
[MySQL and MariaDB](#mysql-and-mariadb). The server passes it to every import job. Back up the
database with the database server's own tools before a large import, because `romeka backup` refuses
a database server.

### Upgrading from the v1 import

Migration 0006 drops the two v1 import tables and their rows, and creates six new ones. It converts
nothing. A v1 import that you still want to undo must be undone before you upgrade. Take a backup
first, as for any upgrade. After the upgrade the old `romeka import csv` and `romeka import media`
commands are gone, and a v1 plan is refused with 409 `v1Plan`.

## Import from the command line

`romeka import run`, `undo` and `list` do what the Import page does, without a server. Stop other
imports first: one import or undo works at a time, here as on the page.

```
romeka import run  -d <db> --store <store> --archive-root <root> --plan plan.json --as admin@example.org --dry-run
romeka import run  -d <db> --store <store> --archive-root <root> --plan plan.json --as admin@example.org
romeka import undo <id> -d <db> --store <store> --preview
romeka import undo <id> -d <db> --store <store> [--force all]
romeka import list -d <db> [--page N] [--per-page N]
romeka import template -d <db> --file template.json
```

- The plan is the JSON the Import page saves. A draft's plan is the `plan` member of
  `GET /api/romeka/imports/{id}`.
- `--archive-root` is the folder the plan's sources read, named `archive`. Without it the roots from
  `ROMEKA_ARCHIVE_ROOTS` apply.
- `--dry-run` prints the Check summary and writes nothing. Run it first.
- `--as` is the email of a global or site administrator. That user owns the import. A site
  administrator may name only themself as an owner in the plan.
- A delete plan needs `--confirm <count>`, the count the Check summary shows.
- A run that is refused, or a dry run, leaves no import behind. The run's files go to `--store`, so
  point it at the store the server serves.
- `undo --preview` prints what the undo would do and writes nothing. `--force all` also restores or
  deletes what someone edited since the import.
- `romeka import template` reads a resource template from JSON.
- `romeka import csv` and `romeka import media` no longer exist. Put the items in a list and use
  `import run`, or use the Import page.

## Backup and restore

```
romeka backup  -d /var/lib/romeka/romeka.db --store /var/lib/romeka/files --out backup.tar
romeka restore -d /var/lib/romeka/romeka.db --store /var/lib/romeka/files --in backup.tar
```

Both commands are for a SQLite database. On MySQL or MariaDB they refuse; see
[MySQL and MariaDB](#mysql-and-mariadb).

`backup` writes one uncompressed tar holding a consistent copy of the database, every file under the
store but the tiles made for the zoom viewer (`iiif/`, which the server makes again), and a
`manifest.json` with the commit, the row counts and a checksum per file. The database
copy comes from SQLite's `VACUUM INTO`, not a file copy, so the archive holds one point in time with
no `-wal` frames missing and no torn page. The server can run meanwhile: `backup` reads the store,
then copies the database, then adds the files that came since. It checks that every original and
thumbnail the media rows name is in the archive, and refuses the run by name when the store has lost
one, so an archive never holds a media row without its file. It can hold the files of a record that
was deleted during the run; ten minutes after a restore `romeka media sweep` finds them. `restore`
refuses an occupied target unless `--force`, verifies every checksum against the manifest, removes a stale `-wal` and `-shm`, and reports the counts it
measured after writing. It unpacks the archive beside the store and moves the files in, so it needs
free space for the files of the archive once; where the store is a mount of its own it copies them,
and the disk beside it needs that space too. When it says `restored`, the disk holds everything. Exit
code 3 means that nothing was changed, 1 that it stopped part way: run it again. Until a restore
ends, every other command refuses the database, also after a power cut, because the file
`<database>.restoring` stands beside it. A restore that was
killed leaves a folder `.romeka-restore-...` beside the store; the next one names it, and you delete
it when no other restore runs ([`../crates/omeka-cli/README.md`](../crates/omeka-cli/README.md)).

`crates/omeka-cli/scripts/verify-backup.sh` proves the cycle end to end with the built binary and the
system `tar`, including that a second restore without `--force` is refused.

## The static origin

The origin does four things. It serves the built admin application at `/`, from
`web/admin/dist`. It serves the media store under `/files/`, after the access check below. It
forwards `/api` (which covers `/api-context`), `/health`, `/ready`, `/s/`, `/logout`, `/vocab/`,
`/admin`, `/iiif-viewer`, `/iiif/`, `/annotations`, `/application/asset/` and `/assets/` to the
process. The comments in [`deploy/Caddyfile`](../deploy/Caddyfile) say what each one is. And it
falls back to `index.html` for an unknown path, because the admin is a hash-routed single page.

Three things to know before you write one.

- **`/assets/` collides.** The bundled theme links its stylesheet at `/assets/css/style.css`, and the
  admin bundle builds its own chunks under `assets/` too. One origin serving both has one URL prefix
  for two file sets: serve the SPA's files there and the public site renders unstyled, forward to the
  process and the admin's chunks 404. The shipped Caddyfile
  ([`deploy/Caddyfile`](../deploy/Caddyfile)) separates them: a file the bundle ships wins, and
  every other path under `/assets/` goes to the process. An origin you write needs the same rule.
- **Open pages use the files of the build before.** After an upgrade, a page that was open before it
  asks for the files of its own build. Keep these files under `/assets/` for some days beside the new
  ones. The image does this ([`../packaging/keep-bundle.sh`](../packaging/keep-bundle.sh)).
- **`/files/` needs the access check.** A file of a private item or media is served only to a user
  who may see it. Before it serves a file, the origin sends a `GET /api/romeka/files/allow` to the
  process with the request's `Cookie` header and the original request URI, query string included,
  in `X-Forwarded-Uri`. Caddy's `forward_auth` does this ([`../deploy/Caddyfile`](../deploy/Caddyfile));
  nginx's `auth_request` does it with `proxy_set_header X-Forwarded-Uri $request_uri`. The answer
  is 204 to serve the file, 403 to refuse it and 404 when no media or asset names it; the origin
  passes a 403 or 404 to the client. A 204 with `X-Romeka-Private: 1` is a private file: answer it
  with `Cache-Control: private` and `Vary: Cookie`, and remove any `X-Romeka-Private` the client
  sent before the check. Send `X-Content-Type-Options: nosniff` on every `/files/` answer, and
  `Content-Security-Policy: sandbox` on `.html`, `.htm`, `.svg` and `.xml` files. An origin that
  serves `/files/` straight from disk serves private files to anyone.
- **The process may be reached over loopback.** Forward the client's `Host` and `X-Forwarded-For`:
  login limits count by address, and the address comes from `X-Real-IP`, then the last
  `X-Forwarded-For` entry, then the socket peer.

## Upgrade and roll back

1. `romeka backup -d ... --store ... --out before-upgrade.tar`
2. Stop the service.
3. Install the new binary and run `romeka install -d ... ` against the same database. It applies the
   migrations and inserts nothing else.
4. Start the service and check `/ready`.
5. To roll back, restore `before-upgrade.tar` with `--force` into the same paths, put the old binary
   back, and start it.

If the version you come from is 0.2.1 or older, rebuild the search index once after the upgrade: tick
**Rebuild the full-text search index** on the admin's settings page and save, or send
`PATCH /api/settings` with `{"index_fulltext_search": true}`. The rows written before hold words that
the index no longer takes. Search works while the job runs, and a job that is cut short loses nothing:
start it again to finish.

A migration that only adds cannot be undone by the old binary, which is why the rollback step is the
restore and not just an older binary. An older binary does start on a database that a newer one
migrated, with a warning in its log that names the migrations it does not know. Use that to be back
quickly, and restore if something fails. If one of those migrations is not safe for an older binary,
every command of the older binary refuses the database, except `romeka backup`, and `romeka restore`
refuses such an archive before it changes anything. To go back to 0.2.1 or older, always restore.

## Checks on a checkout

```
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

cd web/admin && npm ci && npm run typecheck && npm run lint && npm test && npm run build && npm run e2e
cd web/admin && npm run perf:check

cd docs && ./gen.sh --check
```

`cargo test --workspace` passes every target, the two `omeka-api` targets `golden` and `property_wire`
among them; both read the captured upstream documents under `fixtures/api/`. [`compat.md`](compat.md)
says what that means for a compatibility claim.

## Troubleshooting

| Symptom | Cause, and what to do |
| --- | --- |
| `romeka serve` stops and says that the database lacks migrations | the database is new, or older than the program: after an upgrade that did not run the migration, or a restore of an older backup. Make a backup, then run `romeka install` against the same database |
| A command stops and says that a restore began and did not end | the restore was cut short, so the database and the files may not belong together: run the restore again, with the same archive or another one |
| Every authenticated page answers 403 | the key is missing, malformed, unknown, or its owner is inactive. No route answers 401 ([`api.md`](api.md), Errors) |
| No administrator can sign in: the account is inactive, or its password is lost | run `romeka user grant-admin -d PATH --email E`, which also activates the account, then `romeka user set-password -d PATH --email E --password P` |
| Sign-in appears to succeed and the next write is refused | `--base-url` names a different origin than the browser used, so the write fails the same-origin check |
| API links point at the wrong host or port | set `--base-url` to the address clients use |
| Media pages load but their images 404 | `serve --store` and the import's `--store` differ, or the server runs without `--store` from another directory |
| The Import page has no folder to choose | `ROMEKA_ARCHIVE_ROOTS` and `ROMEKA_ARCHIVE_ROOT` are unset or empty in the server's environment. Files from the person's computer still work |
| The admin has no Import link | the signed-in user is not a global or site administrator |
| An import stays on "Adding" | the job process is still working, or it stopped less than two minutes ago. Reload the page. Two minutes after the last heartbeat the import shows "Stopped before the end" (`run_failed`). Read the job's log on the Jobs page for the cause, then use Try again |
| A media stays on "Making a playable copy" and the percentage stands still | the worker was cut off. The next start of a worker takes the file up again: a restart, a new upload, or the office worker within a minute. On MySQL and MariaDB it stays: see [Media derivatives](#media-derivatives) |
| A second import answers "busy" | one import or undo works at a time. Wait for it, or stop it |
| An upload answers 413 or says the import is full | `import_upload_max_file` or `import_upload_max_total` is reached. Raise it with `PATCH /api/settings` |
| The store holds files no row names (after an import that crashed, or an undo) | run `romeka media sweep -d PATH --store DIR` to list them, then add `--delete` to remove them. It removes nothing when the store holds no file that the database names, because that is the sign of a wrong `-d` or `--store`; when both are right, add `--force`. It keeps the files of records in the trash, so an undo still works. It skips files younger than 10 minutes and, while an import runs, files stored since that import started. See the `romeka-cli` README |
| The store holds tiles of pictures that are gone (after a store error, or after an upgrade) | `romeka media sweep` lists each folder as `orphan tiles iiif/...`, and `--delete` removes it. If `iiif/` in a local store is a symlink, Romeka S does not follow it to delete anything: empty the folder it points to yourself. The server makes the tiles it needs again |
| The admin application answers 404 for everything | the static origin is not forwarding `/api` to the process |
| The public site renders without styling | the origin is serving the SPA's `assets` files instead of forwarding `/assets/` to the process |
| `/ready` answers 503 | the database is unreachable. `/health` still answers 200, because it touches no shared state |
| The log says "cannot empty all of the bulk trash" | the store refused to delete a file of some records whose trash days are over. The line gives their number and the first reason. The purge emptied the others. Repair the file or its permissions. The next purge, at most an hour later, tries again |
| `romeka serve` exits with an address error | the port is in use, or `--host` is not an address |
