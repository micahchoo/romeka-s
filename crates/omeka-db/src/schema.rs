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
use sqlx::migrate::{Migrate, MigrateError, Migration};
#[cfg(feature = "mysql")]
use sqlx::mysql::{MySqlConnection, MySqlDatabaseError};
#[cfg(feature = "mysql")]
use sqlx::{AssertSqlSafe, Executor, SqlSafeStr};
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
        DbPool::MySql(pool) => migrate_mysql(&pool).await,
    }
}

#[cfg(feature = "mysql")]
async fn migrate_mysql(pool: &sqlx::MySqlPool) -> Result<(), DbError> {
    let migrator = mysql_migrator(pool).await?;
    migrate_mysql_to(pool, &migrator).await
}

/// [`migrate`] with the set of `migrator`, which can end before the newest version. The tests step
/// through the versions with it.
///
/// # Errors
/// A [`DbError`] for a failed migration.
#[cfg(feature = "mysql")]
#[doc(hidden)]
pub async fn migrate_mysql_to(pool: &sqlx::MySqlPool, migrator: &Migrator) -> Result<(), DbError> {
    let mut connection = pool.acquire().await?;
    let outcome = async {
        finish_interrupted(&mut connection, migrator).await?;
        migrator.run(&mut *connection).await
    }
    .await;
    if outcome.is_err() {
        // The connection still holds sqlx's migration lock, and the next run would wait for it.
        connection.detach().close().await.ok();
    }
    Ok(outcome?)
}

/// Complete the migration that an earlier run left part way.
///
/// MySQL commits each schema statement by itself, so a migration is not one transaction there, and
/// its row says `success = false` until its last statement is done. Such a file runs again here one
/// statement at a time, and a statement whose work is there already is passed. A file that this
/// build does not hold word for word is left for sqlx to refuse.
///
/// Each statement of a MySQL migration must therefore be safe to run twice, or fail the second
/// time with one of [`ALREADY_DONE`]. `migration_order.rs` stops every migration after each of its
/// statements to prove it.
#[cfg(feature = "mysql")]
async fn finish_interrupted(
    connection: &mut MySqlConnection,
    migrator: &Migrator,
) -> Result<(), MigrateError> {
    let table = &*migrator.table_name;
    // A run that is still working holds the lock, and its file is not interrupted.
    connection.lock().await?;
    connection.ensure_migrations_table(table).await?;
    if let Some(version) = connection.dirty_version(table).await? {
        let recorded = connection.list_applied_migrations(table).await?;
        let same = |one: &&Migration| {
            one.version == version
                && recorded
                    .iter()
                    .any(|row| row.version == version && row.checksum == one.checksum)
        };
        if let Some(migration) = migrator.iter().find(same) {
            tracing::warn!("migration {version} was stopped part way; completing it");
            for statement in statements(migration.sql.as_str()) {
                let drops_table = statement.starts_with("DROP TABLE");
                match connection.execute(AssertSqlSafe(statement)).await {
                    Err(error) if !already_done(&error, drops_table) => {
                        return Err(MigrateError::ExecuteMigration(error, version));
                    }
                    _ => {}
                }
            }
            sqlx::query(AssertSqlSafe(format!(
                "UPDATE {table} SET success = TRUE WHERE version = ?"
            )))
            .bind(version)
            .execute(&mut *connection)
            .await?;
        }
    }
    connection.unlock().await
}

/// The statements of a migration file. Each ends at the end of a line, which a test below holds
/// every file to.
#[cfg(feature = "mysql")]
fn statements(sql: &str) -> Vec<String> {
    let code: Vec<&str> = sql
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .collect();
    code.join("\n")
        .split_inclusive(";\n")
        .map(|one| one.trim().to_string())
        .filter(|one| !one.is_empty())
        .collect()
}

/// The errors of a schema change that is there already. MySQL and MariaDB differ on a `CHECK`.
#[cfg(feature = "mysql")]
const ALREADY_DONE: [u16; 6] = [
    1060, // the column exists
    1061, // the index exists
    1091, // the column, index or (MariaDB) constraint to drop is gone
    1826, // the foreign key or (MariaDB) CHECK exists
    3821, // the CHECK to drop is gone
    3822, // the CHECK exists
];

/// The errors of a `DROP TABLE` on a table that another one references, on MariaDB and MySQL.
/// 0006 drops the tables of 0005 and makes tables of the same names: once a later statement made
/// one that references them, the drop was done. Foreign key checks stay on, because without them
/// a key that rows break would be accepted here.
#[cfg(feature = "mysql")]
const REFERENCED: [u16; 2] = [1451, 3730];

