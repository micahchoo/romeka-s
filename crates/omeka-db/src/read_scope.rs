//! Stops a SQLite query whose caller is gone.
//!
//! sqlx runs SQLite on one thread per connection. When a caller is dropped (a request that times
//! out, a browser that disconnects) sqlx 0.8 does not interrupt that thread: it notices only when
//! it has a row to hand over, so a query that sorts or counts runs to its end. The connection stays
//! out of the pool until then.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sqlx::SqliteConnection;

/// SQLite virtual machine steps between two looks at the caller: well under a millisecond of work,
/// and more steps than a `COMMIT` or a `ROLLBACK` has, so neither is ever stopped.
const STEPS_BETWEEN_LOOKS: i32 = 10_000;

tokio::task_local! {
    /// Set once the caller that takes connections in this task is gone.
    static CALLER_GONE: Arc<AtomicBool>;
}

struct GoneOnDrop(Arc<AtomicBool>);

impl Drop for GoneOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Run `work`, and if it is dropped before it ends, stop the SQLite query it was waiting for.
///
/// For work that reads. A write it does make may be stopped too: SQLite then rolls back the whole
/// transaction, which sqlx does not learn of, and the pool closes that connection when it comes
/// back. So a write in `work` has to be one that the next request can make again.
///
/// Work that `work` hands to `tokio::spawn` is not covered and runs to its end. A connection must
/// not outlive `work`, as one that feeds a streamed response body would: its query is stopped when
/// `work` ends.
pub async fn stop_reads_when_dropped<F: Future>(work: F) -> F::Output {
    let gone = Arc::new(AtomicBool::new(false));
    let _guard = GoneOnDrop(Arc::clone(&gone));
    CALLER_GONE.scope(gone, work).await
}

/// Tie a connection leaving the pool to the caller that takes it. A caller outside
/// [`stop_reads_when_dropped`] (a job, an import, a write) gets a connection nothing interrupts,
/// so the last caller's handler has to go.
pub(crate) async fn follow_caller(conn: &mut SqliteConnection) -> Result<(), sqlx::Error> {
    let gone = CALLER_GONE.try_with(Arc::clone).ok();
    let mut handle = conn.lock_handle().await?;
    match gone {
        Some(gone) => {
            handle.set_progress_handler(STEPS_BETWEEN_LOOKS, move || !gone.load(Ordering::Relaxed))
        }
        None => handle.remove_progress_handler(),
    }
    Ok(())
}
