//! The options `.cargo/config.toml` builds the bundled SQLite with.

#![allow(clippy::unwrap_used, clippy::expect_used)]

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
