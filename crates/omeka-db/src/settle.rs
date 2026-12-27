//! Wait for the disk to hold what SQLite committed.

use std::fs::File;
use std::io::ErrorKind;
use std::path::Path;

use sqlx::SqlitePool;

use crate::DbError;

/// Sync the write-ahead log of the file `pool` has open. The log holds each committed transaction
/// until a checkpoint copies it into the database, and a checkpoint syncs both files itself. So
/// after this every earlier commit is on the disk, by whatever connection or process it was made.
///
/// The log is a plain file that SQLite puts no lock on, so to open and close it here is safe. The
/// database file is not: to close it would drop the locks this process holds.
pub(crate) async fn log_of(pool: &SqlitePool) -> Result<(), DbError> {
    let database = pool.connect_options().get_filename().to_path_buf();
    let synced = tokio::task::spawn_blocking(move || sync_log(&database)).await;
    synced.unwrap_or_else(|failed| Err(std::io::Error::other(failed)))?;
    Ok(())
}

fn sync_log(database: &Path) -> std::io::Result<()> {
    // SQLite puts the log beside the file a link points to.
    let log = database.canonicalize().map(|file| {
        let mut name = file.into_os_string();
        name.push("-wal");
        name
    });
    match log.and_then(File::open).and_then(|log| log.sync_data()) {
        // A database in memory, or one whose log a checkpoint has emptied and removed.
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        synced => synced,
    }
}
