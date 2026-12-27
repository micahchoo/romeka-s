//! `POST /api/password` and the sessions it ends: the person's other ones, and no session when the
//! change is refused.
//!
//! `ROMEKA_MYSQL_URL` runs the same bodies on MySQL (`common/engine.rs`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use axum::Router;
use axum::http::StatusCode;
use axum::http::header::{COOKIE, ORIGIN};
use chrono::{Duration, Utc};
use omeka_api::login;
use omeka_db::ids::UserId;
use omeka_db::repos::{PasswordCreationRepo, UserRepo};
use omeka_db::rows::{NewPasswordCreation, NewUser};
use omeka_db::{DbPool, with_db};

use common::{get, get_cookie, json_request, login_cookie, router, seeded_engine_pool, send};

const PASSWORD: &str = "old-password";

/// An active account that signs in with [`PASSWORD`].
async fn person(pool: &DbPool, email: &str) -> UserId {
    let new = NewUser {
        email: email.to_string(),
        name: "A Person".to_string(),
        password_hash: Some(omeka_api::password::hash(PASSWORD).unwrap()),
        role: "editor".to_string(),
        is_active: true,
        created: None,
    };
    with_db!(pool, |db| UserRepo::new(db).create(&new).await)
        .unwrap()
        .id
}

/// A one-time key for `user`, as the reset mail and the admin's password link carry.
async fn key_for(pool: &DbPool, user: UserId) -> String {
    let user = with_db!(pool, |db| UserRepo::new(db).get(user).await)
        .unwrap()
        .unwrap();
    login::issue_key(pool, &user, false).await.unwrap().key
}

/// Spend `key` in the browser that holds `cookie`.
async fn change(app: &Router, key: &str, password: &str, cookie: Option<&str>) -> StatusCode {
    let body = format!(r#"{{"key":"{key}","password":"{password}"}}"#);
    let mut request = json_request("POST", "/api/password", &body);
    if let Some(cookie) = cookie {
        let headers = request.headers_mut();
        headers.insert(COOKIE, cookie.parse().unwrap());
        headers.insert(ORIGIN, "http://localhost".parse().unwrap());
    }
    send(app.clone(), request).await.status
}

/// The status `/api/me` answers each browser.
async fn me(app: &Router, cookies: &[&str]) -> Vec<u16> {
    let mut statuses = Vec::new();
    for cookie in cookies {
        let answer = send(app.clone(), get_cookie("/api/me", cookie)).await;
        statuses.push(answer.status.as_u16());
    }
    statuses
}

#[tokio::test]
async fn a_new_password_ends_the_persons_other_sessions_and_keeps_the_rest() {
    let (pool, _seed) = seeded_engine_pool().await;
    let editor = person(&pool, "editor@example.org").await;
    person(&pool, "other@example.org").await;
    let app = router(pool.clone());
    let here = login_cookie(app.clone(), "editor@example.org", PASSWORD).await;
    let there = login_cookie(app.clone(), "editor@example.org", PASSWORD).await;
    let other = login_cookie(app.clone(), "other@example.org", PASSWORD).await;

    let key = key_for(&pool, editor).await;
    let done = change(&app, &key, "new-password", Some(&here)).await;
    assert_eq!(done, StatusCode::OK);
    assert_eq!(me(&app, &[&here, &there, &other]).await, [200, 401, 200]);

    // Another person's browser spends the link: their session stays, and the owner's all end.
    let key = key_for(&pool, editor).await;
    let done = change(&app, &key, "third-password", Some(&other)).await;
    assert_eq!(done, StatusCode::OK);
    assert_eq!(me(&app, &[&here, &other]).await, [401, 200]);

    // So does a browser that is not signed in.
    let here = login_cookie(app.clone(), "editor@example.org", "third-password").await;
    let key = key_for(&pool, editor).await;
    let done = change(&app, &key, "fourth-password", None).await;
    assert_eq!(done, StatusCode::OK);
    assert_eq!(me(&app, &[&here, &other]).await, [401, 200]);
}

#[tokio::test]
async fn a_refused_change_ends_no_session() {
    let (pool, _seed) = seeded_engine_pool().await;
    let editor = person(&pool, "editor@example.org").await;
    let app = router(pool.clone());
    let here = login_cookie(app.clone(), "editor@example.org", PASSWORD).await;
    let there = login_cookie(app.clone(), "editor@example.org", PASSWORD).await;

    let key = key_for(&pool, editor).await;
    let short = change(&app, &key, "short", Some(&here)).await;
    assert_eq!(short, StatusCode::UNPROCESSABLE_ENTITY);
    let unknown = change(&app, "no-such-key", "new-password", Some(&here)).await;
    assert_eq!(unknown, StatusCode::NOT_FOUND);
    assert_eq!(me(&app, &[&here, &there]).await, [200, 200]);

    let expired = NewPasswordCreation {
        id: "expired-key".to_string(),
        user_id: editor,
        created: Some(Utc::now().naive_utc() - Duration::days(login::KEY_LIFETIME_DAYS + 1)),
        activate: false,
    };
    with_db!(&pool, |db| {
        let keys = PasswordCreationRepo::new(db);
        keys.delete(&key).await.unwrap();
        keys.create(&expired).await.unwrap();
    });
    let late = change(&app, "expired-key", "new-password", Some(&here)).await;
    assert_eq!(late, StatusCode::NOT_FOUND);
    // An expired key deactivates its account, as upstream does, so the rows show what stayed.
    let rows: i64 = with_db!(&pool, |db| {
        sqlx::query_scalar("SELECT COUNT(*) FROM session")
            .fetch_one(db)
            .await
    })
    .unwrap();
    assert_eq!(rows, 2);
}

#[tokio::test]
async fn an_api_key_outlives_its_owners_password() {
    let (pool, seed) = seeded_engine_pool().await;
    let app = router(pool.clone());
    let key = key_for(&pool, seed.user).await;
    let done = change(&app, &key, "new-password", None).await;
    assert_eq!(done, StatusCode::OK);
    let keyed = send(app, get("/api/users", true)).await;
    assert_eq!(keyed.status, StatusCode::OK, "{}", keyed.body);
}
