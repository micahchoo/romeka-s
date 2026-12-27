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

    use std::time::Duration;

    use sqlx::{AssertSqlSafe, Connection, SqlSafeStr};

    async fn versions(pool: &sqlx::MySqlPool) -> Vec<i64> {
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(pool)
            .await
            .unwrap()
    }

    /// The lines of `SHOW CREATE TABLE` for every table: its columns, keys, checks and options,
    /// sorted. Sorted, because two migrations that add columns to one table in the other order give
    /// the same table.
    ///
    /// Not from `information_schema`: MySQL plans a query there from statistics of its own tables,
    /// which the suite changes all the time by making and dropping databases. With a bad plan the
    /// query for the foreign keys stood for minutes.
    async fn schema(pool: &sqlx::MySqlPool) -> Vec<String> {
        let tables: Vec<Vec<u8>> = sqlx::query_scalar("SHOW TABLES")
            .fetch_all(pool)
            .await
            .unwrap();
        let mut lines = Vec::new();
        for table in tables {
            let table = String::from_utf8(table).unwrap();
            if table == "_sqlx_migrations" {
                continue;
            }
            let show = AssertSqlSafe(format!("SHOW CREATE TABLE `{table}`"));
            let (_, sql): (String, String) = sqlx::query_as(show).fetch_one(pool).await.unwrap();
            lines.extend(sql.lines().map(|line| {
                // The next id is of the rows, not of the schema.
                let words = line.trim().trim_end_matches(',').split(' ');
                let kept: Vec<&str> = words
                    .filter(|word| !word.starts_with("AUTO_INCREMENT="))
                    .collect();
                format!("{table}: {}", kept.join(" "))
            }));
        }
        lines.sort();
        lines
    }

    /// The migrations of the server up to `version`.
    async fn migrator_to(pool: &sqlx::MySqlPool, version: i64) -> Migrator {
        let mut set = omeka_db::mysql_migrator(pool).await.unwrap();
        set.migrations.to_mut().retain(|one| one.version <= version);
        set
    }

    /// Run the migrations up to `version`, and die after the first `done` statements of that one.
    async fn interrupt(pool: &sqlx::MySqlPool, version: i64, done: usize) {
        let mut dying = migrator_to(pool, version).await;
        let last = dying.migrations.to_mut().last_mut().unwrap();
        let kept: String = last
            .sql
            .as_str()
            .split_inclusive(";\n")
            .take(done)
            .collect();
        last.sql = AssertSqlSafe(format!("{kept}\nTHE PROCESS DIES;")).into_sql_str();
        // Its own connection, because a run that fails keeps sqlx's lock on the one it used.
        let mut connection = pool.acquire().await.unwrap().detach();
        dying.run(&mut connection).await.unwrap_err();
        connection.close().await.unwrap();
    }

    /// How many statements the file of a migration has.
    fn length(migration: &sqlx::migrate::Migration) -> usize {
        migration.sql.as_str().matches(";\n").count()
    }

    /// Take a new database through every version. A version with at least `done` statements dies
    /// after that many, and the next run completes it. Answers the schema after each version that
    /// died so, or after each version when `done` is 0 and none does.
    async fn walk(done: usize) -> Vec<(i64, Vec<String>)> {
        let db = common::mysql_unmigrated().await.unwrap();
        let mut seen = Vec::new();
        // The first version is upstream's schema: a database has it before Romeka comes.
        for (index, migration) in omeka_db::MYSQL_MIGRATOR.iter().enumerate() {
            let version = migration.version;
            let dies = index > 0 && done > 0 && done <= length(migration);
            if dies {
                interrupt(&db.pool, version, done).await;
            }
            let set = migrator_to(&db.pool, version).await;
            omeka_db::migrate_mysql_to(&db.pool, &set)
                .await
                .unwrap_or_else(|error| panic!("{version} after statement {done}: {error}"));
            if dies || done == 0 {
                assert_eq!(versions(&db.pool).await, all_versions(&set));
                seen.push((version, schema(&db.pool).await));
            }
        }
        db.pool.close().await;
        db.cleanup().await;
        seen
    }

    /// A new migration joins by itself. If it fails here, write each of its statements so that it
    /// can run twice, or give its error to `ALREADY_DONE` in `schema.rs`.
    ///
    /// One database for each place in a file, and not one for each statement of each file: database
    /// 3 dies after the third statement of every version that has one. So a new migration adds its
    /// own statements to the walks and no walk, unless it is the longest.
    #[tokio::test]
    async fn a_migration_that_died_after_any_of_its_statements_is_completed_by_the_next_run() {
        if common::mysql_url().is_none() {
            return;
        }
        let stops = omeka_db::MYSQL_MIGRATOR.iter().skip(1).map(length);
        let (longest, all) =
            stops.fold((0, 0), |(longest, all), one| (longest.max(one), all + one));
        // sqlx's `Migrator::run` on one connection is not a future that `spawn` takes.
        let here = tokio::task::LocalSet::new();
        // Each walk has a pool, and the other tests take the server's connections too.
        let turns = std::rc::Rc::new(tokio::sync::Semaphore::new(4));
        let mut walks = tokio::task::JoinSet::new();
        for done in 0..=longest {
            let turns = turns.clone();
            let walk = async move {
                let _turn = turns.acquire().await.unwrap();
                (done, walk(done).await)
            };
            walks.spawn_local_on(walk, &here);
        }
        // Far more than it takes. A server that stands still then fails here by name, and does not
        // hold the run up.
        let mut walked =
            tokio::time::timeout(Duration::from_secs(180), here.run_until(walks.join_all()))
                .await
                .expect("the walks end");
        walked.sort_by_key(|(done, _)| *done);
        let (_, straight) = walked.remove(0);
        let straight: std::collections::HashMap<i64, Vec<String>> = straight.into_iter().collect();
        let mut compared = 0;
        for (done, seen) in walked {
            for (version, got) in seen {
                let want = &straight[&version];
                let lacks: Vec<_> = want.iter().filter(|line| !got.contains(line)).collect();
                let extra: Vec<_> = got.iter().filter(|line| !want.contains(line)).collect();
                assert!(
                    got == *want,
                    "{version} after statement {done}: lacks {lacks:#?}, has {extra:#?}"
                );
                compared += 1;
            }
        }
        assert_eq!(
            compared, all,
            "every migration was stopped at every statement"
        );
        assert!(all > 14);
    }

    #[tokio::test]
    async fn a_stopped_migration_of_another_build_is_refused() {
        let Some(db) = common::mysql_unmigrated().await else {
            return;
        };
        interrupt(&db.pool, 13, 1).await;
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
