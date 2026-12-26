//! The heartbeat of a job in the middle of a chunk.
//!
//! The files of one chunk can take minutes to move in a slow store, and a run that is silent for
//! two minutes is settled as dead. So a task beside the chunk loop writes the heartbeat every
//! [`HEARTBEAT_EVERY`]. It ends with the loop. It is silent while the job takes no step for
//! [`PATIENCE`], so a job that hangs is settled too.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use omeka_db::DbPool;
use omeka_db::ids::{BulkId, JobId};
use omeka_db::repos::{BulkRepo, HEARTBEAT_EVERY};
use omeka_db::rows::BulkPhase;
use omeka_db::with_db;

/// The longest one step may take before the job counts as hung. A step is the files of one media
/// moved or a chunk done; the longest in good order is the copy of a file of some gigabytes inside a bucket, which
/// has five minutes to answer.
const PATIENCE: Duration = Duration::from_secs(10 * 60);

/// The steps a job has taken: how its heartbeat knows slow work from none.
#[derive(Debug, Clone, Default)]
pub(super) struct Steps(Arc<AtomicU64>);

impl Steps {
    pub(super) fn took(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }

    fn taken(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

/// The heartbeat, for as long as this value lives.
pub(super) struct Beating(tokio::task::JoinHandle<()>);

impl Beating {
    pub(super) fn start(
        pool: &DbPool,
        run: BulkId,
        job: JobId,
        phase: BulkPhase,
        steps: &Steps,
    ) -> Self {
        let work = Work {
            pool: pool.clone(),
            run,
            job,
            phase,
            steps: steps.clone(),
        };
        Self(tokio::spawn(beat(work, HEARTBEAT_EVERY, PATIENCE)))
    }
}

impl Drop for Beating {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Work {
    pool: DbPool,
    run: BulkId,
    job: JobId,
    phase: BulkPhase,
    steps: Steps,
}

async fn beat(work: Work, every: Duration, patience: Duration) {
    let (mut seen, mut since) = (work.steps.taken(), Instant::now());
    loop {
        tokio::time::sleep(every).await;
        let taken = work.steps.taken();
        if taken != seen {
            (seen, since) = (taken, Instant::now());
        } else if since.elapsed() > patience {
            continue;
        }
        let beaten = with_db!(&work.pool, |db| BulkRepo::new(db)
            .beat(work.run, work.job, work.phase)
            .await);
        // A beat that fails is not the end of the run: the next one tries again.
        if let Ok(false) = beaten {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use omeka_db::repos::JobRepo;
    use omeka_db::rows::{BulkKind, NewBulk, NewJob};
    use serde_json::json;

    use super::*;

    const EVERY: Duration = Duration::from_millis(5);
    /// Long enough for some beats, however busy the machine.
    const SOME: Duration = Duration::from_millis(300);

    async fn running() -> (sqlx::SqlitePool, Work) {
        let pool = omeka_db::open_memory().await.unwrap();
        omeka_db::migrate(&pool).await.unwrap();
        let bulk = BulkRepo::new(&pool);
        let new = NewBulk {
            owner_id: None,
            kind: BulkKind::Edit,
            query: json!({}),
            change: json!({}),
            items: Vec::new(),
        };
        let run = bulk.create(&new).await.unwrap().id;
        let new = NewJob {
            owner_id: None,
            pid: None,
            status: None,
            class: "Bulk".to_string(),
            args: None,
            log: None,
            started: None,
        };
        let job = JobRepo::new(&pool).create(&new).await.unwrap().id;
        assert!(bulk.start(run, BulkPhase::Run).await.unwrap());
        bulk.set_job(run, job).await.unwrap();
        let work = Work {
            pool: pool.clone().into(),
            run,
            job,
            phase: BulkPhase::Run,
            steps: Steps::default(),
        };
        (pool, work)
    }

    /// Whether the heartbeat is written within [`SOME`].
    async fn beats(pool: &sqlx::SqlitePool) -> bool {
        const OLD: &str = "2000-01-01 00:00:00";
        sqlx::query("UPDATE romeka_bulk SET heartbeat = ?")
            .bind(OLD)
            .execute(pool)
            .await
            .unwrap();
        tokio::time::sleep(SOME).await;
        let beat: String = sqlx::query_scalar("SELECT heartbeat FROM romeka_bulk")
            .fetch_one(pool)
            .await
            .unwrap();
        beat != OLD
    }

    #[tokio::test]
    async fn it_ends_with_the_value_that_holds_it() {
        let (pool, work) = running().await;
        let beating = Beating(tokio::spawn(beat(work, EVERY, PATIENCE)));
        assert!(beats(&pool).await);
        drop(beating);
        tokio::task::yield_now().await;
        assert!(!beats(&pool).await);
    }

    #[tokio::test]
    async fn it_is_silent_while_the_job_takes_no_step() {
        let (pool, work) = running().await;
        let steps = work.steps.clone();
        let _beating = Beating(tokio::spawn(beat(work, EVERY, Duration::from_millis(100))));
        tokio::time::sleep(SOME).await;
        assert!(!beats(&pool).await, "a job that hangs");
        steps.took();
        assert!(beats(&pool).await, "a job that goes on");
    }

    #[tokio::test]
    async fn it_ends_when_the_run_is_closed() {
        let (pool, work) = running().await;
        let beating = tokio::spawn(beat(work, EVERY, PATIENCE));
        assert!(beats(&pool).await);
        sqlx::query("UPDATE romeka_bulk SET status = 'stopped'")
            .execute(&pool)
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), beating)
            .await
            .unwrap()
            .unwrap();
        assert!(!beats(&pool).await);
    }
}