#[cfg(feature = "mysql")]
fn already_done(error: &sqlx::Error, drops_table: bool) -> bool {
    error
        .as_database_error()
        .and_then(|error| error.try_downcast_ref::<MySqlDatabaseError>())
        .map(MySqlDatabaseError::number)
        .is_some_and(|code| {
            ALREADY_DONE.contains(&code) || (drops_table && REFERENCED.contains(&code))
        })
}

/// How the schema of a database differs from the one this build knows, by migration version.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SchemaDifference {
    /// Migrations of this build that the database does not have, or that stopped part way.
    pub missing: Vec<i64>,
    /// Migrations the database has and this build does not know: a newer version made them.
    pub unknown: Vec<i64>,
    /// Those of `unknown` that this build must not work beside, because their file names say so:
    /// [`BREAKING`]. One that stopped part way counts too.
    pub breaking: Vec<i64>,
}

/// How the description of a migration begins that older programs must not work beside: the file is
/// `NNNN_breaking_<what>.sql`. sqlx stores the description in the database, so a program that does
/// not have the file still reads it there. A migration that only adds has no such name, and the
/// version before it goes on to work.
const BREAKING: &str = "breaking ";

/// Compare the migrations `pool`'s database has with the embedded set. It only reads.
///
/// # Errors
/// A [`DbError`] when the database cannot be read.
pub async fn schema_difference(pool: &DbPool) -> Result<SchemaDifference, DbError> {
    const APPLIED: &str = "SELECT version, description, success FROM _sqlx_migrations";
    let (known, recorded): (&Migrator, Vec<(i64, String, bool)>) = match pool {
        DbPool::Sqlite(pool) => {
            let recorded: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM sqlite_master WHERE name = '_sqlx_migrations'",
            )
            .fetch_one(pool)
            .await?;
            let rows = match recorded {
                0 => Vec::new(),
                _ => sqlx::query_as(APPLIED).fetch_all(pool).await?,
            };
            (&MIGRATOR, rows)
        }
        #[cfg(feature = "mysql")]
        DbPool::MySql(pool) => {
            let recorded: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM information_schema.tables
                 WHERE table_schema = DATABASE() AND table_name = '_sqlx_migrations'",
            )
            .fetch_one(pool)
            .await?;
            let rows = match recorded {
                0 => Vec::new(),
                _ => sqlx::query_as(APPLIED).fetch_all(pool).await?,
            };
            (&MYSQL_MIGRATOR, rows)
        }
    };
    let known: Vec<i64> = known.iter().map(|migration| migration.version).collect();
    let applied: Vec<i64> = recorded
        .iter()
        .filter(|(_, _, finished)| *finished)
        .map(|(version, ..)| *version)
        .collect();
    let mut unknown: Vec<i64> = applied
        .iter()
        .copied()
        .filter(|version| !known.contains(version))
        .collect();
    unknown.sort_unstable();
    let mut breaking: Vec<i64> = recorded
        .iter()
        .filter(|(version, description, _)| {
            description.starts_with(BREAKING) && !known.contains(version)
        })
        .map(|(version, ..)| *version)
        .collect();
    breaking.sort_unstable();
    Ok(SchemaDifference {
        missing: known
            .into_iter()
            .filter(|version| !applied.contains(version))
            .collect(),
        unknown,
        breaking,
    })
}

/// Refuse a database that a newer version changed so that this build cannot work with it.
///
/// # Errors
/// [`DbError::NewerSchema`], or the error of a database that cannot be read.
pub async fn refuse_breaking_schema(pool: &DbPool) -> Result<(), DbError> {
    let breaking = schema_difference(pool).await?.breaking;
    if breaking.is_empty() {
        return Ok(());
    }
    Err(DbError::NewerSchema(breaking))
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
    fn every_file_divides_into_single_statements() {
        for file in MYSQL_MIGRATOR.iter() {
            let statements = statements(file.sql.as_str());
            assert!(!statements.is_empty(), "version {}", file.version);
            for one in &statements {
                let code = one.split_once(" --").map_or(one.as_str(), |(code, _)| code);
                assert_eq!(code, one, "a comment on a line of its own");
                assert_eq!(one.matches(';').count(), 1, "one statement: {one}");
                assert!(one.ends_with(';'), "a `;` at the end: {one}");
            }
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
