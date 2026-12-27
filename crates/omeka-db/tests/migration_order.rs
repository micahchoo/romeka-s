//! A database that took 0007 before 0006 (main shipped the page versions before import v2 landed)
//! migrates to the full set through `omeka_db::migrate`, and ends with the schema a fresh database
//! gets. SQLite always; MySQL with the `mysql` feature and a server (`ROMEKA_MYSQL_URL`), which is
//! how the MySQL 8.0 and MariaDB 11 runs are made.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::path::{Path, PathBuf};

use omeka_db::repos::UserRepo;
use omeka_db::rows::NewUser;
use sqlx::SqlitePool;
use sqlx::migrate::Migrator;

/// The version the out-of-order database lacks.
const LATE: &str = "0006";

/// Every version an embedded set holds, in order.
fn all_versions(set: &Migrator) -> Vec<i64> {
    set.iter().map(|migration| migration.version).collect()
}

/// A folder holding the migrations of `dir` except [`LATE`], for a [`Migrator`] that leaves a
/// gap below the newest version.
fn migrations_without_late(dir: &str, name: &str) -> PathBuf {
    let target = std::env::temp_dir().join(format!(
        "romeka-db-{}-{name}-migrations",
        std::process::id()
    ));
    std::fs::create_dir_all(&target).unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join(dir);
    for entry in std::fs::read_dir(source).unwrap() {
        let path = entry.unwrap().path();
        let file = path.file_name().unwrap().to_string_lossy().to_string();
        if !file.starts_with(LATE) {
            std::fs::copy(&path, target.join(&file)).unwrap();
        }
    }
    target
}

fn ada() -> NewUser {
    NewUser {
        email: "ada@example.com".to_string(),
        name: "Ada".to_string(),
        password_hash: None,
        role: "global_admin".to_string(),
        is_active: true,
        created: None,
    }
}

async fn sqlite_versions(pool: &SqlitePool) -> Vec<i64> {
    sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
        .fetch_all(pool)
        .await
        .unwrap()
}

