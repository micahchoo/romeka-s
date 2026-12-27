//! The container's entrypoint on a first start that was cut short: the next start finishes the
//! install, and a database that is in use is never installed again. The real script runs, with a
//! stand-in for Caddy that ends, at once if no test asks for more, and so ends the script.

#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use omeka_cli::commands::install::{InstallOptions, run as install};
use omeka_db::repos::{SettingRepo, UserRepo};
use serde_json::json;
use sqlx::SqlitePool;

const ADMINISTRATOR: [(&str, &str); 3] = [
    ("ROMEKA_ADMIN_EMAIL", "admin@example.org"),
    ("ROMEKA_ADMIN_NAME", "Admin"),
    ("ROMEKA_ADMIN_PASSWORD", "made-up-password"),
];

fn database(at: &Path) -> PathBuf {
    at.join("db/romeka.db")
}

/// A deployment folder with the programs the script starts.
fn deployment() -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    for folder in ["bin", "db", "data/files", "dist"] {
        std::fs::create_dir_all(dir.path().join(folder)).unwrap();
    }
    let caddy = dir.path().join("bin/caddy");
    std::fs::write(&caddy, "#!/bin/sh\nexec sleep \"${CADDY_RUNS:-0}\"\n").unwrap();
    std::fs::set_permissions(&caddy, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_romeka"), dir.path().join("bin/romeka"))
        .unwrap();
    std::fs::write(dir.path().join("Caddyfile"), "").unwrap();
    dir
}

/// Start the container's script as `serve`, and wait for its end.
fn start(at: &Path, settings: &[(&str, &str)]) -> Output {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/entrypoint.sh");
    let path = std::env::var("PATH").unwrap();
    Command::new("bash")
        .arg(script)
        .env_clear()
        .env("PATH", format!("{}:{path}", at.join("bin").display()))
        .env("ROMEKA_DB", database(at))
        .env("ROMEKA_STORE", at.join("data/files"))
        .env("ROMEKA_DIST", at.join("dist"))
        .env("ROMEKA_CADDYFILE", at.join("Caddyfile"))
        .env("ROMEKA_BASE_URL", "http://localhost")
        .env("ROMEKA_DOMAIN", "localhost")
        .env("ROMEKA_ACME_EMAIL", "a@example.org")
        .env("ROMEKA_API_PORT", "0")
        // The pause of the watch outlives the script and holds its output, so it must be short.
        .env("ROMEKA_WATCH_SECS", "0.1")
        .envs(settings.iter().copied())
        .output()
        .expect("run the entrypoint")
}

async fn open(at: &Path) -> SqlitePool {
    omeka_db::open_file(database(at)).await.unwrap()
}

async fn emails(at: &Path) -> Vec<String> {
    let pool = open(at).await;
    let users = UserRepo::new(&pool)
        .list(&Default::default(), &Default::default())
        .await
        .unwrap();
    pool.close().await;
    users.into_iter().map(|user| user.email).collect()
}

#[tokio::test]
async fn a_first_start_that_was_cut_short_is_finished_by_the_next_one() {
    // Cut before the first table: the file holds one page and no table.
    let dir = deployment();
    let pool = open(dir.path()).await;
    sqlx::query("PRAGMA user_version = 1")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    assert!(std::fs::metadata(database(dir.path())).unwrap().len() > 0);
    let started = start(dir.path(), &ADMINISTRATOR);
    assert_eq!(
        emails(dir.path()).await,
        ["admin@example.org"],
        "{started:?}"
    );

    // Cut after the tables.
    let dir = deployment();
    let pool = open(dir.path()).await;
    omeka_db::migrate(&pool).await.unwrap();
    pool.close().await;
    let started = start(dir.path(), &ADMINISTRATOR);
    assert_eq!(
        emails(dir.path()).await,
        ["admin@example.org"],
        "{started:?}"
    );
}

/// An install rewrites the title, so a start of a database in use must not run one.
#[tokio::test]
async fn a_database_in_use_is_not_installed_again() {
    let dir = deployment();
    start(dir.path(), &ADMINISTRATOR);
    let pool = open(dir.path()).await;
    let title = json!("Our archive");
    let settings = SettingRepo::new(&pool);
    settings.set("installation_title", &title).await.unwrap();

    let started = start(dir.path(), &ADMINISTRATOR);

    assert_eq!(
        settings.get("installation_title").await.unwrap(),
        Some(title),
        "{started:?}"
    );
    // A database without a user, and no administrator named: nothing to install.
    sqlx::query("DELETE FROM user")
        .execute(&pool)
        .await
        .unwrap();
    let started = start(dir.path(), &[]);
    let said = String::from_utf8(started.stderr).unwrap();
    assert!(said.contains("romeka: serving"), "{said}");
}

