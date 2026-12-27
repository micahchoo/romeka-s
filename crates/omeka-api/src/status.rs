//! The state of an installation: its backup, its stored files and its jobs.
//!
//! [`read`] looks at the three and answers one state for each. The dashboard, the System page and
//! `romeka check` all show this one answer, so they cannot disagree. A person can act on each state
//! that is a problem, and it goes away when they did: a warning that is always there is read by
//! nobody.
//!
//! - **Backup.** `romeka backup` records its own end here ([`record_backup`]), because nothing else
//!   can know of it. An administrator whose backups are made another way (a MySQL dump, a snapshot of
//!   the disk) says so once ([`set_elsewhere`]), and the line is quiet from then on.
//! - **Files.** The newest and the oldest originals are looked for, [`LOOKED_AT`] at most. This finds
//!   a store that is not mounted, or a folder that was moved. One lost file among thousands is what
//!   the check of the stored files (`crate::fixity`) and the backup find.
//! - **Jobs.** Of each kind the job that ended last, when it failed in the last [`FAILED_DAYS`] days,
//!   so a later run that worked takes the line away. An import and a bulk change are left out: each has a
//!   screen of its own that says how it ended.

use std::collections::HashMap;
use std::sync::Arc;

use chrono::{DateTime, Duration, NaiveDateTime, SecondsFormat, Utc};
use omeka_db::repos::{ItemFilter, ItemRepo, JobRepo, MediaRepo, Paging, SettingRepo};
use omeka_db::rows::JobOutline;
use omeka_db::{DbError, DbPool, with_db};
use omeka_media::store::{Store, StorePrefix, storage_path};
use serde::{Deserialize, Serialize};

use crate::errors::ApiError;
use crate::read::db_error;

/// The `setting` row that keeps what is known of the backups.
pub const BACKUP: &str = "romeka_backup";

/// A backup older than this is a problem. It leaves room for the archive that is saved each week.
pub const BACKUP_DAYS: i64 = 8;

/// How many originals [`read`] looks for: half of them the newest, half the oldest.
pub const LOOKED_AT: i64 = 20;

/// How long a failed job is shown.
pub const FAILED_DAYS: i64 = 7;

/// How long a job may wait for its turn.
const WAIT_HOURS: i64 = 1;

/// What is recorded of the backups.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Record {
    /// When `romeka backup` last wrote an archive.
    made: Option<DateTime<Utc>>,
    /// The last run that wrote none, until one does.
    failed: Option<Failed>,
    /// An administrator said that the backups are made another way.
    elsewhere: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Failed {
    at: DateTime<Utc>,
    why: String,
}

