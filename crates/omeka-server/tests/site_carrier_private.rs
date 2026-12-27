//! What a gallery, a timeline and a map store and show of private records. The stored plain
//! rendering is public text, so it holds what a visitor may read, whoever saves the page.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use axum::Router;
use axum::http::StatusCode;
use common::{append_key, get, json_request, router, send, site_pool};
use serde_json::{Value, json};
use sqlx::SqlitePool;

const PAGE: &str = "/s/museum/page/records";

async fn run(pool: &SqlitePool, sql: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(pool)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

/// Three items. 5001 is public: its first title, date, place and file are private, its second ones
/// public. 5002 is private, with a public file. 5003 is public, and its stored main file is the one
/// of 5002. Each private text and file name holds `secret`.
async fn world() -> (Router, SqlitePool) {
    let (pool, _) = site_pool().await;
    run(
        &pool,
        "INSERT INTO property (id, vocabulary_id, local_name, label) \
         SELECT 901, id, 'date', 'Date' FROM vocabulary WHERE prefix = 'dcterms'; \
         INSERT INTO property (id, vocabulary_id, local_name, label) \
         SELECT 902, id, 'spatial', 'Place' FROM vocabulary WHERE prefix = 'dcterms'; \
         INSERT INTO site_setting (id, site_id, value) \
         SELECT 'romeka_location_property', id, '\"dcterms:spatial\"' FROM site \
         WHERE slug = 'museum'; \
         INSERT INTO setting (id, value) VALUES ('media_alt_text_property', '\"dcterms:title\"'); \
         INSERT INTO site_page (id, site_id, slug, title, is_public, created) \
         SELECT 700, id, 'records', 'Records', 1, '2026-01-01 00:00:00' FROM site \
         WHERE slug = 'museum'",
    )
    .await;
    for (id, kind, title, is_public) in [
        (5001, "Item", "secret name", 1),
        (5002, "Item", "secret item", 0),
        (5003, "Item", "Third", 1),
        (6001, "Media", "secret file", 0),
        (6002, "Media", "secret scan", 1),
        (6003, "Media", "secret of a hidden item", 1),
        (6004, "Media", "Fourth", 1),
    ] {
        run(
            &pool,
            &format!(
                "INSERT INTO resource (id, title, is_public, created, resource_type) VALUES \
                 ({id}, '{title}', {is_public}, '2026-01-01 00:00:00', 'Omeka\\Entity\\{kind}')"
            ),
        )
        .await;
    }
    run(
        &pool,
        "INSERT INTO item (id) VALUES (5001), (5002), (5003); \
         INSERT INTO media (id, item_id, ingester, renderer, media_type, storage_id, extension, \
         has_original, has_thumbnails, position) VALUES \
         (6001, 5001, 'upload', 'file', 'image/jpeg', 'secret1', 'jpg', 1, 1, 1), \
         (6002, 5001, 'upload', 'file', 'image/jpeg', 'open2', 'jpg', 1, 1, 2), \
         (6003, 5002, 'upload', 'file', 'image/jpeg', 'secret3', 'jpg', 1, 1, 1), \
         (6004, 5003, 'upload', 'file', 'image/jpeg', 'open4', 'jpg', 1, 1, 1); \
         UPDATE item SET primary_media_id = 6001 WHERE id = 5001; \
         UPDATE item SET primary_media_id = 6003 WHERE id = 5003",
    )
    .await;
    for (resource, property, text, is_public) in [
        (5001, "title", "secret name", 0),
        (5001, "title", "Open name", 1),
        (5001, "date", "1901 secret", 0),
        (5001, "date", "1902", 1),
        (5001, "spatial", "11.5, 11.5", 0),
        (5001, "spatial", "12.5, 12.5", 1),
        (5002, "title", "secret item", 1),
        (5002, "date", "1903", 1),
        (5002, "spatial", "13.5, 13.5", 1),
        (5003, "title", "Third", 1),
        (6002, "title", "secret scan", 0),
        (6002, "title", "Open scan", 1),
        (6004, "title", "Fourth", 1),
    ] {
        run(
            &pool,
            &format!(
                "INSERT INTO value (resource_id, property_id, type, value, is_public) \
                 SELECT {resource}, id, 'literal', '{text}', {is_public} FROM property \
                 WHERE local_name = '{property}'"
            ),
        )
        .await;
    }
    (router(pool.clone()), pool)
}

fn body() -> Value {
    let block = |name: &str, settings: Value| {
        json!({"o:layout": "html", "o:data": {},
               "o:layout_data": {"romeka": {"block": name, "v": 2, "settings": settings}}})
    };
    let items = json!([5001, 5002, 5003, 5999]);
    json!({"o:id": 700, "o:title": "Records", "o:slug": "records", "o:block": [
        block("gallery", json!({"source": "media", "captions": false, "media": [
            {"item": 5001}, {"item": 5001, "media": 6001}, {"item": 5001, "media": 6002},
            {"item": 5002}, {"item": 5002, "media": 6003}, {"item": 5003}, {"item": 5999},
            {"item": 5003, "media": 6999}, {"item": 5001},
        ]})),
        block("timeline", json!({"source": "items", "items": items, "property": "dcterms:date"})),
        block("map", json!({"source": "items", "items": items})),
    ]})
}

#[tokio::test]
async fn an_admin_save_stores_only_what_a_visitor_may_read() {
    let (app, _pool) = world().await;
    let path = append_key("/api/site_pages/700");
    let saved = send(app.clone(), json_request("PUT", &path, &body().to_string())).await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    let picture = |file: &str, alt: &str| {
        format!(
            "<li><a href=\"/files/large/{file}.jpg\" rel=\"noreferrer noopener\">\
             <img src=\"/files/large/{file}.jpg\" alt=\"{alt}\"></a></li>"
        )
    };
    let link = |item: u64, title: &str| {
        format!("<a href=\"/s/museum/item/{item}\" rel=\"noreferrer noopener\">{title}</a>")
    };
    let first = picture("open2", "Open scan");
    let stored = saved.json();
    let html = |block: usize| stored["o:block"][block]["o:data"]["html"].as_str().unwrap();
    assert_eq!(
        html(0),
        format!(
            "<ul>{first}{first}{}{first}</ul>",
            picture("open4", "Fourth")
        )
    );
    assert_eq!(
        html(1),
        format!(
            "<ol><li>1902: {}</li></ol><h3>Undated</h3><ul><li>{}</li></ul>",
            link(5001, "Open name"),
            link(5003, "Third")
        )
    );
    assert_eq!(
        html(2),
        format!("<ul><li>{} 12.5, 12.5</li></ul>", link(5001, "Open name"))
    );
}

#[tokio::test]
async fn a_visitor_sees_no_private_record_in_a_gallery() {
    let (app, _pool) = world().await;
    let path = append_key("/api/site_pages/700");
    let saved = send(app.clone(), json_request("PUT", &path, &body().to_string())).await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    let visitor = send(app.clone(), get(PAGE, false)).await;
    assert_eq!(visitor.status, StatusCode::OK, "{}", visitor.body);
    assert!(visitor.body.contains("open2"), "{}", visitor.body);
    assert!(!visitor.body.contains("secret"), "{}", visitor.body);
}