/// Every table, index and trigger with its SQL, sorted, without the sqlx bookkeeping.
async fn sqlite_schema(pool: &SqlitePool) -> Vec<(String, String, Option<String>)> {
    sqlx::query_as(
        "SELECT type, name, sql FROM sqlite_master WHERE name != '_sqlx_migrations'
         ORDER BY type, name",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn sqlite_0006_after_0007_reaches_the_fresh_schema() {
    let migrations = migrations_without_late("migrations", "sqlite-order");
    let path = common::test_path("order-0006-after-0007");
    common::remove_db(&path);
    let pool = omeka_db::open_file(&path).await.unwrap();
    let partial = Migrator::new(migrations.as_path()).await.unwrap();
    std::fs::remove_dir_all(&migrations).unwrap();
    partial.run(&pool).await.unwrap();
    let mut gap = all_versions(&omeka_db::MIGRATOR);
    gap.retain(|version| *version != 6);
    assert_eq!(sqlite_versions(&pool).await, gap, "the gap is in place");
    // Rows exist before the late version, so the 0004 rebuild is not the only thing under test.
    let user = UserRepo::new(&pool).create(&ada()).await.unwrap();

    omeka_db::migrate(&pool).await.unwrap();

    assert_eq!(
        sqlite_versions(&pool).await,
        all_versions(&omeka_db::MIGRATOR)
    );
    assert_eq!(UserRepo::new(&pool).get(user.id).await.unwrap(), Some(user));
    let fresh = common::memory().await;
    assert_eq!(sqlite_schema(&pool).await, sqlite_schema(&fresh).await);
    pool.close().await;
    common::remove_db(&path);
}

#[cfg(feature = "mysql")]
mod mysql {
    use super::*;

    use sqlx::{AssertSqlSafe, Connection, SqlSafeStr};

    async fn versions(pool: &sqlx::MySqlPool) -> Vec<i64> {
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(pool)
            .await
            .unwrap()
    }

    /// Every column with its type, nullability, default and collation, every index column, and
    /// every foreign key, sorted. The column position is left out: two migrations that add
    /// columns to one table in the other order give the same table.
    async fn schema(pool: &sqlx::MySqlPool) -> Vec<String> {
        let queries = [
            "SELECT CAST(CONCAT_WS('|', 'column', table_name, column_name, column_type,
                    is_nullable, IFNULL(column_default, 'NULL'), IFNULL(collation_name, ''), extra)
                    AS CHAR)
             FROM information_schema.columns
             WHERE table_schema = DATABASE() AND table_name != '_sqlx_migrations'",
            "SELECT CAST(CONCAT_WS('|', 'index', table_name, index_name, non_unique, seq_in_index,
                    column_name, IFNULL(sub_part, '')) AS CHAR)
             FROM information_schema.statistics
             WHERE table_schema = DATABASE() AND table_name != '_sqlx_migrations'",
            "SELECT CAST(CONCAT_WS('|', 'key', k.table_name, k.constraint_name, k.column_name,
                    k.referenced_table_name, k.referenced_column_name, r.delete_rule) AS CHAR)
             FROM information_schema.key_column_usage k
             JOIN information_schema.referential_constraints r
               ON r.constraint_schema = k.constraint_schema
              AND r.constraint_name = k.constraint_name
             WHERE k.table_schema = DATABASE()",
            "SELECT CAST(CONCAT_WS('|', 'check', constraint_name, check_clause) AS CHAR)
             FROM information_schema.check_constraints
             WHERE constraint_schema = DATABASE()",
        ];
        let mut rows = Vec::new();
        for query in queries {
            let found: Vec<String> = sqlx::query_scalar(query).fetch_all(pool).await.unwrap();
            rows.extend(found);
        }
        rows.sort();
        rows
    }

    /// A database where the run of `version` died after its first `done` statements.
    async fn interrupted(version: i64, done: usize) -> Option<common::MysqlTest> {
        let db = common::mysql_unmigrated().await?;
        let mut dying = omeka_db::mysql_migrator(&db.pool).await.unwrap();
        for one in dying.migrations.to_mut() {
            if one.version == version {
                let kept: String = one.sql.as_str().split_inclusive(";\n").take(done).collect();
                one.sql = AssertSqlSafe(format!("{kept}\nTHE PROCESS DIES;")).into_sql_str();
            }
        }
        // Its own connection, because a run that fails keeps sqlx's lock on the one it used.
        let mut connection = db.pool.acquire().await.unwrap().detach();
        dying.run(&mut connection).await.unwrap_err();
        connection.close().await.unwrap();
        Some(db)
    }

    /// A new migration joins by itself. If it fails here, write each of its statements so that it
    /// can run twice, or give its error to `ALREADY_DONE` in `schema.rs`.
    #[tokio::test]
    async fn a_migration_that_died_after_any_of_its_statements_is_completed_by_the_next_run() {
        let Some(fresh) = common::mysql().await else {
            return;
        };
        let want = schema(&fresh.pool).await;
        fresh.cleanup().await;
        // sqlx's `Migrator::run` on one connection is not a future that `spawn` takes.
        let here = tokio::task::LocalSet::new();
        // Each run has a pool, and the other tests take the server's connections too.
        let turns = std::rc::Rc::new(tokio::sync::Semaphore::new(4));
        let mut runs = tokio::task::JoinSet::new();
        for migration in omeka_db::MYSQL_MIGRATOR.iter().skip(1) {
            let version = migration.version;
            for done in 1..=migration.sql.as_str().matches(";\n").count() {
                let (want, turns) = (want.clone(), turns.clone());
                let stop = async move {
                    let _turn = turns.acquire().await.unwrap();
                    let db = interrupted(version, done).await.unwrap();
                    let outcome = omeka_db::migrate(&db.pool).await;
                    let got = (versions(&db.pool).await, schema(&db.pool).await);
                    db.pool.close().await;
                    db.cleanup().await;
                    let place = format!("{version} after statement {done}");
                    outcome.unwrap_or_else(|error| panic!("{place}: {error}"));
                    assert_eq!(got.0, all_versions(&omeka_db::MYSQL_MIGRATOR), "{place}");
                    assert_eq!(got.1, want, "{place}");
                };
                runs.spawn_local_on(stop, &here);
            }
        }
        assert!(runs.len() > 14, "every migration was stopped");
        here.run_until(runs.join_all()).await;
    }

    #[tokio::test]
    async fn a_stopped_migration_of_another_build_is_refused() {
        let Some(db) = interrupted(13, 1).await else {
            return;
        };
        sqlx::query("UPDATE _sqlx_migrations SET checksum = 'other' WHERE version = 13")
            .execute(&db.pool)
            .await
            .unwrap();
        let outcome = omeka_db::migrate(&db.pool).await;
        db.cleanup().await;
        assert!(outcome.unwrap_err().to_string().contains("13"));
    }

    #[tokio::test]
    async fn mysql_0006_after_0007_reaches_the_fresh_schema() {
        let Some(late) = common::mysql_unmigrated().await else {
            return;
        };
        let Some(fresh) = common::mysql().await else {
            late.cleanup().await;
            return;
        };
        let mut partial = omeka_db::mysql_migrator(&late.pool).await.unwrap();
        partial.migrations.to_mut().retain(|one| one.version != 6);
        partial.run(&late.pool).await.unwrap();
        let mut gap = all_versions(&omeka_db::MYSQL_MIGRATOR);
        gap.retain(|version| *version != 6);
        assert_eq!(versions(&late.pool).await, gap, "the gap is in place");
        let user = UserRepo::<sqlx::MySql>::new(&late.pool)
            .create(&ada())
            .await
            .unwrap();

        omeka_db::migrate(&late.pool).await.unwrap();

        assert_eq!(
            versions(&late.pool).await,
            all_versions(&omeka_db::MYSQL_MIGRATOR)
        );
        assert_eq!(
            UserRepo::<sqlx::MySql>::new(&late.pool)
                .get(user.id)
                .await
                .unwrap(),
            Some(user)
        );
        let (got, want) = (schema(&late.pool).await, schema(&fresh.pool).await);
        late.cleanup().await;
        fresh.cleanup().await;
        assert!(!want.is_empty());
        assert_eq!(got, want);
    }
}