/// The three states, as `GET /api/romeka/status` answers them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Status {
    pub backup: Backup,
    pub files: Files,
    pub jobs: Jobs,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum Backup {
    Good {
        made: String,
    },
    /// The last run wrote no archive.
    Failed {
        at: String,
        why: String,
    },
    /// The last archive is over [`BACKUP_DAYS`] days old.
    Old {
        made: String,
    },
    /// No backup is known, and the oldest item is over [`BACKUP_DAYS`] days old.
    Unknown,
    /// No backup is known, and there is nothing yet that would be lost.
    New,
    Elsewhere,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum Files {
    Good {
        looked: usize,
    },
    Missing {
        looked: usize,
        missing: usize,
    },
    /// The store does not answer.
    Silent {
        why: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum Jobs {
    Good,
    /// The newest job that failed.
    Failed {
        job: u64,
        at: String,
    },
    /// A job that has not started after [`WAIT_HOURS`].
    Waiting {
        job: u64,
        since: String,
    },
}

impl Status {
    /// One sentence for each problem, for a terminal and for the mail of a cron job.
    #[must_use]
    pub fn problems(&self) -> Vec<String> {
        let backup = match &self.backup {
            Backup::Good { .. } | Backup::New | Backup::Elsewhere => None,
            Backup::Failed { at, why } => Some(format!("the backup of {at} failed: {why}")),
            Backup::Old { made } => Some(format!("there is no new backup since {made}")),
            Backup::Unknown => Some(
                "no backup is known; run `romeka backup`, or say on the System page that you make \
                 them another way"
                    .to_string(),
            ),
        };
        let files = match &self.files {
            Files::Good { .. } => None,
            Files::Missing { looked, missing } => Some(format!(
                "{missing} of the {looked} stored files looked at are missing"
            )),
            Files::Silent { why } => Some(format!("the file store does not answer: {why}")),
        };
        let jobs = match &self.jobs {
            Jobs::Good => None,
            Jobs::Failed { job, at } => Some(format!("job {job} failed at {at}")),
            Jobs::Waiting { job, since } => Some(format!("job {job} waits since {since}")),
        };
        [backup, files, jobs].into_iter().flatten().collect()
    }
}

/// Look at the three. `files` is an answer of [`files`] that the caller kept, or one it just asked
/// for.
///
/// # Errors
/// A database error.
pub async fn read(pool: &DbPool, files: Files) -> Result<Status, ApiError> {
    let now = Utc::now();
    let recent = now.naive_utc() - Duration::days(FAILED_DAYS);
    let jobs =
        with_db!(pool, |db| JobRepo::new(db).outlines_since(recent).await).map_err(db_error)?;
    Ok(Status {
        backup: backup(pool, now).await.map_err(db_error)?,
        files,
        jobs: jobs_state(&jobs, now.naive_utc()),
    })
}

/// Look for the newest and the oldest originals. The store is asked on a thread of its own.
///
/// # Errors
/// A database error, or the thread did not finish. A store that does not answer is a state.
pub async fn files(pool: &DbPool, store: &Arc<dyn Store>) -> Result<Files, ApiError> {
    let names = with_db!(pool, |db| MediaRepo::new(db)
        .originals_at_both_ends(LOOKED_AT / 2)
        .await)
    .map_err(db_error)?;
    let store = Arc::clone(store);
    tokio::task::spawn_blocking(move || {
        let mut missing = 0;
        for (storage_id, extension) in &names {
            let path = storage_path(StorePrefix::Original, storage_id, extension.as_deref());
            match store.exists(&path) {
                Ok(true) => {}
                Ok(false) => missing += 1,
                Err(error) => {
                    return Files::Silent {
                        why: error.to_string(),
                    };
                }
            }
        }
        let looked = names.len();
        if missing == 0 {
            Files::Good { looked }
        } else {
            Files::Missing { looked, missing }
        }
    })
    .await
    .map_err(|error| ApiError::internal(format!("the look at the store did not finish: {error}")))
}

async fn backup(pool: &DbPool, now: DateTime<Utc>) -> Result<Backup, DbError> {
    let record = record(pool).await?;
    let late = now - Duration::days(BACKUP_DAYS);
    if record.elsewhere {
        return Ok(Backup::Elsewhere);
    }
    if let Some(Failed { at, why }) = record.failed {
        return Ok(Backup::Failed { at: iso(at), why });
    }
    if let Some(made) = record.made {
        let made_at = iso(made);
        return Ok(if made < late {
            Backup::Old { made: made_at }
        } else {
            Backup::Good { made: made_at }
        });
    }
    let oldest = with_db!(pool, |db| ItemRepo::new(db)
        .list(&ItemFilter::default(), &Paging::new(1, 0))
        .await)?;
    let worked = oldest
        .first()
        .is_some_and(|item| item.resource.created < late.naive_utc());
    Ok(if worked { Backup::Unknown } else { Backup::New })
}

/// The state that `jobs`, oldest first, have at `now`. A job that ended over [`FAILED_DAYS`] days
/// ago has no part in it, so the caller need not read one.
fn jobs_state(jobs: &[JobOutline], now: NaiveDateTime) -> Jobs {
    let waits = jobs.iter().find(|job| {
        job.ended.is_none()
            && job.status.as_deref() == Some("starting")
            && job.started < now - Duration::hours(WAIT_HOURS)
    });
    if let Some(job) = waits {
        return Jobs::Waiting {
            job: job.id.0,
            since: iso(job.started.and_utc()),
        };
    }
    let mut last: HashMap<&str, (NaiveDateTime, &JobOutline)> = HashMap::new();
    for job in jobs.iter().filter(|job| !has_own_screen(&job.class)) {
        let Some(ended) = job.ended else { continue };
        let of_kind = last.entry(&job.class).or_insert((ended, job));
        if ended >= of_kind.0 {
            *of_kind = (ended, job);
        }
    }
    last.into_values()
        .filter(|(ended, job)| {
            job.status.as_deref() == Some("error") && *ended > now - Duration::days(FAILED_DAYS)
        })
        .map(|(ended, job)| (job.id.0, ended))
        .max()
        .map_or(Jobs::Good, |(job, ended)| Jobs::Failed {
            job,
            at: iso(ended.and_utc()),
        })
}

fn has_own_screen(class: &str) -> bool {
    [
        crate::import::run::RUN_JOB,
        crate::import::undo::UNDO_JOB,
        crate::import::scan::SCAN_JOB,
        crate::import::unzip::UNZIP_JOB,
        crate::bulk::RUN_JOB,
        crate::bulk::UNDO_JOB,
    ]
    .contains(&class)
}

/// Record that `romeka backup` ended now: well, or with `failed` as the reason it wrote no archive.
///
/// # Errors
/// A database error.
pub async fn record_backup(pool: &DbPool, failed: Option<&str>) -> Result<(), DbError> {
    let mut record = record(pool).await?;
    match failed {
        None => {
            record.made = Some(Utc::now());
            record.failed = None;
        }
        Some(why) => {
            record.failed = Some(Failed {
                at: Utc::now(),
                why: why.to_string(),
            });
        }
    }
    store(pool, &record).await
}

/// Record whether the backups are made another way.
///
/// # Errors
/// A database error.
pub async fn set_elsewhere(pool: &DbPool, elsewhere: bool) -> Result<(), DbError> {
    let mut record = record(pool).await?;
    record.elsewhere = elsewhere;
    store(pool, &record).await
}

/// What is recorded. A row that does not read as a record counts as none.
async fn record(pool: &DbPool) -> Result<Record, DbError> {
    let row = with_db!(pool, |db| SettingRepo::new(db).get(BACKUP).await)?;
    Ok(row
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default())
}

async fn store(pool: &DbPool, record: &Record) -> Result<(), DbError> {
    let value = serde_json::to_value(record).map_err(|error| DbError::Bind {
        reason: error.to_string(),
    })?;
    with_db!(pool, |db| SettingRepo::new(db).set(BACKUP, &value).await)
}

fn iso(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use omeka_db::rows::NewJob;

    /// Numbers that are the same in every run (a 64-bit linear congruential generator).
    struct Dice(u64);

    impl Dice {
        fn below(&mut self, sides: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 33) % sides
        }
    }

    /// One made-up job, that started and ended up to twelve days before `now`.
    async fn add(db: &sqlx::SqlitePool, dice: &mut Dice, now: NaiveDateTime) {
        let classes = ["A", "B", crate::import::run::RUN_JOB];
        let started = now - Duration::hours(dice.below(12 * 24).cast_signed());
        let job = JobRepo::new(db)
            .create(&NewJob {
                owner_id: None,
                pid: None,
                status: Some("starting".to_string()),
                class: classes[dice.below(3) as usize].to_string(),
                args: None,
                log: None,
                started: Some(started),
            })
            .await
            .expect("create");
        if dice.below(8) == 0 {
            return;
        }
        // Also at the second where the days end, and one beside it.
        let edge = now - Duration::days(FAILED_DAYS);
        let ended = match dice.below(6) {
            0 => edge + Duration::seconds(dice.below(3).cast_signed() - 1),
            _ => now - Duration::hours(dice.below(12 * 24).cast_signed()),
        };
        let status = ["error", "completed", "stopped"][dice.below(3) as usize];
        sqlx::query("UPDATE job SET status = ?, ended = ? WHERE id = ?")
            .bind(status)
            .bind(ended.format("%Y-%m-%d %H:%M:%S").to_string())
            .bind(job.id.0.cast_signed())
            .execute(db)
            .await
            .expect("end");
    }

    /// [`read`] asks for the jobs of the last days only. That must answer what all of them would.
    #[tokio::test]
    async fn the_recent_jobs_give_the_state_that_all_of_them_give() {
        let mut dice = Dice(20_261_227);
        let mut seen = [0; 3];
        for round in 0..150 {
            let db = omeka_db::open_memory().await.expect("open");
            omeka_db::migrate(&db).await.expect("migrate");
            let now = Utc::now().naive_utc();
            for _ in 0..=dice.below(9) {
                add(&db, &mut dice, now).await;
            }
            let recent = now - Duration::days(FAILED_DAYS);
            let jobs = JobRepo::new(&db);
            let all = jobs.outlines().await.expect("all");
            let some = jobs.outlines_since(recent).await.expect("some");
            let state = jobs_state(&all, now);
            assert_eq!(jobs_state(&some, now), state, "round {round}: {all:?}");
            seen[match state {
                Jobs::Good => 0,
                Jobs::Failed { .. } => 1,
                Jobs::Waiting { .. } => 2,
            }] += 1;
        }
        assert!(seen.iter().all(|rounds| *rounds > 9), "{seen:?}");
    }
}
