//! Job rows whose process is gone.
//!
//! A job process records its pid when it starts (`perform-job.php`, `JobRepo::start`) and clears
//! it when it writes its ending. A process that dies first (a KILL, an out-of-memory end, a
//! container restart) leaves its row `in_progress` with the pid of a process that no longer
//! exists. Every "one at a time" rule reads such a row as a job still running: a fixity start
//! would answer that dead check for good, and no derivative worker would start again.
//!
//! [`settle`] ends those rows as `error`, with a log line that says why. What proves that a job
//! lives depends on its class:
//!
//! - The derivative worker and the file check hold a lock beside the database while they run
//!   ([`worker_lock`]). A free lock means that no such job is alive, whatever process has the pid
//!   now, and a held one that a worker is alive, in whichever container it runs.
//! - An import, an undo and a bulk change write a heartbeat. While it is fresh the row is left
//!   alone, and [`omeka_db::repos::ImportRepo::settle_dead`] or
//!   [`omeka_db::repos::BulkRepo::settle_dead`] ends it when it goes stale.
//! - For every other job, and for the first two on a database that has no lock (MySQL, MariaDB),
//!   it is the pid: a row whose recorded process is gone, or has exited and waits to be reaped,
//!   cannot finish. A pid is known in its own container only, and can be in use again.
//!
//! A row with no pid is judged only at server start ([`Unstarted`]): while a server runs, its own
//! dispatcher may hold that job in its queue.
//!
//! Upstream has no such step; its rows stay as they are until someone stops them by hand.

use chrono::{NaiveDateTime, Utc};
use omeka_db::ids::{BulkId, ImportId, JobId};
use omeka_db::repos::{BulkRepo, DEAD_AFTER, ImportRepo, JobRepo};
use omeka_db::rows::{BulkStatus, ImportStatus, JobRow};
use omeka_db::{DbError, DbPool, LockAttempt, with_db};

use crate::derivatives::DERIVATIVES_JOB;
use crate::fixity::CHECK_JOB;
use crate::{bulk, import};

/// Which `starting` rows with no process count as dead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unstarted {
    /// None: a running server's dispatcher may still start them.
    Kept,
    /// Those composed before this time. At server start no queue holds a job, so a row composed
    /// before the server began never starts; the margin before that leaves alone a row another
    /// process composed and is about to run.
    ComposedBefore(NaiveDateTime),
}

/// End as `error` every active job of `class` (every class when `None`) that is dead, and the
/// unstarted ones `unstarted` names. Answers the jobs it ended. Safe to run at any time and any
/// number of times: a row that ended or was taken up since it was read is left alone.
///
/// # Errors
/// A database error reading or writing the rows, or a lock file that cannot be opened.
pub async fn settle(
    pool: &DbPool,
    class: Option<&str>,
    unstarted: Unstarted,
) -> Result<Vec<JobId>, DbError> {
    let rows = with_db!(pool, |db| JobRepo::new(db).active(class).await)?;
    let mut settled = Vec::new();
    for row in rows {
        // Kept until the row is written, so no worker of the class starts in between.
        let mut _lock = None;
        let why = match row.pid.as_deref() {
            Some(pid) => {
                let gone = match worker_lock(pool, &row.class)? {
                    LockAttempt::Held => false,
                    LockAttempt::Taken(lock) => {
                        _lock = Some(lock);
                        true
                    }
                    LockAttempt::Unsupported => process_gone(pid) && !beats(pool, &row).await?,
                };
                if !gone {
                    continue;
                }
                format!("the job's process {pid} ended before the job did")
            }
            None => match unstarted {
                Unstarted::ComposedBefore(at) if row.started < at => {
                    "the server stopped before the job started".to_string()
                }
                _ => continue,
            },
        };
        let pid = row.pid.as_deref();
        if with_db!(pool, |db| JobRepo::new(db).settle(row.id, pid, &why).await)? {
            settled.push(row.id);
        }
    }
    Ok(settled)
}

/// Try for the lock the one running job of `class` holds. [`LockAttempt::Unsupported`] for a class
/// that has none.
///
/// A held lock does not say that a worker will look at the queue again: one that has just ended its
/// row holds it for a moment more.
///
/// # Errors
/// The lock file cannot be opened.
pub fn worker_lock(pool: &DbPool, class: &str) -> Result<LockAttempt, DbError> {
    match class {
        DERIVATIVES_JOB => pool.try_worker_lock("derivatives"),
        CHECK_JOB => pool.try_worker_lock("fixity"),
        _ => Ok(LockAttempt::Unsupported),
    }
}

/// Whether `job` works on an import or a bulk change whose heartbeat is younger than
/// [`DEAD_AFTER`]. False for a job of any other class.
///
/// # Errors
/// A database error reading the run.
pub async fn beats(pool: &DbPool, job: &JobRow) -> Result<bool, DbError> {
    let named = |member: &str| job.args.as_ref()?.get(member)?.as_u64();
    match job.class.as_str() {
        import::run::RUN_JOB | import::undo::UNDO_JOB => {
            let Some(id) = named("importId").map(ImportId) else {
                return Ok(false);
            };
            let row = with_db!(pool, |db| ImportRepo::new(db).get(id).await)?;
            Ok(row.is_some_and(|row| {
                matches!(row.status, ImportStatus::Running | ImportStatus::Undoing)
                    && row.job_id == Some(job.id)
                    && row.heartbeat_is_live()
            }))
        }
        bulk::RUN_JOB | bulk::UNDO_JOB => {
            let Some(id) = named("bulkId").map(BulkId) else {
                return Ok(false);
            };
            let row = with_db!(pool, |db| BulkRepo::new(db).get(id).await)?;
            Ok(row.is_some_and(|row| {
                BulkStatus::LIVE.contains(&row.status)
                    && row.job_id == Some(job.id)
                    && row
                        .heartbeat
                        .is_some_and(|beat| Utc::now().naive_utc() - beat < DEAD_AFTER)
            }))
        }
        _ => Ok(false),
    }
}

/// Whether no live process has this pid. Only Linux's `/proc` answers that here; anywhere else,
/// and for a pid that is not a number, the job is taken to be alive.
fn process_gone(pid: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        let Ok(pid) = pid.trim().parse::<u32>() else {
            return false;
        };
        if !std::path::Path::new("/proc/self/stat").exists() {
            return false;
        }
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            // The state follows the command name, which may itself hold ") ".
            Ok(stat) => stat
                .rsplit_once(") ")
                .is_some_and(|(_, rest)| rest.starts_with('Z') || rest.starts_with('X')),
            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        false
    }
}
