//! A signed-in read while another connection holds SQLite's one write lock: the time of a session
//! or a key is not worth a wait, and what may not sign in is refused as it is without the lock.
//!
//! MySQL locks rows, not the database, so these cases are SQLite's alone.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::time::{Duration, Instant};

use axum::http::StatusCode;
use axum::http::header::{COOKIE, ORIGIN};
use common::{Answer, get, get_cookie, json_request, router, send};
use omeka_api::session::{COOKIE_NAME, SESSION_LIFETIME_SECS, unix_now};
use sqlx::{Sqlite, SqlitePool, Transaction};

/// Far from the 5 seconds a connection waits for the lock, and long for a loaded machine.
const AT_ONCE: Duration = Duration::from_secs(3);

/// A seeded file database, for more than one connection. The directory lives as long as the test.
async fn site() -> (SqlitePool, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let pool = omeka_db::open_file(dir.path().join("romeka.db"))
        .await
        .unwrap();
    omeka_db::migrate(&pool).await.unwrap();
    common::seed(&pool.clone().into()).await;
    (pool, dir)
}

async fn hold_the_lock(pool: &SqlitePool) -> Transaction<'static, Sqlite> {
    pool.begin_with("BEGIN IMMEDIATE").await.unwrap()
}

/// Not a drop, which rolls back a moment later: the next request could still meet the lock.
async fn free(lock: Option<Transaction<'static, Sqlite>>) {
    if let Some(lock) = lock {
        lock.rollback().await.unwrap();
    }
}

async fn sql(pool: &SqlitePool, statement: &str) {
    sqlx::query(sqlx::AssertSqlSafe(statement))
        .execute(pool)
        .await
        .unwrap();
}

/// A session row with this `data`, last used `idle` seconds ago.
async fn session(pool: &SqlitePool, token: &str, data: &str, idle: i64) {
    sqlx::query("INSERT INTO session (id, modified, data) VALUES (?, ?, ?)")
        .bind(token)
        .bind(unix_now() - idle)
        .bind(data.as_bytes())
        .execute(pool)
        .await
        .unwrap();
}

