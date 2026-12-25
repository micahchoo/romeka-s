//! A signed-in request beside another writer: reads do not wait for the write lock, and a request
//! in flight during sign-out does not restore the session.
//!
//! Both cases need two connections, so SQLite runs on a file here. `ROMEKA_MYSQL_URL` runs the same
//! bodies on MySQL (`common/engine.rs`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

use axum::http::StatusCode;
use omeka_api::session::{COOKIE_NAME, SessionStore, unix_now};
use omeka_db::repos::{SessionRepo, UserRepo};
use omeka_db::rows::NewUser;
use omeka_db::{DbPool, with_db};

use common::{engine, get_cookie, router, send};

/// A migrated database that takes more than one connection. The directory lives as long as the test.
async fn shared_pool() -> (DbPool, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    if engine::is_mysql() {
        return (engine::pool().await, dir);
    }
    let pool = omeka_db::open_file(dir.path().join("romeka.db"))
        .await
        .unwrap();
    omeka_db::migrate(&pool).await.unwrap();
    (pool.into(), dir)
}

/// A signed-in user's token, on a row last used `idle` seconds ago.
async fn session_idle_for(pool: &DbPool, idle: i64) -> String {
    let new = NewUser {
        email: "editor@example.org".to_string(),
        name: "A Person".to_string(),
        password_hash: None,
        role: "editor".to_string(),
        is_active: true,
        created: None,
    };
    let user = with_db!(pool, |db| UserRepo::new(db).create(&new).await).unwrap();
    let token = SessionStore::new(pool).create(user.id).await.unwrap();
    with_db!(pool, |db| {
        let sessions = SessionRepo::new(db);
        let row = sessions.get(&token).await.unwrap().unwrap();
        sessions
            .save(&token, &row.data, Some(unix_now() - idle))
            .await
    })
    .unwrap();
    token
}

#[tokio::test]
async fn a_signed_in_read_answers_while_another_connection_holds_the_write_lock() {
    let (pool, _dir) = shared_pool().await;
    let token = session_idle_for(&pool, 60).await;
    let app = router(pool.clone());

    with_db!(&pool, |db| {
        // The uncommitted DELETE holds SQLite's one write lock, and on MySQL the row's.
        let mut writer = db.begin().await.unwrap();
        sqlx::query("DELETE FROM session")
            .execute(&mut *writer)
            .await
            .unwrap();
        let me = send(
            app,
            get_cookie("/api/me", &format!("{COOKIE_NAME}={token}")),
        )
        .await;
        assert_eq!(me.status, StatusCode::OK, "{}", me.body);
        writer.rollback().await.unwrap();
    });
}

#[tokio::test]
async fn a_session_revoked_during_a_request_stays_revoked_and_refuses_it() {
    let (pool, _dir) = shared_pool().await;
    let token = session_idle_for(&pool, 600).await;
    let app = router(pool.clone());

    with_db!(&pool, |db| {
        let mut logout = db.begin().await.unwrap();
        sqlx::query("DELETE FROM session")
            .execute(&mut *logout)
            .await
            .unwrap();
        // The request reads the row, which is still there for it, and waits to refresh it.
        let cookie = format!("{COOKIE_NAME}={token}");
        let request =
            tokio::spawn(async move { send(app, get_cookie("/api/me", &cookie)).await.status });
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!request.is_finished(), "the refresh waits for the lock");
        logout.commit().await.unwrap();

        assert_eq!(request.await.unwrap(), StatusCode::UNAUTHORIZED);
        assert!(
            SessionRepo::new(db).get(&token).await.unwrap().is_none(),
            "the revoked row is still gone"
        );
    });
}

/// Sign in while a password change is under way: the login has read the old password, and the
/// change commits before the login can write its session.
#[tokio::test]
async fn a_sign_in_with_the_old_password_does_not_outlive_a_change_it_raced() {
    let (pool, _dir) = shared_pool().await;
    session_idle_for(&pool, 0).await;
    let hash = |plain| omeka_api::password::hash(plain).unwrap();
    let (old, new) = (hash("old-password"), hash("new-password"));
    let app = router(pool.clone());

    with_db!(&pool, |db| {
        sqlx::query("UPDATE user SET password_hash = ?")
            .bind(&old)
            .execute(db)
            .await
            .unwrap();
        let mut change = db.begin().await.unwrap();
        sqlx::query("UPDATE user SET password_hash = ?")
            .bind(&new)
            .execute(&mut *change)
            .await
            .unwrap();
        sqlx::query("DELETE FROM session")
            .execute(&mut *change)
            .await
            .unwrap();
        let body = r#"{"email":"editor@example.org","password":"old-password"}"#;
        let request = common::json_request("POST", "/api/login", body);
        let login = tokio::spawn(async move { send(app, request).await });
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(!login.is_finished(), "the login waits to write its session");
        change.commit().await.unwrap();

        let answer = login.await.unwrap();
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{}", answer.body);
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM session")
            .fetch_one(db)
            .await
            .unwrap();
        assert_eq!(left, 0);
    });
}
