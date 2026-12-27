//! A site create through the API is one unit: upstream hydrates the site, its
//! welcome page and its membership rows and writes them in one Doctrine flush,
//! so a create either stores all of them or none.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use axum::http::StatusCode;
use common::{append_key, json_request, router, seeded_pool, send};
use sqlx::SqlitePool;

/// Rows in each table a site create writes.
async fn site_rows(pool: &SqlitePool) -> [i64; 6] {
    let mut counts = [0; 6];
    for (count, table) in counts.iter_mut().zip([
        "site",
        "site_page",
        "site_page_block",
        "site_permission",
        "site_item_set",
        "site_setting",
    ]) {
        *count = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
            .fetch_one(pool)
            .await
            .unwrap();
    }
    counts
}

/// `o:site_settings` that is neither an object nor null is refused, and the
/// refusal leaves no site, page, block, permission, item set or setting row.
#[tokio::test]
async fn a_refused_create_leaves_no_site_rows() {
    let (pool, seed) = seeded_pool().await;
    let before = site_rows(&pool).await;
    let body = format!(
        r#"{{"o:slug":"partial","o:title":"Partial","o:theme":"default",
            "o:site_item_set":[{{"o:item_set":{{"o:id":{}}}}}],
            "o:theme_settings":{{"preset":"paper"}},
            "o:site_settings":5}}"#,
        seed.item_set.0
    );
    let answer = send(
        router(pool.clone()),
        json_request("POST", &append_key("/api/sites"), &body),
    )
    .await;
    assert_eq!(
        answer.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        answer.body
    );
    assert!(answer.json()["errors"]["o:site_settings"].is_array());
    assert_eq!(site_rows(&pool).await, before);
}

/// `AbstractEntityAdapter::updateTimestamps` sets `created` and `modified`
/// together on create, so a fresh site reads back with the two equal, and the
/// default navigation that links the welcome page does not count as an edit.
#[tokio::test]
async fn a_new_site_is_modified_when_it_is_created() {
    let (pool, _seed) = seeded_pool().await;
    let body = r#"{"o:slug":"fresh","o:title":"Fresh","o:theme":"default"}"#;
    let answer = send(
        router(pool),
        json_request("POST", &append_key("/api/sites"), body),
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let document = answer.json();
    assert_eq!(document["o:navigation"][0]["type"], "page");
    assert!(document["o:created"]["@value"].is_string());
    assert_eq!(document["o:modified"], document["o:created"]);
}

/// Import undo takes an item set with an old `modified` for one nobody touched. So a site never
/// shows, drops or moves a set whose `modified` stayed.
#[tokio::test]
async fn a_site_changes_its_item_sets_with_their_dates_or_not_at_all() {
    let (pool, seed) = seeded_pool().await;
    let app = router(pool.clone());
    let shown = async || {
        sqlx::query_as::<_, (i64, i64, Option<i64>)>(
            "SELECT site_id, item_set_id, position FROM site_item_set ORDER BY id",
        )
        .fetch_all(&pool)
        .await
        .unwrap()
    };
    let update = |sets: &str| {
        json_request(
            "PATCH",
            &append_key(&format!("/api/sites/{}", seed.site)),
            &format!(r#"{{"o:site_item_set":[{sets}]}}"#),
        )
    };
    let set = format!(r#"{{"o:item_set":{{"o:id":{}}}}}"#, seed.item_set.0);
    let answer = send(app.clone(), update("")).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(shown().await, []);

    sqlx::query(
        "CREATE TRIGGER refuse BEFORE UPDATE OF modified ON resource
         BEGIN SELECT RAISE(ABORT, 'refused'); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    let create = format!(
        r#"{{"o:slug":"dated","o:title":"Dated","o:theme":"default","o:site_item_set":[{set}]}}"#
    );
    let answer = send(
        app.clone(),
        json_request("POST", &append_key("/api/sites"), &create),
    )
    .await;
    assert_eq!(answer.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(shown().await, [], "a new site");
    let answer = send(app.clone(), update(&set)).await;
    assert_eq!(answer.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(shown().await, [], "a set that joins");

    sqlx::query("DROP TRIGGER refuse")
        .execute(&pool)
        .await
        .unwrap();
    let old = "UPDATE resource SET modified = '2001-01-01 00:00:00'";
    sqlx::query(old).execute(&pool).await.unwrap();
    let dated = async || {
        sqlx::query_scalar::<_, bool>("SELECT modified > '2001-01-02' FROM resource WHERE id = ?")
            .bind(i64::try_from(seed.item_set.0).unwrap())
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let answer = send(app.clone(), update(&set)).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert!(dated().await, "it joined");
    sqlx::query(old).execute(&pool).await.unwrap();
    send(app.clone(), update(&set)).await;
    assert!(!dated().await, "it stayed where it was");
    send(app.clone(), update("")).await;
    assert!(dated().await, "it left");
}
