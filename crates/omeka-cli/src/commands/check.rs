//! `romeka check`: what the dashboard warns an administrator of, for a terminal and for cron.
//!
//! It prints nothing on stdout but the last word, and each problem on stderr, so a cron job that
//! throws stdout away sends mail only when a person has something to do.

use std::path::PathBuf;

use omeka_api::status::{self, Status};
use omeka_db::Location;

use crate::CliError;

/// Input for `romeka check`.
#[derive(Debug, Clone)]
pub struct CheckOptions {
    pub database: Location,
    /// Store root. Defaults to `files` beside the database.
    pub store: Option<PathBuf>,
}

/// Look at the backup, the stored files and the jobs.
///
/// # Errors
/// A [`CliError`] when the database cannot be read or the store cannot be opened.
pub async fn run(options: &CheckOptions) -> Result<Status, CliError> {
    let pool = options.database.open().await?;
    let store =
        crate::commands::file_store::open_store(&options.database, options.store.as_deref())?;
    let files = status::files(&pool, &store).await?;
    Ok(status::read(&pool, files).await?)
}
