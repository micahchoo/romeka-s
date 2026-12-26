//! Embedded migrations, one set per backend.
//!
//! `migrations/0001_init.sql` is the SQLite translation of the upstream install schema
//! (`application/data/install/schema.sql` at the frozen SHA). Its effects already include every
//! DDL migration in `application/data/migrations/`; see `SCHEMA-NOTES.md`.
//!
//! `migrations-mysql/0001_init.sql` is upstream's `schema.sql` itself, with `IF NOT EXISTS` added
//! to every `CREATE TABLE`. That is the point of the MySQL backend: the operator points the port at
//! an Omeka S database that already exists, and the migration leaves its tables alone.
//!
//! `sqlx` records applied versions in `_sqlx_migrations`, so running a migration set twice applies
//! the second run's nothing and leaves the schema unchanged. The upstream `migration` table stays
//! empty and exists for import/export fidelity only.
//!
//! SQLite changes a column's collation or constraints only by rebuilding the table (new table,
//! copy, drop, rename), and the drop runs every `ON DELETE` action of the tables that reference
//! it unless foreign key enforcement is off. The pragma cannot change inside a transaction, and
//! sqlx runs each SQLite migration inside one, so [`migrate`] turns enforcement off on its own
//! connection around the whole run, and refuses to finish if any reference is then broken.

#[cfg(feature = "mysql")]
use std::borrow::Cow;

use sqlx::migrate::Migrator;
#[cfg(feature = "mysql")]
use sqlx::migrate::{MigrateError, Migration};
#[cfg(feature = "mysql")]
use sqlx::{AssertSqlSafe, SqlSafeStr};
use sqlx::{Connection, SqlitePool};

use crate::DbPool;
use crate::error::DbError;

/// The embedded SQLite migration set, resolved from `crates/omeka-db/migrations` at compile time.
pub static MIGRATOR: Migrator = sqlx::migrate!();

/// The embedded MySQL migration set, resolved from `crates/omeka-db/migrations-mysql`.
#[cfg(feature = "mysql")]
pub static MYSQL_MIGRATOR: Migrator = sqlx::migrate!("./migrations-mysql");

/// Apply every embedded migration of the pool's engine that has not been applied yet. `pool` is
/// a SQLite pool, a MySQL pool, or a [`DbPool`] holding either.
///
/// A version below one already recorded is applied too: a deploy may record 0007 before a later
/// build brings 0006.
///
/// # Errors
/// A [`DbError`] for a failed migration, or, on SQLite, [`DbError::BrokenReferences`] when the run
/// left a row pointing at a row that does not exist.
pub async fn migrate<P: Clone + Into<DbPool>>(pool: &P) -> Result<(), DbError> {
    match pool.clone().into() {
        DbPool::Sqlite(pool) => migrate_sqlite(&pool).await,
        #[cfg(feature = "mysql")]
        DbPool::MySql(pool) => {
            mysql_migrator(&pool).await?.run(&pool).await?;
            Ok(())
        }
    }
}

/// [`MYSQL_MIGRATOR`] as the server behind `pool` can run it.
///
/// MySQL 0011 says `DROP CHECK`, which MariaDB does not parse. The file must stay as it is: sqlx
/// records the checksum of its text, and a database that applied it would refuse every later run.
/// So MariaDB gets the statement in its own words under the file's checksum, and one database
/// history is valid on both servers. MySQL keeps `DROP CHECK`, because it knows
/// `DROP CONSTRAINT` only from 8.0.19.
///
/// # Errors
/// A [`DbError`] when the server does not say what it is, or 0011 does not hold the statement that
/// MariaDB needs changed.
#[cfg(feature = "mysql")]
pub async fn mysql_migrator(pool: &sqlx::MySqlPool) -> Result<Migrator, DbError> {
    let version: String = sqlx::query_scalar("SELECT VERSION()")
        .fetch_one(pool)
        .await?;
    let mut migrations = MYSQL_MIGRATOR.migrations.to_vec();
    if version.to_ascii_lowercase().contains("mariadb") {
        reword_for_mariadb(&mut migrations)?;
    }
    Ok(Migrator {
        migrations: Cow::Owned(migrations),
        ..Migrator::DEFAULT
    })
}

/// Say 0011's `DROP CHECK` as MariaDB does. Text that is not there is an error: a replacement that
/// silently did nothing would leave MariaDB with a syntax error that names no cause.
#[cfg(feature = "mysql")]
fn reword_for_mariadb(migrations: &mut [Migration]) -> Result<(), DbError> {
    const MYSQL: &str = "DROP CHECK CK_ROMEKA_MEDIA_ANNOTATION_SHAPE;";
    const MARIADB: &str = "DROP CONSTRAINT CK_ROMEKA_MEDIA_ANNOTATION_SHAPE;";
    let migration = migrations
        .iter_mut()
        .find(|one| one.version == 11 && one.sql.as_str().contains(MYSQL))
        .ok_or_else(|| {
            MigrateError::Source(format!("MySQL migration 11 does not hold `{MYSQL}`").into())
        })?;
    migration.sql = AssertSqlSafe(migration.sql.as_str().replace(MYSQL, MARIADB)).into_sql_str();
    Ok(())
}

async fn migrate_sqlite(pool: &SqlitePool) -> Result<(), DbError> {
    let mut connection = pool.acquire().await?;
    sqlx::query("PRAGMA foreign_keys = OFF")
        .execute(&mut *connection)
        .await?;
    let outcome = run_unenforced(&mut connection).await;
    if outcome.is_ok() {
        sqlx::query("PRAGMA foreign_keys = ON")
            .execute(&mut *connection)
            .await?;
    } else {
        // The connection may hold enforcement off; it must never serve another query.
        connection.detach().close().await.ok();
    }
    outcome
}

async fn run_unenforced(connection: &mut sqlx::SqliteConnection) -> Result<(), DbError> {
    MIGRATOR.run(&mut *connection).await?;
    let broken: i64 = sqlx::query_scalar("SELECT count(*) FROM pragma_foreign_key_check")
        .fetch_one(&mut *connection)
        .await?;
    if broken > 0 {
        return Err(DbError::BrokenReferences(broken));
    }
    Ok(())
}

/// Here and not in `tests/`, because it needs no server: CI has none.
#[cfg(all(test, feature = "mysql"))]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn mariadb_gets_its_own_words_for_0011_and_nothing_else_changes() {
        let mut reworded = MYSQL_MIGRATOR.migrations.to_vec();
        reword_for_mariadb(&mut reworded).unwrap();

        assert_eq!(reworded.len(), MYSQL_MIGRATOR.migrations.len());
        for (new, file) in reworded.iter().zip(MYSQL_MIGRATOR.iter()) {
            assert_eq!(new.version, file.version);
            assert_eq!(new.checksum, file.checksum, "version {}", file.version);
            assert!(
                !new.sql.as_str().contains("DROP CHECK"),
                "version {}",
                file.version
            );
            assert_eq!(new.sql != file.sql, file.version == 11);
        }
    }

    #[test]
    fn a_migration_without_the_expected_statement_is_an_error() {
        let mut reworded = MYSQL_MIGRATOR.migrations.to_vec();
        reword_for_mariadb(&mut reworded).unwrap();
        let error = reword_for_mariadb(&mut reworded).unwrap_err();
        assert!(error.to_string().contains("migration 11"), "{error}");
        assert!(reword_for_mariadb(&mut []).is_err());
    }
}