async fn admin_data(pool: &SqlitePool) -> String {
    let id: i64 = sqlx::query_scalar("SELECT id FROM user WHERE role = 'global_admin'")
        .fetch_one(pool)
        .await
        .unwrap();
    format!(r#"{{"user_id":{id}}}"#)
}

async fn idle(pool: &SqlitePool, token: &str) -> Option<i64> {
    let modified: Option<i64> = sqlx::query_scalar("SELECT modified FROM session WHERE id = ?")
        .bind(token)
        .fetch_optional(pool)
        .await
        .unwrap();
    modified.map(|at| unix_now() - at)
}

async fn users_with_cookie(pool: &SqlitePool, token: &str) -> Answer {
    let cookie = format!("{COOKIE_NAME}={token}");
    send(router(pool.clone()), get_cookie("/api/users", &cookie)).await
}

async fn users_with_key(pool: &SqlitePool) -> StatusCode {
    send(router(pool.clone()), get("/api/users", true))
        .await
        .status
}

async fn key_used(pool: &SqlitePool) -> Option<String> {
    sqlx::query_scalar("SELECT last_accessed FROM api_key WHERE id = ?")
        .bind(common::KEY_IDENTITY)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_session_due_for_a_refresh_answers_at_once_and_is_refreshed_later() {
    let (pool, _dir) = site().await;
    session(&pool, "old", &admin_data(&pool).await, 600).await;

    let lock = hold_the_lock(&pool).await;
    let start = Instant::now();
    let answer = users_with_cookie(&pool, "old").await;
    let took = start.elapsed();
    lock.rollback().await.unwrap();

    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert!(took < AT_ONCE, "{took:?}");
    assert!(idle(&pool, "old").await.unwrap() >= 600, "nothing written");
    assert_eq!(users_with_cookie(&pool, "old").await.status, StatusCode::OK);
    assert!(idle(&pool, "old").await.unwrap() < 60, "the next one did");
}

#[tokio::test]
async fn a_session_that_may_not_sign_in_is_refused_at_once_and_deleted_later() {
    let (pool, _dir) = site().await;
    let admin = admin_data(&pool).await;
    session(&pool, "expired", &admin, SESSION_LIFETIME_SECS + 60).await;
    session(&pool, "broken", "not a session", 0).await;
    session(&pool, "nobody", r#"{"user_id":999999}"#, 0).await;

    for token in ["expired", "broken", "nobody"] {
        let before = idle(&pool, token).await;
        let lock = hold_the_lock(&pool).await;
        let start = Instant::now();
        let answer = users_with_cookie(&pool, token).await;
        let took = start.elapsed();
        lock.rollback().await.unwrap();

        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{token}");
        assert!(took < AT_ONCE, "{token}: {took:?}");
        let after = idle(&pool, token).await;
        assert!(after.is_some() && after >= before, "{token} is not renewed");
        let again = users_with_cookie(&pool, token).await;
        assert_eq!(again.status, StatusCode::FORBIDDEN, "{token}");
        assert_eq!(idle(&pool, token).await, None, "{token} is deleted");
    }
}

#[tokio::test]
async fn an_account_a_session_or_a_key_that_ended_is_refused_with_and_without_the_lock() {
    let (pool, _dir) = site().await;
    let admin = admin_data(&pool).await;
    session(&pool, "signed-out", &admin, 600).await;
    session(&pool, "deactivated", &admin, 600).await;
    assert_eq!(users_with_key(&pool).await, StatusCode::OK);
    sql(&pool, "DELETE FROM session WHERE id = 'signed-out'").await;
    sql(&pool, "UPDATE user SET is_active = 0").await;
    sql(&pool, "UPDATE api_key SET last_accessed = NULL").await;

    for locked in [true, false] {
        let lock = match locked {
            true => Some(hold_the_lock(&pool).await),
            false => None,
        };
        let start = Instant::now();
        for token in ["signed-out", "deactivated"] {
            let answer = users_with_cookie(&pool, token).await;
            assert_eq!(answer.status, StatusCode::FORBIDDEN, "{token} {locked}");
        }
        assert_eq!(
            users_with_key(&pool).await,
            StatusCode::FORBIDDEN,
            "{locked}"
        );
        assert!(start.elapsed() < AT_ONCE, "{:?}", start.elapsed());
        free(lock).await;
        assert_eq!(idle(&pool, "signed-out").await, None, "not written back");
        assert!(idle(&pool, "deactivated").await.unwrap() >= 600);
        assert_eq!(key_used(&pool).await, None);
    }

    // The account is active again, so only the missing key refuses.
    sql(&pool, "UPDATE user SET is_active = 1").await;
    assert_eq!(users_with_key(&pool).await, StatusCode::OK);
    sql(&pool, "DELETE FROM api_key").await;
    let lock = hold_the_lock(&pool).await;
    assert_eq!(users_with_key(&pool).await, StatusCode::FORBIDDEN);
    lock.rollback().await.unwrap();
    assert_eq!(users_with_key(&pool).await, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_public_site_page_answers_at_once_and_signs_in_only_a_session_that_is_good() {
    let (pool, _dir) = site().await;
    let admin = admin_data(&pool).await;
    session(&pool, "old", &admin, 600).await;
    session(&pool, "expired", &admin, SESSION_LIFETIME_SECS + 60).await;
    let page = async |token: &str| {
        let cookie = format!("{COOKIE_NAME}={token}");
        send(router(pool.clone()), get_cookie("/s/museum/item", &cookie)).await
    };

    for locked in [true, false] {
        let lock = match locked {
            true => Some(hold_the_lock(&pool).await),
            false => None,
        };
        for (token, signed_in) in [("old", true), ("expired", false), ("none", false)] {
            let start = Instant::now();
            let answer = page(token).await;
            let took = start.elapsed();
            assert_eq!(answer.status, StatusCode::OK, "{token}: {}", answer.body);
            assert!(took < AT_ONCE, "{token}: {took:?}");
            let shown = answer.body.contains("Signed in as");
            assert_eq!(shown, signed_in, "{token} {locked}");
        }
        free(lock).await;
    }
    assert!(idle(&pool, "old").await.unwrap() < 60, "refreshed later");
    assert_eq!(idle(&pool, "expired").await, None, "deleted later");
}

/// A session that is still good must end when its owner says so, so these two do wait.
#[tokio::test]
async fn a_sign_out_and_a_new_sign_in_wait_for_the_lock_and_end_the_session() {
    let (pool, _dir) = site().await;
    let admin = admin_data(&pool).await;
    let hash = omeka_api::password::hash("a-password").unwrap();
    sql(&pool, &format!("UPDATE user SET password_hash = '{hash}'")).await;
    let email: String = sqlx::query_scalar("SELECT email FROM user WHERE role = 'global_admin'")
        .fetch_one(&pool)
        .await
        .unwrap();
    let login = format!(r#"{{"email":"{email}","password":"a-password"}}"#);

    for (path, body) in [("/api/logout", ""), ("/api/login", login.as_str())] {
        session(&pool, "good", &admin, 0).await;
        let lock = hold_the_lock(&pool).await;
        let mut request = json_request("POST", path, body);
        let headers = request.headers_mut();
        headers.insert(COOKIE, format!("{COOKIE_NAME}=good").parse().unwrap());
        headers.insert(ORIGIN, "http://localhost".parse().unwrap());
        let app = router(pool.clone());
        let ending = tokio::spawn(async move { send(app, request).await });
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(!ending.is_finished(), "{path} waits");
        lock.rollback().await.unwrap();

        let answer = ending.await.unwrap();
        assert!(answer.status.is_success(), "{path}: {}", answer.body);
        assert_eq!(idle(&pool, "good").await, None, "{path}");
        let after = users_with_cookie(&pool, "good").await;
        assert_eq!(after.status, StatusCode::FORBIDDEN, "{path}");
    }
}

#[tokio::test]
async fn a_key_answers_at_once_and_its_use_is_recorded_later() {
    let (pool, _dir) = site().await;

    let lock = hold_the_lock(&pool).await;
    let start = Instant::now();
    let status = users_with_key(&pool).await;
    let took = start.elapsed();
    lock.rollback().await.unwrap();

    assert_eq!(status, StatusCode::OK);
    assert!(took < AT_ONCE, "{took:?}");
    assert_eq!(key_used(&pool).await, None);
    assert_eq!(users_with_key(&pool).await, StatusCode::OK);
    assert!(key_used(&pool).await.is_some());
}
