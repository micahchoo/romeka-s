//! The most property conditions one request's search may hold: 40 run, 41 are refused with a
//! readable answer, and a stored query runs whatever its length.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use axum::http::StatusCode;
use common::{append_key, get, json_request, router, seeded_pool, send, site_pool};
use omeka_db::ids::SiteId;
use omeka_db::repos::SiteRepo;
use serde_json::{Value, json};

const MESSAGE: &str =
    "A search can have at most 40 property conditions. Remove some and search again.";

/// `count` conditions every resource with a value passes.
fn conditions(count: usize) -> String {
    (0..count)
        .map(|at| format!("property[{at}][property]=&property[{at}][type]=ex"))
        .collect::<Vec<_>>()
        .join("&")
}

/// The same conditions as a stored query keeps them.
fn stored(count: usize) -> Value {
    let row = json!({ "property": "", "type": "ex" });
    json!({ "property": vec![row; count] })
}

#[tokio::test]
async fn a_list_runs_forty_conditions_and_refuses_one_more() {
    let (pool, _) = seeded_pool().await;
    let app = router(pool);
    for path in ["/api/items", "/api/item_sets", "/api/media"] {
        let most = send(
            app.clone(),
            get(&format!("{path}?{}", conditions(40)), false),
        )
        .await;
        assert_eq!(most.status, StatusCode::OK, "{path}: {}", most.body);
        let over = send(
            app.clone(),
            get(&format!("{path}?{}", conditions(41)), false),
        )
        .await;
        assert_eq!(over.status, StatusCode::BAD_REQUEST, "{path}");
        assert_eq!(
            over.json(),
            json!({ "errors": { "error": MESSAGE } }),
            "{path}"
        );
    }
}

#[tokio::test]
async fn the_items_csv_refuses_what_the_items_list_refuses() {
    let (pool, _) = seeded_pool().await;
    let app = router(pool);
    let uri = |count| append_key(&format!("/api/romeka/items.csv?{}", conditions(count)));
    let most = send(app.clone(), common::request("GET", &uri(40))).await;
    assert_eq!(most.status, StatusCode::OK, "{}", most.body);
    let over = send(app, common::request("GET", &uri(41))).await;
    assert_eq!(over.status, StatusCode::BAD_REQUEST);
    assert_eq!(over.json(), json!({ "errors": { "error": MESSAGE } }));
}

#[tokio::test]
async fn rows_the_search_drops_and_the_plain_search_do_not_count() {
    let (pool, _) = seeded_pool().await;
    let app = router(pool);
    // The site's form sends a row with every field and no text; an unknown type is dropped too.
    let dropped: String = (40..90)
        .map(|at| {
            format!(
                "&property[{at}][joiner]=and&property[{at}][property]=1&property[{at}][type]=eq\
                 &property[{at}][text]=&property[x{at}][property]=1&property[x{at}][type]=odd\
                 &property[x{at}][text]=a"
            )
        })
        .collect();
    let uri = format!("/api/items?{}{dropped}&search=a", conditions(40));
    let answer = send(app, get(&uri, false)).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
}

#[tokio::test]
async fn a_visitor_with_too_many_conditions_gets_a_page_that_says_so() {
    let (pool, _) = site_pool().await;
    let app = router(pool);
    for path in [
        "item",
        "item-set",
        "cross-site-search/items",
        "cross-site-search/item-sets",
    ] {
        let most = send(
            app.clone(),
            get(&format!("/s/museum/{path}?{}", conditions(40)), false),
        )
        .await;
        assert_eq!(most.status, StatusCode::OK, "{path}");
        let over = send(
            app.clone(),
            get(&format!("/s/museum/{path}?{}", conditions(41)), false),
        )
        .await;
        assert_eq!(over.status, StatusCode::BAD_REQUEST, "{path}");
        for part in [
            "<h1>This search is too long</h1>",
            "<p>A search can have at most 40 conditions. Go back, remove some and search again.</p>",
            // The site's own frame, so the visitor can go on from here.
            "href=\"/s/museum",
        ] {
            assert!(
                over.body.contains(part),
                "{path} lacks {part}: {}",
                over.body
            );
        }
    }
}

#[tokio::test]
async fn a_page_block_that_stores_more_conditions_still_shows() {
    let (pool, _) = site_pool().await;
    let show = async || {
        let answer = send(router(pool.clone()), get("/s/museum/page/preview", false)).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        assert!(
            answer.body.contains("A picture of a cat"),
            "{}",
            answer.body
        );
    };
    show().await;
    let data = json!({ "resource_type": "items", "heading": "Latest", "query": conditions(41) });
    let done = sqlx::query("UPDATE site_page_block SET data = ? WHERE layout = 'browsePreview'")
        .bind(data.to_string())
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(done.rows_affected(), 1);
    show().await;
}

#[tokio::test]
async fn an_item_is_created_and_joins_a_site_whose_pool_stores_more_conditions() {
    let (pool, seed) = seeded_pool().await;
    let site = SiteId(seed.site);
    let mut row = SiteRepo::new(&pool).get(site).await.unwrap().unwrap();
    row.assign_new_items = true;
    row.item_pool = stored(41);
    SiteRepo::new(&pool).update(&row).await.unwrap();

    let body = json!({
        "dcterms:title": [{ "type": "literal", "property_id": "auto", "@value": "New" }]
    });
    let created = send(
        router(pool.clone()),
        json_request("POST", &append_key("/api/items"), &body.to_string()),
    )
    .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    let joined: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM item_site WHERE item_id = ?")
        .bind(i64::try_from(created.json()["o:id"].as_u64().unwrap()).unwrap())
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(joined, 1);
}
