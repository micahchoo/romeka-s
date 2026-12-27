//! The crate error type.

/// Everything that can go wrong between a caller and the database.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("database error: {0}")]
    Sqlx(#[from] sqlx::Error),
    #[error("migration error: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
    /// A migration left this many rows referencing a row that does not exist.
    #[error("migration left {0} broken foreign key references")]
    BrokenReferences(i64),
    /// The disk did not take what SQLite wrote.
    #[error("the database is not on the disk: {0}")]
    Io(#[from] std::io::Error),
    /// A stored column holds a value the row type cannot represent. This is the row-parsing
    /// boundary: the database file is external data, so a bad value is an error, not a panic.
    #[error("column `{column}`: {reason}")]
    Column {
        column: &'static str,
        reason: String,
    },
    /// A value could not be encoded for the database before the statement ran.
    #[error("binding a value: {reason}")]
    Bind { reason: String },
    /// The operation has no counterpart on this engine, so the port refuses it rather than
    /// running a partial version.
    #[error("{engine} does not support {operation}: {reason}")]
    Unsupported {
        engine: &'static str,
        operation: &'static str,
        reason: &'static str,
    },
    /// The rows a write was planned from changed before it ran, or the row is in a state that
    /// refuses the write. Nothing was written; the caller reads again and decides.
    #[error("conflict: {0}")]
    Conflict(&'static str),
    /// A newer version ran these migrations, and their names say that this one must not work here.
    #[error(
        "a newer version changed this database (migration {}), and this version cannot work with \
         it. Use the newer version again, or restore the backup from before the upgrade",
        .0.iter().map(i64::to_string).collect::<Vec<_>>().join(", ")
    )]
    NewerSchema(Vec<i64>),
    /// The record was saved after the person who saves it now had read it. Nothing was written, and
    /// to read and decide again would only undo the other save: the person decides.
    #[error("the record was saved after it was opened")]
    Stale,
    /// The create's key made a record already. Nothing was written.
    #[error("this create was stored already")]
    Repeated,
}

impl DbError {
    /// True for a unique-constraint violation (upstream rejects these during validation, so a
    /// caller that sees this raced another writer or skipped validation).
    pub fn is_unique_violation(&self) -> bool {
        matches!(self, Self::Sqlx(sqlx::Error::Database(e)) if e.is_unique_violation())
    }

    /// True for [`DbError::Conflict`].
    pub fn is_conflict(&self) -> bool {
        matches!(self, Self::Conflict(_))
    }

    /// True for [`DbError::Stale`].
    pub fn is_stale(&self) -> bool {
        matches!(self, Self::Stale)
    }

    /// True for a foreign-key violation, such as deleting a row another table still references.
    pub fn is_foreign_key_violation(&self) -> bool {
        matches!(self, Self::Sqlx(sqlx::Error::Database(e)) if e.is_foreign_key_violation())
    }

    /// True where the write is known to have stored nothing: the database answered with a refusal,
    /// or the statement did not reach it. A connection lost during a commit is not such an answer.
    pub fn stored_nothing(&self) -> bool {
        matches!(
            self,
            Self::Sqlx(sqlx::Error::Database(_) | sqlx::Error::PoolTimedOut)
                | Self::Bind { .. }
                | Self::Repeated
        )
    }

    /// True where MySQL or MariaDB ended the transaction because of another one: each waited for the
    /// other, or a row changed after this transaction first read (MariaDB from 11.6). Nothing of it
    /// is stored, so it can run again. A lock wait that timed out is not one: it already lasted 50
    /// seconds, and each new try could last as long.
    pub(crate) fn lost_to_another_write(&self) -> bool {
        let Self::Sqlx(sqlx::Error::Database(error)) = self else {
            return false;
        };
        error.code().as_deref() == Some("40001") || row_changed(error.as_ref())
    }
}

/// `ER_CHECKREAD`, which has no SQLSTATE of its own.
#[cfg(feature = "mysql")]
fn row_changed(error: &dyn sqlx::error::DatabaseError) -> bool {
    error
        .try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>()
        .is_some_and(|error| error.number() == 1020)
}

#[cfg(not(feature = "mysql"))]
fn row_changed(_: &dyn sqlx::error::DatabaseError) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lost connection may have come after the commit, so its write may be stored.
    #[test]
    fn a_lost_connection_does_not_prove_that_nothing_was_stored() {
        let lost = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
        assert!(!DbError::from(sqlx::Error::Io(lost)).stored_nothing());
        assert!(DbError::from(sqlx::Error::PoolTimedOut).stored_nothing());
    }
}
