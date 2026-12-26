//! The version of the bundled SQLite, and the options `.cargo/config.toml` builds it with.

#![allow(clippy::unwrap_used, clippy::expect_used)]

/// SQLite 3.51.3 has the fix for a rare bug in the write-ahead log, which every database file here
/// uses: <https://www.sqlite.org/wal.html#walresetbug>. `Cargo.lock` picks the version.
#[tokio::test]
async fn sqlite_has_the_fix_of_its_write_ahead_log() {
    let pool = omeka_db::open_memory().await.expect("open");
    let version: String = sqlx::query_scalar("SELECT sqlite_version()")
        .fetch_one(&pool)
        .await
        .expect("sqlite_version");
    let parts: Vec<u32> = version
        .split('.')
        .map(|part| part.parse().expect("a number"))
        .collect();
    assert!(parts >= vec![3, 51, 3], "SQLite is {version}");
}

/// Without them connections that read wait for each other, and nothing else shows it: every answer
/// stays right.
#[tokio::test]
async fn sqlite_shares_no_lock_between_connections() {
    let pool = omeka_db::open_memory().await.expect("open");
    let options: Vec<String> = sqlx::query_scalar("PRAGMA compile_options")
        .fetch_all(&pool)
        .await
        .expect("compile_options");
    let has = |name: &str| options.iter().any(|option| option == name);
    assert!(
        has("DEFAULT_MEMSTATUS=0") && !has("ENABLE_MEMORY_MANAGEMENT"),
        "SQLite was built without the flags in .cargo/config.toml. Run cargo inside the repository. \
         If LIBSQLITE3_FLAGS is set in your environment, unset it or add those flags to it. \
         SQLite has: {options:?}"
    );
    // The locks that go are the shared ones. Each connection keeps its own.
    assert!(has("THREADSAFE=1"), "SQLite has: {options:?}");
}
