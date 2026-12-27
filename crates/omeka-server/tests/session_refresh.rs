//! A signed-in request beside another writer: reads do not wait for the write lock, and a request
//! in flight during sign-out does not restore the session.
//!
//! An account edit writes only what it changed, so a password, a role or an activation that another
//! writer sets during the edit stays. An email taken or an account deleted during it is the answer.
//!
//! Every case needs two connections, so SQLite runs on a file here. `ROMEKA_MYSQL_URL` runs the same
//! bodies on MySQL (`common/engine.rs`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::time::Duration;

use axum::http::StatusCode;
use axum::http::header::{COOKIE, ORIGIN};
use omeka_api::session::{COOKIE_NAME, SessionStore, unix_now};
use omeka_db::repos::{ApiKeyRepo, SessionRepo, UserRepo};
use omeka_db::rows::NewUser;
use omeka_db::{DbPool, with_db};

use common::{KEY_IDENTITY, engine, get, get_cookie, router, send};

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
async fn a_session_revoked_during_a_request_stays_revoked() {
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
        // MySQL waits for the row. SQLite cannot see whose lock it is and skips the refresh, so
        // the request comes before the sign-out, as one on a fresher row does.
        if engine::is_mysql() {
            assert!(!request.is_finished(), "the refresh waits for the row");
            logout.commit().await.unwrap();
            assert_eq!(request.await.unwrap(), StatusCode::UNAUTHORIZED);
        } else {
            assert_eq!(request.await.unwrap(), StatusCode::OK);
            logout.commit().await.unwrap();
        }

        assert!(
            SessionRepo::new(db).get(&token).await.unwrap().is_none(),
            "the revoked row is still gone"
        );
        let cookie = format!("{COOKIE_NAME}={token}");
        let after = send(router(pool.clone()), get_cookie("/api/me", &cookie)).await;
        assert_eq!(after.status, StatusCode::UNAUTHORIZED);
    });
}

#[tokio::test]
async fn a_key_records_its_use_once_a_minute_and_is_checked_each_time() {
    let (pool, _dir) = shared_pool().await;
    common::seed(&pool).await;
    let users = async || {
        send(router(pool.clone()), get("/api/users", true))
            .await
            .status
    };
    let used = async || {
        with_db!(&pool, |db| ApiKeyRepo::new(db).get(KEY_IDENTITY).await)
            .unwrap()
            .unwrap()
            .last_accessed
    };
    assert_eq!(users().await, StatusCode::OK);
    assert!(used().await.is_some(), "the first use is recorded");

    // Under a minute ago stays; over a minute ago, and ahead of the clock, are written over.
    let now = chrono::DateTime::from_timestamp(unix_now(), 0)
        .unwrap()
        .naive_utc();
    for (ago, stays) in [(20, true), (90, false), (-3600, false)] {
        let stored = Some(now - chrono::TimeDelta::seconds(ago));
        with_db!(&pool, |db| ApiKeyRepo::new(db)
            .touch(KEY_IDENTITY, None, stored)
            .await)
        .unwrap();
        assert_eq!(users().await, StatusCode::OK);
        assert_eq!(used().await == stored, stays, "{ago} s ago");
    }

    with_db!(&pool, |db| ApiKeyRepo::new(db).delete(KEY_IDENTITY).await).unwrap();
    assert_eq!(users().await, StatusCode::FORBIDDEN);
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

/// What the account form sends when only the name was edited: every field, as it was on opening.
const NEW_NAME: &str = r#"{"o:name":"A New Name","o:email":"editor@example.org",
    "o:role":"editor","o:is_active":true}"#;

/// Run `other`, a statement with one value, while the signed-in person saves `body` on their own
/// account: the save has read the account, and `other` commits before the save can write.
async fn save_own_account_during(
    pool: &DbPool,
    body: &str,
    other: &str,
    value: &str,
) -> common::Answer {
    let token = session_idle_for(pool, 0).await;
    let app = router(pool.clone());
    with_db!(pool, |db| {
        let id: i64 = sqlx::query_scalar("SELECT id FROM user")
            .fetch_one(db)
            .await
            .unwrap();
        let mut writer = db.begin().await.unwrap();
        sqlx::query(sqlx::AssertSqlSafe(other))
            .bind(value)
            .execute(&mut *writer)
            .await
            .unwrap();
        let mut request = common::json_request("PUT", &format!("/api/users/{id}"), body);
        let headers = request.headers_mut();
        headers.insert(COOKIE, format!("{COOKIE_NAME}={token}").parse().unwrap());
        headers.insert(ORIGIN, "http://localhost".parse().unwrap());
        let save = tokio::spawn(async move { send(app, request).await });
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!save.is_finished(), "the save waits to write the account");
        writer.commit().await.unwrap();
        save.await.unwrap()
    })
}

#[tokio::test]
async fn a_saved_name_keeps_the_password_set_while_it_was_saving() {
    let (pool, _dir) = shared_pool().await;
    let hash = omeka_api::password::hash("new-password").unwrap();
    let other = "UPDATE user SET password_hash = ?";
    let saved = save_own_account_during(&pool, NEW_NAME, other, &hash).await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(saved.json()["o:name"], "A New Name");

    let body = r#"{"email":"editor@example.org","password":"new-password"}"#;
    let login = send(
        router(pool.clone()),
        common::json_request("POST", "/api/login", body),
    )
    .await;
    assert_eq!(login.status, StatusCode::OK, "{}", login.body);
}

#[tokio::test]
async fn a_saved_name_keeps_the_role_and_activation_set_while_it_was_saving() {
    let (pool, _dir) = shared_pool().await;
    let other = "UPDATE user SET is_active = 0, role = ?";
    let saved = save_own_account_during(&pool, NEW_NAME, other, "researcher").await;

    let stored = with_db!(&pool, |db| UserRepo::new(db)
        .get_by_email("editor@example.org")
        .await)
    .unwrap()
    .unwrap();
    // One comparison, so a failure shows every column that was put back.
    assert_eq!(
        (stored.name.as_str(), stored.role.as_str(), stored.is_active),
        ("A New Name", "researcher", false)
    );
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(saved.json()["o:role"], "researcher");
    assert_eq!(saved.json()["o:is_active"], false);
}

#[tokio::test]
async fn an_email_another_account_took_during_the_save_is_the_duplicate_error() {
    let (pool, _dir) = shared_pool().await;
    let body = r#"{"o:name":"A Person","o:email":"taken@example.org"}"#;
    let other = "INSERT INTO user (email, name, created, role, is_active)
                 VALUES (?, 'Another Person', '2026-01-01 00:00:00', 'editor', 1)";
    let saved = save_own_account_during(&pool, body, other, "taken@example.org").await;
    assert_eq!(
        saved.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        saved.body
    );
    assert_eq!(
        saved.json()["errors"]["o:email"][0],
        "The email taken@example.org is already taken."
    );
}

#[tokio::test]
async fn a_save_of_an_account_deleted_during_it_answers_not_found() {
    let (pool, _dir) = shared_pool().await;
    let body = r#"{"o:name":"A New Name","o:email":"editor@example.org",
        "o:user_settings":{"locale":"es"}}"#;
    let other = "DELETE FROM user WHERE email = ?";
    let saved = save_own_account_during(&pool, body, other, "editor@example.org").await;
    assert_eq!(saved.status, StatusCode::NOT_FOUND, "{}", saved.body);
}
