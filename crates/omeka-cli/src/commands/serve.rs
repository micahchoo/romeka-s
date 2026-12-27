//! `romeka serve`: start the HTTP server.
//!
//! `omeka-server` owns the router and the socket. This command opens the
//! database (a SQLite file or a MySQL server), refuses one that lacks a migration
//! of this version, parses the base URL used in the
//! JSON-LD links, roots the file store, and hands the server a job runner that
//! starts `romeka job run` with the same database, store, base URL and archive
//! root. It also starts the
//! import staging sweep when it boots and then every hour, so uploaded files
//! go even when nobody uploads, and goes on with every import run a restart
//! killed ([`resume_imports`]) and every bulk run ([`resume_bulk_runs`]), unpacks each ZIP again
//! whose unpack was cut off ([`resume_unzips`]), and settles each bulk run whose worker died
//! ([`settle_bulk_runs`]), and ends each job whose process is gone ([`settle_dead_jobs`]). When a
//! signal stops it, it sends each job it
//! started a TERM and waits for them ([`ProcessDispatch::shutdown`]): an
//! import run ends after the record in hand, `interrupted`.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use omeka_api::import::sweep::SWEEP_JOB;
use omeka_api::jsonld::BaseUrl;
use omeka_api::status::Files;
use omeka_db::DbPool;
use omeka_db::Location;
use omeka_db::repos::HEARTBEAT_EVERY;
use omeka_db::repos::JobRepo;
use omeka_db::rows::NewJob;
use omeka_db::with_db;
use omeka_media::store::Store;
use omeka_server::{
    Config, JobDispatch, ResumeEnv, Services, end_job, purge_due_trash, resume_bulk_runs,
    resume_imports, resume_unzips, settle_bulk_runs, settle_dead_jobs, settle_dead_jobs_later,
};

use tokio::sync::mpsc::UnboundedReceiver;

use crate::error::CliError;
use crate::jobs::{Gone, JobCommand, ProcessDispatch};

/// How often the server starts the staging sweep.
const SWEEP_EVERY: Duration = Duration::from_secs(60 * 60);

/// When the server looks again for jobs that never started, after the look at its own start. By
/// then a `romeka` command that composed a job just before has it at work.
const SECOND_LOOK: Duration = Duration::from_secs(60);

/// How long a stopping server waits for its jobs to end after their TERM
/// before it kills them: inside `deploy/compose.yaml`'s `stop_grace_period`
/// (60 s), so the server, not the container runtime, ends them.
const JOB_GRACE: Duration = Duration::from_secs(50);

/// How many lost originals say that the store itself is not there. Fewer can each be a lost file.
const LOST_STORE: usize = 3;

