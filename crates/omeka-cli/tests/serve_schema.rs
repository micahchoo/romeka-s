//! `romeka serve` and a database of another version: it refuses one that lacks a migration and says
//! what to do, and it serves one that a newer version changed, unless that change breaks it.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Start `romeka serve` on a database whose migrations were changed by `sql`.
async fn serve(at: &Path, sql: &'static str) -> Child {
    let pool = omeka_db::open_file(at.join("romeka.db")).await.unwrap();
    omeka_db::migrate(&pool).await.unwrap();
    sqlx::query(sql).execute(&pool).await.unwrap();
    pool.close().await;
    Command::new(env!("CARGO_BIN_EXE_romeka"))
        .args(["serve", "-d", "romeka.db", "--port", "0"])
        .current_dir(at)
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(at.join("log")).unwrap())
        .spawn()
        .unwrap()
}

const STORE: [&str; 4] = ["-d", "romeka.db", "--store", "files"];

/// The exit code and the stderr of a command.
fn romeka(args: &[&str], at: &tempfile::TempDir) -> (Option<i32>, String) {
    let done = Command::new(env!("CARGO_BIN_EXE_romeka"))
        .args(args)
        .current_dir(at)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&done.stderr).into_owned();
    (done.status.code(), said)
}

/// Whether the server ended by itself within `limit`, and what it said.
fn ended(server: &mut Child, at: &Path, limit: Duration) -> (bool, String) {
    let deadline = Instant::now() + limit;
    let ended = loop {
        if server.try_wait().unwrap().is_some() {
            break true;
        }
        if Instant::now() > deadline {
            break false;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let _ = server.kill();
    let _ = server.wait();
    (ended, std::fs::read_to_string(at.join("log")).unwrap())
}

#[tokio::test]
async fn a_database_that_lacks_a_migration_is_refused_with_what_to_do() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = serve(
        dir.path(),
        "DELETE FROM _sqlx_migrations WHERE version >= 14",
    )
    .await;

    let (ended, said) = ended(&mut server, dir.path(), Duration::from_secs(20));

    assert!(ended, "the server serves the old schema: {said}");
    assert!(said.contains("it lacks migrations 14, 15"), "{said}");
    assert!(said.contains("romeka install"), "{said}");

    // The step before the migration.
    std::fs::create_dir(dir.path().join("files")).unwrap();
    let backup = romeka(&[&["backup", "--out", "b.tar"], &STORE[..]].concat(), &dir);
    assert_eq!(backup, (Some(0), String::new()));
}

/// The rollback of a bad upgrade: the old image, and the database as the new one left it.
#[tokio::test]
async fn a_database_that_a_newer_version_changed_is_served_with_a_warning() {
    let dir = tempfile::tempdir().unwrap();
    let mut server = serve(
        dir.path(),
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
         VALUES (9001, 'of a newer version', 1, x'00', 0)",
    )
    .await;

    let (ended, said) = ended(&mut server, dir.path(), Duration::from_secs(3));

    assert!(!ended, "the server refused the newer schema: {said}");
    assert!(said.contains("does not know migration 9001"), "{said}");
}

/// The same rollback, where the newer version said that older ones must not work beside it. No
/// command works on the database but `backup`, which copies it as it is.
#[tokio::test]
async fn a_database_that_a_breaking_migration_changed_is_refused_and_can_be_backed_up() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("files")).unwrap();
    let mut server = serve(
        dir.path(),
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
         VALUES (9001, 'breaking of a newer version', 1, x'00', 0)",
    )
    .await;

    let (ended, said) = ended(&mut server, dir.path(), Duration::from_secs(20));

    assert!(
        ended,
        "the server serves a schema it must not touch: {said}"
    );
    assert!(said.contains("migration 9001"), "{said}");
    assert!(said.contains("restore the backup"), "{said}");
    let run = |args: &[&str]| romeka(&[args, &STORE[..]].concat(), &dir);
    let waiting = run(&["media", "derivatives", "--waiting"]);
    assert_eq!(waiting.0, Some(1), "{}", waiting.1);
    let before = std::fs::read(dir.path().join("romeka.db")).unwrap();
    let backup = run(&["backup", "--out", "b.tar"]);
    assert_eq!(backup.0, Some(0), "{}", backup.1);
    // It writes nothing there, so it says that it left no note of itself.
    assert!(backup.1.contains("was not recorded"), "{}", backup.1);
    let restore = run(&["restore", "--in", "b.tar", "--force"]);
    assert_eq!(restore.0, Some(3), "{}", restore.1);
    assert!(restore.1.contains("migration 9001"), "{}", restore.1);
    assert_eq!(std::fs::read(dir.path().join("romeka.db")).unwrap(), before);
}