/// The administrator is the last thing an install makes: whatever cuts it short, there is no user
/// yet, and that is how the next start knows.
#[tokio::test]
async fn an_install_makes_the_administrator_last() {
    let dir = deployment();
    let pool = open(dir.path()).await;
    omeka_db::migrate(&pool).await.unwrap();
    sqlx::query(
        "CREATE TRIGGER settings_first BEFORE INSERT ON user
         WHEN (SELECT count(*) FROM setting WHERE id = 'use_htmlpurifier') = 0
         BEGIN SELECT RAISE(ABORT, 'the settings are not there yet'); END",
    )
    .execute(&pool)
    .await
    .unwrap();

    let installed = install(&InstallOptions {
        database: database(dir.path()).into(),
        email: "admin@example.org".to_string(),
        name: "Admin".to_string(),
        password: "made-up-password".to_string(),
        title: "Test".to_string(),
        time_zone: "UTC".to_string(),
        locale: "en".to_string(),
    })
    .await;

    assert!(installed.unwrap().user_created);
}

/// A start that must not serve says why, each time in its own words, and installs nothing: with an
/// administrator in the settings too, and with more than one reason at once.
#[tokio::test]
async fn a_refused_start_says_why_and_leaves_the_database_as_it_is() {
    let dir = deployment();
    let at = dir.path();
    let refused = |settings: &[(&str, &str)]| {
        let before = std::fs::read(database(at)).unwrap();
        let settings: Vec<_> = settings
            .iter()
            .copied()
            .chain([("CADDY_RUNS", "60")])
            .collect();
        let started = start(at, &settings);
        let said = String::from_utf8(started.stderr).unwrap();
        assert_eq!(started.status.code(), Some(1), "{said}");
        assert!(!said.contains("installing"), "{said}");
        assert!(std::fs::read(database(at)).unwrap() == before, "{said}");
        said
    };
    start(at, &ADMINISTRATOR);
    let change = async |sql: &'static str| {
        let pool = open(at).await;
        sqlx::query(sql).execute(&pool).await.unwrap();
        pool.close().await;
    };

    // Three pictures whose files are not in the store.
    change(
        "INSERT INTO resource (id, is_public, created, resource_type) VALUES
           (901, 1, '2026-01-01 00:00:00', 'Omeka\\Entity\\Item'),
           (902, 1, '2026-01-01 00:00:00', 'Omeka\\Entity\\Media'),
           (903, 1, '2026-01-01 00:00:00', 'Omeka\\Entity\\Media'),
           (904, 1, '2026-01-01 00:00:00', 'Omeka\\Entity\\Media');
         INSERT INTO item (id) VALUES (901);
         INSERT INTO media (id, item_id, ingester, renderer, has_original, has_thumbnails,
                            storage_id, extension) VALUES
           (902, 901, 'upload', 'file', 1, 0, 'one', 'jpg'),
           (903, 901, 'upload', 'file', 1, 0, 'two', 'jpg'),
           (904, 901, 'upload', 'file', 1, 0, 'three', 'jpg')",
    )
    .await;
    let said = refused(&ADMINISTRATOR);
    assert!(said.contains("none of the 3 files"), "{said}");

    // Each reason that follows comes before the one that is there already.
    change("DELETE FROM _sqlx_migrations WHERE version = 15").await;
    let said = refused(&ADMINISTRATOR);
    assert!(said.contains("it lacks migration 15"), "{said}");

    change(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
         VALUES (9001, 'breaking of a newer version', 1, x'00', 0)",
    )
    .await;
    let said = refused(&ADMINISTRATOR);
    assert!(said.contains("a newer version changed"), "{said}");

    let marker = at.join("db/romeka.db.restoring");
    std::fs::write(&marker, "").unwrap();
    let said = refused(&ADMINISTRATOR);
    assert!(said.contains("began and did not end"), "{said}");
    std::fs::remove_file(marker).unwrap();

    std::fs::write(database(at), "this is no database, and it is long enough").unwrap();
    let said = refused(&ADMINISTRATOR);
    assert!(said.contains("not a database"), "{said}");

    // An empty file is a new installation, so it needs an administrator.
    std::fs::write(database(at), "").unwrap();
    let started = start(at, &[]);
    let said = String::from_utf8(started.stderr).unwrap();
    assert!(said.contains("ROMEKA_ADMIN_EMAIL is not set"), "{said}");
    start(at, &ADMINISTRATOR);
    assert_eq!(emails(at).await, ["admin@example.org"]);
}