/// Bind `host:port` and serve until the process stops. `store` is the file
/// store root; `files` in the working directory when `None`, as before.
///
/// # Errors
/// A [`CliError::Message`] when the host, the port, the base URL or the config
/// is invalid, when the database cannot be opened or lacks a migration, or when the store has none
/// of the files the database names and `without_files` is false.
pub async fn run(
    host: &str,
    port: u16,
    database: &Location,
    base_url: &str,
    store: Option<&Path>,
    without_files: bool,
) -> Result<(), CliError> {
    let address: SocketAddr = format!("{host}:{port}")
        .parse()
        .map_err(|error| CliError::message(format!("invalid address {host}:{port}: {error}")))?;
    let pool = database
        .open()
        .await
        .map_err(|error| CliError::message(format!("cannot open {database}: {error}")))?;
    let base = BaseUrl::parse(base_url)
        .map_err(|error| CliError::message(format!("invalid base url {base_url}: {error}")))?;
    let mut config = Config::load().map_err(|error| CliError::message(error.to_string()))?;
    config.set_address(address);
    config.set_base_url(base);
    // Before all that reads a table: its answer names what is missing.
    refuse_an_old_schema(&pool, database).await?;
    let store_root = absolute(store.unwrap_or(Path::new(omeka_server::FILES_ROOT)))?;
    let store = omeka_server::file_store(store_root.clone())
        .map_err(|error| CliError::message(error.to_string()))?;
    if !without_files {
        refuse_a_lost_store(&pool, &store).await?;
    }
    let (gone, gone_jobs) = tokio::sync::mpsc::unbounded_channel();
    let command = JobCommand {
        program: None,
        database: match database {
            Location::File(path) => Location::File(absolute(path)?),
            Location::Url(_) => database.clone(),
        },
        store: Some(store_root),
        base_url: Some(base_url.to_string()),
        archive_root: config.archive_root.clone(),
    };
    let dispatch = Arc::new(ProcessDispatch::telling(command, gone));
    settle_dead_jobs(&pool).await;
    tokio::spawn(settle_dead_jobs_later(&pool, SECOND_LOOK));
    tokio::spawn(end_gone_jobs(pool.clone(), gone_jobs));
    let jobs: Arc<dyn JobDispatch> = dispatch.clone();
    resume_unzips(&pool, jobs.as_ref()).await;
    tokio::spawn(sweep_every(pool.clone(), Arc::clone(&jobs), SWEEP_EVERY));
    let resume = ResumeEnv {
        jobs: Arc::clone(&jobs),
        store: Arc::clone(&store),
        roots: config.archive_roots.clone(),
    };
    tokio::spawn(tend_bulk_runs_every(
        pool.clone(),
        Arc::clone(&store),
        SWEEP_EVERY,
    ));
    let resuming = pool.clone();
    tokio::spawn(async move { resume_imports(&resuming, &resume, HEARTBEAT_EVERY).await });
    let (going, runs) = (pool.clone(), Arc::clone(&jobs));
    tokio::spawn(async move { resume_bulk_runs(&going, &runs, HEARTBEAT_EVERY).await });
    let services = Services::new(store).with_jobs(jobs);
    let closing = pool.clone();
    let served = omeka_server::serve_with_services(config, pool, services).await;
    let waiting = tokio::task::spawn_blocking(move || dispatch.shutdown(JOB_GRACE))
        .await
        .unwrap_or_default();
    // A job that waited for a slot never ran: it ends `error` rather than stay `starting`.
    for job in waiting {
        let _ = with_db!(&closing, |db| JobRepo::new(db)
            .append_log(job, "the server stopped before the job started")
            .await);
        let _ = with_db!(&closing, |db| JobRepo::new(db).finish(job, "error").await);
    }
    closing.close().await;
    Ok(served?)
}

/// Refuse to serve over a store with none of the originals looked for: its disk is not mounted, or
/// the path is wrong. New files belong beside those that are stored. A store that does not answer now
/// is not refused, because it may answer soon.
async fn refuse_a_lost_store(pool: &DbPool, store: &Arc<dyn Store>) -> Result<(), CliError> {
    match omeka_api::status::files(pool, store).await? {
        Files::Missing { looked, missing } if missing == looked && looked >= LOST_STORE => {
            Err(CliError::message(format!(
                "the file store has none of the {looked} files looked for. Is its disk mounted, and \
                 is the path right? To serve without the files, start with --without-files"
            )))
        }
        _ => Ok(()),
    }
}

/// End the row of each job whose process is over and did not write its own ending.
async fn end_gone_jobs(pool: DbPool, mut gone: UnboundedReceiver<Gone>) {
    while let Some(Gone { job, pid, why }) = gone.recv().await {
        end_job(&pool, job, pid, &why).await;
    }
}

/// Stop before the first request when the database lacks a migration of this version. The
/// migrations are not run from here. They cannot be taken back without a backup, and only the
/// person who upgrades knows that there is one.
///
/// A database that a newer version migrated is served, with a warning: to go back to the old image
/// is how a bad upgrade ends, and most migrations only add.
async fn refuse_an_old_schema(pool: &DbPool, database: &Location) -> Result<(), CliError> {
    let difference = omeka_db::schema_difference(pool)
        .await
        .map_err(|error| CliError::message(format!("cannot read {database}: {error}")))?;
    if !difference.missing.is_empty() {
        return Err(CliError::message(format!(
            "{database} is not ready for this version: it lacks {}. Make a backup, then run \
             `romeka install` on it (in the container: a one-off run with ROMEKA_MODE=install). \
             See \"Upgrade\" in deploy/DEPLOY.md",
            migrations(&difference.missing)
        )));
    }
    if !difference.unknown.is_empty() {
        eprintln!(
            "romeka: warning: a newer version changed {database}: this version does not know {}. \
             If something fails, go back to the newer version, or restore the backup from before \
             the upgrade",
            migrations(&difference.unknown)
        );
    }
    Ok(())
}

