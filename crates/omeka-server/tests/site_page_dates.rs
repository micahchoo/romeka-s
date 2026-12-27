//! The dates a page prints: `pageDateTime` shows when the page was made and
//! changed on the clock of the `time_zone` setting, and the API keeps UTC.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use axum::http::StatusCode;
use common::{append_key, get, json_request, router, send, site_pool};
use omeka_db::repos::SettingRepo;
use serde_json::json;
use sqlx::SqlitePool;

/// A page made at 20:15 UTC, which is the next day in India.
async fn page(pool: &SqlitePool) {
    sqlx::raw_sql(
        "INSERT INTO site_page (id, site_id, slug, title, is_public, created, modified) \
         SELECT 700, id, 'dated', 'Dated', 1, '2026-10-16 20:15:00', '2026-01-31 23:00:00' \
         FROM site WHERE slug = 'museum'; \
         INSERT INTO site_page_block (id, page_id, layout, data, position) \
         VALUES (701, 700, 'pageDateTime', '{\"date_format\":\"medium\",\"time_format\":\"short\"}', 1)",
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn printed(pool: &SqlitePool) -> String {
    let answer = send(router(pool.clone()), get("/s/museum/page/dated", false)).await;
    assert_eq!(answer.status, StatusCode::OK);
    answer.body
}

async fn set_zone(pool: &SqlitePool, zone: &str) {
    SettingRepo::new(pool)
        .set("time_zone", &json!(zone))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_page_prints_its_dates_in_the_set_time_zone() {
    let (pool, _) = site_pool().await;
    page(&pool).await;
    let utc = printed(&pool).await;
    assert!(
        utc.contains("Oct 16, 2026") && utc.contains("8:15pm"),
        "{utc}"
    );

    set_zone(&pool, "Asia/Kolkata").await;
    let india = printed(&pool).await;
    assert!(
        india.contains("Oct 17, 2026") && india.contains("1:45am"),
        "{india}"
    );
    assert!(
        india.contains("Feb 1, 2026") && india.contains("4:30am"),
        "{india}"
    );

    let api = send(router(pool.clone()), get("/api/site_pages/700", false)).await;
    assert!(
        api.body.contains("2026-10-16T20:15:00+00:00"),
        "{}",
        api.body
    );
}

#[tokio::test]
async fn the_editor_preview_prints_the_same_clock() {
    let (pool, _) = site_pool().await;
    page(&pool).await;
    set_zone(&pool, "Asia/Kolkata").await;
    let body = json!({
        "o:id": 700,
        "o:title": "Dated",
        "o:slug": "dated",
        "o:block": [{
            "o:layout": "pageDateTime",
            "o:data": { "date_format": "medium", "time_format": "short" },
        }],
    });
    let preview = send(
        router(pool.clone()),
        json_request("POST", &append_key("/s/museum/preview"), &body.to_string()),
    )
    .await;
    assert_eq!(preview.status, StatusCode::OK, "{}", preview.body);
    assert!(preview.body.contains("1:45am"), "{}", preview.body);
}

#[tokio::test]
async fn a_zone_the_list_lacks_prints_utc() {
    let (pool, _) = site_pool().await;
    page(&pool).await;
    set_zone(&pool, "Mars/Olympus").await;
    assert!(printed(&pool).await.contains("8:15pm"));
}
