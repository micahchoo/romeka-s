//! `omeka-db`: the storage layer for Romeka S, over SQLite or MySQL.
//!
//! Upstream is PHP with Doctrine and MySQL (`application/data/install/schema.sql` at the frozen
//! SHA). This crate keeps the upstream table and column names, the upstream foreign-key delete
//! actions, and the upstream datetime format (`YYYY-MM-DD HH:MM:SS`, UTC). The SQLite schema stores
//! that datetime form in `TEXT`; the MySQL schema is upstream's own DDL, so an existing Omeka S
//! database is a deployment target. Every deliberate divergence is listed in
//! `crates/omeka-db/SCHEMA-NOTES.md`.
//!
//! Shape of the crate:
//!
//! - [`open_memory`] and [`open_file`] build a SQLite pool with `PRAGMA foreign_keys=ON` (per
//!   connection), a 5 second busy timeout, and WAL journaling for file databases. [`open_mysql`]
//!   builds a MySQL pool from a URL.
//! - [`DbPool`] holds the pool of the engine a deployment runs, [`Location`] opens one, and
//!   [`with_db!`] runs a repository call on it.
//! - [`migrate`] applies the embedded DDL of the pool's engine; running it twice is a no-op.
//!   [`schema_difference`] says what it would apply.
//! - [`rows`] holds one struct per upstream table with a `from_row` that is the storage boundary.
//! - [`repos`] holds repositories over those rows. They are generic over [`Backend`], so one
//!   implementation serves both engines and the dialect differences live in [`backend`]. SQL
//!   strings live here and nowhere else in the workspace.
//!
//! Runtime `sqlx` queries only. No compile-time macros, no `DATABASE_URL` at build time. The MySQL
//! driver is behind the `mysql` feature; `open_mysql`, `DbPool::MySql` and the MySQL
//! [`Backend`] impl exist only with it on.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod error;
mod time;

pub mod backend;
mod fulltext;
pub mod ids;
mod pool;
mod read_scope;
pub mod repos;
pub mod rows;
pub mod schema;
mod settle;
mod worker_lock;
mod yielding;

pub use backend::Backend;
pub use error::DbError;
pub use pool::{DbPool, Location};
pub use read_scope::stop_reads_when_dropped;
pub use schema::{MIGRATOR, SchemaDifference, migrate, refuse_breaking_schema, schema_difference};
#[cfg(feature = "mysql")]
pub use schema::{MYSQL_MIGRATOR, migrate_mysql_to, mysql_migrator};
pub use worker_lock::{LockAttempt, WorkerLock};

use std::path::Path;
use std::time::Duration;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Connection, SqliteConnection, SqlitePool};

/// How long a connection waits on a locked database before returning `SQLITE_BUSY`.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Connections a file-backed pool keeps open. SQLite serialises writers anyway; readers benefit.
const FILE_POOL_CONNECTIONS: u32 = 5;

fn base_options() -> SqliteConnectOptions {
    SqliteConnectOptions::new()
        .foreign_keys(true)
        .busy_timeout(BUSY_TIMEOUT)
        .synchronous(SqliteSynchronous::Normal)
}

/// Open a private in-memory SQLite database, ready for [`migrate`].
///
/// One connection: SQLite gives every `:memory:` connection its own database, so a pool of two
/// would expose an empty schema on the second connection. For the same reason it has no
/// `after_release` hook as [`open_file`] has: closing the connection would drop the database.
pub async fn open_memory() -> Result<SqlitePool, DbError> {
    let options = base_options().in_memory(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?;
    Ok(pool)
}

/// Open a SQLite file database, creating the file if it does not exist, ready for [`migrate`].
///
/// WAL journaling keeps readers from blocking the writer, which matters once the server holds a
/// pool while a job writes.
pub async fn open_file(path: impl AsRef<Path>) -> Result<SqlitePool, DbError> {
    let options = base_options()
        .filename(path)
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal);
    let pool = SqlitePoolOptions::new()
        .max_connections(FILE_POOL_CONNECTIONS)
        .after_release(|conn, _| Box::pin(outside_transaction(conn)))
        // `follow_caller` waits for the connection's thread, which proves the connection alive as
        // the default ping does. Without the ping a checkout costs what it did.
        .test_before_acquire(false)
        .after_connect(|conn, _| Box::pin(read_scope::follow_caller(conn)))
        .before_acquire(|conn, _| {
            Box::pin(async move { read_scope::follow_caller(conn).await.map(|()| true) })
        })
        .connect_with(options)
        .await?;
    Ok(pool)
}

/// Whether a connection coming back to the pool may be used again: `false` closes it, which rolls
/// back what it had open.
///
/// A transaction left open keeps the write lock, and a later write on the connection would be
/// answered as saved but never committed. sqlx 0.9 rolls back when the caller of `begin_with` is
/// dropped (a browser that disconnects, a request that times out), which 0.8 did not. This check
/// holds whatever sqlx does.
///
/// The common release reads one counter in memory. A `Transaction` dropped in the ordinary way
/// has only queued its rollback, so the ping lets the queue run before the second look.
async fn outside_transaction(conn: &mut SqliteConnection) -> Result<bool, sqlx::Error> {
    if !conn.is_in_transaction() {
        return Ok(true);
    }
    conn.ping().await?;
    Ok(!conn.is_in_transaction())
}

/// Connections a MySQL pool keeps open, matching [`FILE_POOL_CONNECTIONS`] so both backends hand
/// the server the same concurrency.
#[cfg(feature = "mysql")]
const MYSQL_POOL_CONNECTIONS: u32 = 5;

/// Open a MySQL pool from a URL (`mysql://user:password@host:port/database`), ready for
/// [`migrate`].
///
/// The URL names an existing Omeka S database or an empty one. `sqlx` reads every other option
/// (`ssl-mode`, `timezone`, `charset`) from the query string, so the caller has the full
/// [`sqlx::mysql::MySqlConnectOptions`] surface through the URL.
#[cfg(feature = "mysql")]
pub async fn open_mysql(url: &str) -> Result<sqlx::MySqlPool, DbError> {
    use std::str::FromStr;

    use sqlx::Executor;
    use sqlx::mysql::{MySqlConnectOptions, MySqlPoolOptions};

    let mut options = MySqlConnectOptions::from_str(url)?;
    // The collation of upstream's tables. Without a name each server takes its own default for text
    // that comes from no column, and those of MySQL and MariaDB differ.
    let names_one = url
        .split_once('?')
        .is_some_and(|(_, query)| query.contains("collation="));
    if !names_one && options.get_charset() == "utf8mb4" {
        options = options.collation("utf8mb4_unicode_ci");
    }
    let pool = MySqlPoolOptions::new()
        .max_connections(MYSQL_POOL_CONNECTIONS)
        // sqlx does not know of a transaction whose `BEGIN` was sent for a caller that then
        // went away, so [`outside_transaction`] cannot see it. A rollback proves the connection
        // is alive as well as the default ping does, for the same one round trip, and ends what
        // was left open. `BEGIN` alone holds no lock, so the next use is soon enough.
        .test_before_acquire(false)
        .before_acquire(|conn, _| {
            Box::pin(async move {
                conn.execute("ROLLBACK").await?;
                Ok(true)
            })
        })
        .connect_with(options)
        .await?;
    Ok(pool)
}