/// "migration 14", or "migrations 14, 15".
fn migrations(versions: &[i64]) -> String {
    let list: Vec<String> = versions.iter().map(i64::to_string).collect();
    let word = if list.len() == 1 {
        "migration"
    } else {
        "migrations"
    };
    format!("{word} {}", list.join(", "))
}

/// End the bulk runs whose worker died and empty the bulk trash older than its days, now and then
/// every `period`, so a server nobody opens the bulk list on still does both.
async fn tend_bulk_runs_every(pool: DbPool, store: Arc<dyn Store>, period: Duration) {
    let mut ticks = tokio::time::interval(period);
    loop {
        ticks.tick().await;
        settle_bulk_runs(&pool).await;
        purge_due_trash(&pool, &store).await;
    }
}

/// Start the staging sweep job now and then every `period`. The period is a
/// parameter so a test shortens the hour. A tick that fails is dropped: the
/// next one tries again, and the sweep is safe to repeat.
async fn sweep_every(pool: DbPool, jobs: Arc<dyn JobDispatch>, period: Duration) {
    let mut ticks = tokio::time::interval(period);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let created = with_db!(&pool, |db| JobRepo::new(db)
            .create(&NewJob {
                owner_id: None,
                pid: None,
                status: Some("starting".to_string()),
                class: SWEEP_JOB.to_string(),
                args: Some(serde_json::json!({})),
                log: None,
                started: None,
            })
            .await);
        let Ok(job) = created else { continue };
        if let Err(error) = jobs.start(job.id) {
            let _ = with_db!(&pool, |db| JobRepo::new(db)
                .append_log(job.id, &error.to_string())
                .await);
            let _ = with_db!(&pool, |db| JobRepo::new(db).finish(job.id, "error").await);
        }
    }
}

/// A child started from another working directory reads the same files.
pub(crate) fn absolute(path: &Path) -> Result<PathBuf, CliError> {
    std::path::absolute(path)
        .map_err(|error| CliError::message(format!("cannot resolve {}: {error}", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use omeka_db::ids::JobId;
    use omeka_server::DispatchError;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn the_router_answers_a_request_on_port_zero() {
        let pool = omeka_db::open_memory().await.expect("open memory database");
        omeka_db::migrate(&pool).await.expect("run migrations");
        let base = BaseUrl::parse("http://localhost").expect("base url");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral port");
        let address = listener.local_addr().expect("local address");
        tokio::spawn(async move {
            let _ = axum::serve(listener, omeka_server::build_router(pool, base)).await;
        });

        let health = request(address, "/health").await;
        assert!(
            health.starts_with("HTTP/1.1 200"),
            "health status line: {health}"
        );
        assert!(
            health.contains(r#"{"status":"ok"}"#),
            "health body: {health}"
        );

        // The read endpoints are live after the apiwire unit. The API root lists
        // the registered resource types and needs no database rows.
        let api = request(address, "/api").await;
        assert!(api.starts_with("HTTP/1.1 200"), "api status line: {api}");
        assert!(api.contains("api_resources"), "api body: {api}");
    }

    async fn request(address: SocketAddr, path: &str) -> String {
        let mut stream = tokio::net::TcpStream::connect(address)
            .await
            .expect("connect");
        stream
            .write_all(
                format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            )
            .await
            .expect("write request");
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .await
            .expect("read response");
        response
    }

    struct Recorder(std::sync::Mutex<Vec<JobId>>);

    impl JobDispatch for Recorder {
        fn start(&self, job: JobId) -> Result<(), DispatchError> {
            self.0.lock().expect("lock").push(job);
            Ok(())
        }
    }

    #[tokio::test]
    async fn the_sweep_starts_at_boot_and_then_on_every_period() {
        let pool = omeka_db::open_memory().await.expect("open memory database");
        omeka_db::migrate(&pool).await.expect("run migrations");
        let recorder = Arc::new(Recorder(std::sync::Mutex::default()));
        let task = tokio::spawn(sweep_every(
            pool.clone().into(),
            Arc::clone(&recorder) as Arc<dyn JobDispatch>,
            Duration::from_millis(20),
        ));
        tokio::time::sleep(Duration::from_millis(150)).await;
        task.abort();

        let started = recorder.0.lock().expect("lock").clone();
        assert!(started.len() >= 3, "{} sweeps started", started.len());
        let job = JobRepo::new(&pool)
            .get(started[0])
            .await
            .expect("read job")
            .expect("job row");
        assert_eq!(job.class, SWEEP_JOB);
    }

    /// `script` in place of `romeka job run`, and what ends the rows of the jobs it was.
    #[cfg(unix)]
    fn dispatch_of(dir: &Path, pool: &DbPool, script: &str) -> ProcessDispatch {
        let program = dir.join("job.sh");
        omeka_media::testing::write_script(&program, script).expect("write the job program");
        let command = JobCommand {
            program: Some(program),
            ..JobCommand::new(dir.join("unused.db"))
        };
        let (gone, jobs) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(end_gone_jobs(pool.clone(), jobs));
        ProcessDispatch::telling(command, gone)
    }

    #[cfg(unix)]
    async fn a_check(pool: &sqlx::SqlitePool) -> JobId {
        let new = NewJob {
            owner_id: None,
            pid: None,
            status: Some("starting".to_string()),
            class: omeka_api::fixity::CHECK_JOB.to_string(),
            args: None,
            log: None,
            started: None,
        };
        JobRepo::new(pool)
            .create_unless_active(&new)
            .await
            .expect("compose")
            .expect("no other check is active")
            .id
    }

    #[cfg(unix)]
    async fn log_of_the_error(pool: &sqlx::SqlitePool, job: JobId) -> String {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let row = JobRepo::new(pool).get(job).await.expect("read");
            let row = row.expect("row");
            if row.status.as_deref() == Some("error") {
                return row.log.unwrap_or_default();
            }
            assert!(std::time::Instant::now() < deadline, "still {row:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_job_that_dies_as_it_starts_leaves_its_place_to_the_next() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pool = omeka_db::open_memory().await.expect("open memory database");
        omeka_db::migrate(&pool).await.expect("run migrations");
        let dispatch = dispatch_of(dir.path(), &pool.clone().into(), "#!/bin/sh\nexit 7\n");

        let first = a_check(&pool).await;
        dispatch.start(first).expect("start");

        let log = log_of_the_error(&pool, first).await;
        assert!(log.contains("exit status: 7"), "{log}");
        let second = a_check(&pool).await;
        assert_ne!(second, first);
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_job_that_is_killed_at_work_is_ended_and_an_ending_it_wrote_is_kept() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pool = omeka_db::open_memory().await.expect("open memory database");
        omeka_db::migrate(&pool).await.expect("run migrations");
        let said = dir.path().join("pid");
        let script = format!(
            "#!/bin/sh\necho $$ > {0}.new; mv {0}.new {0}\nwhile [ -e {0} ]; do sleep 0.05; done\nkill -9 $$\n",
            said.display()
        );
        let dispatch = dispatch_of(dir.path(), &pool.clone().into(), &script);
        let jobs = JobRepo::new(&pool);
        for (ending, expected) in [(None, "error"), (Some("completed"), "completed")] {
            let job = a_check(&pool).await;
            dispatch.start(job).expect("start");
            while !said.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let pid = std::fs::read_to_string(&said).expect("pid");
            jobs.start(job, pid.trim()).await.expect("in_progress");
            if let Some(ending) = ending {
                jobs.finish(job, ending).await.expect("finish");
            }
            std::fs::remove_file(&said).expect("let it die");
            if ending.is_none() {
                let log = log_of_the_error(&pool, job).await;
                assert!(log.contains("signal: 9"), "{log}");
            } else {
                assert!(dispatch.shutdown(Duration::from_secs(10)).is_empty());
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            let status = jobs.status(job).await.expect("status");
            assert_eq!(status.as_deref(), Some(expected));
        }
    }

    #[tokio::test]
    async fn run_rejects_an_invalid_host() {
        let error = run(
            "not a host",
            0,
            &Location::parse(":memory:"),
            "http://localhost",
            None,
            false,
        )
        .await
        .expect_err("invalid host");
        assert!(error.to_string().contains("invalid address"), "got {error}");
    }

    #[tokio::test]
    async fn run_rejects_an_invalid_base_url() {
        let error = run(
            "127.0.0.1",
            0,
            &Location::parse(":memory:"),
            "localhost",
            None,
            false,
        )
        .await
        .expect_err("invalid base url");
        assert!(
            error.to_string().contains("invalid base url"),
            "got {error}"
        );
    }
}
