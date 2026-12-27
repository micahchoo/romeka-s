//! A list made in groups of rows is the list made at once.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use omeka_db::DbPool;
use serde_json::Value;
use sqlx::SqlitePool;

use super::response::ApiResponse;
use super::{Api, Params, resources};
use crate::auth::Actor;
use crate::jsonld::BaseUrl;

/// More rows than any list here has.
const ONE_GROUP: usize = 100;

/// Seven public items, 11 to 17, and one private. Each has a title, a file, and a link to the next.
async fn shelf() -> SqlitePool {
    let pool = omeka_db::open_memory().await.unwrap();
    omeka_db::migrate(&pool).await.unwrap();
    for id in 11..=18 {
        let (media, next, public) = (id + 100, id + 1, i32::from(id < 18));
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "INSERT INTO resource (id, title, is_public, created, resource_type) VALUES \
             ({id}, 'Plate {id}', {public}, '2026-01-01 00:00:00', 'Omeka\\Entity\\Item'), \
             ({media}, 'Scan {id}', 1, '2026-01-01 00:00:00', 'Omeka\\Entity\\Media'); \
             INSERT INTO item (id) VALUES ({id}); \
             INSERT INTO media (id, item_id, ingester, renderer, has_original, has_thumbnails) \
             VALUES ({media}, {id}, 'upload', 'file', 0, 0)"
        )))
        .execute(&pool)
        .await
        .unwrap();
        if id < 18 {
            continue;
        }
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
            "INSERT INTO vocabulary (id, namespace_uri, prefix, label) \
             VALUES (1, 'http://purl.org/dc/terms/', 'dcterms', 'Dublin Core'); \
             INSERT INTO property (id, vocabulary_id, local_name, label) \
             VALUES (1, 1, 'title', 'Title'), (2, 1, 'relation', 'Relation'); \
             INSERT INTO value (resource_id, property_id, type, value, is_public) \
             SELECT id, 1, 'literal', title, 1 FROM resource; \
             INSERT INTO value (resource_id, property_id, type, value_resource_id, is_public) \
             SELECT id, 2, 'resource', id + 1, 1 FROM item WHERE id < {next} - 1"
        )))
        .execute(&pool)
        .await
        .unwrap();
    }
    pool
}

async fn listed(api: &Api<'_>, kind: &str, query: &str, group: usize) -> ApiResponse {
    let params = Params::parse(query);
    match kind {
        "items" => resources::items_listed(api, &params, group).await,
        _ => resources::media_listed(api, &params, group).await,
    }
    .unwrap()
}

fn ids(body: &str) -> Vec<u64> {
    let documents: Vec<Value> = serde_json::from_str(body).unwrap();
    let id = |document: &Value| document["o:id"].as_u64().unwrap();
    documents.iter().map(id).collect()
}

#[tokio::test]
async fn a_list_longer_than_a_group_is_the_list_made_at_once() {
    let db = DbPool::from(shelf().await);
    let base = BaseUrl::parse("http://localhost").unwrap();
    let api = Api::load(&db, base, Actor::anonymous()).await.unwrap();
    for kind in ["items", "media"] {
        for (query, length) in [
            ("", 7),
            ("sort_by=title&sort_order=desc", 7),
            ("per_page=5", 5),
            ("per_page=5&page=2", 2),
            ("page=", 7),
            ("page=&limit=4&offset=1", 4),
            ("id=999", 0),
        ] {
            let whole = listed(&api, kind, query, ONE_GROUP).await;
            assert_eq!(ids(&whole.body).len(), length, "{kind} {query}");
            // 7 rows end a group of 7, and one row is left over from groups of 2 and 3.
            for group in [1, 2, 3, 7] {
                let grouped = listed(&api, kind, query, group).await;
                assert_eq!(
                    grouped.body, whole.body,
                    "{kind} {query}, groups of {group}"
                );
                assert_eq!(grouped.headers, whole.headers, "{kind} {query}");
            }
        }
    }
    let last_first = listed(&api, "items", "sort_order=desc", 2).await;
    assert_eq!(ids(&last_first.body), [17, 16, 15, 14, 13, 12, 11]);
    assert_eq!(last_first.headers["Omeka-S-Total-Results"], "7");
    let empty = listed(&api, "items", "id=999", 2).await;
    assert_eq!(empty.body, "[]");
}

/// The rows are read once, before the first group. A record deleted after that is still listed, with
/// what the database still says about it, and no other record moves or is missed.
#[tokio::test]
async fn a_record_deleted_between_two_groups_moves_no_other() {
    let pool = shelf().await;
    let db = DbPool::from(pool.clone());
    let base = BaseUrl::parse("http://localhost").unwrap();
    let api = Api::load(&db, base, Actor::anonymous()).await.unwrap();
    let (_, rows) = resources::item_page(&api, &Params::parse(""))
        .await
        .unwrap();
    let mut read = Vec::new();
    for (number, group) in rows.chunks(3).enumerate() {
        read.extend(ids(&resources::items_body(&api, group).await.unwrap()));
        if number == 0 {
            // One of the group that was made, one of the next.
            sqlx::raw_sql(
                "DELETE FROM value WHERE resource_id IN (12, 15, 112, 115); \
                 DELETE FROM resource WHERE id IN (112, 115); \
                 DELETE FROM resource WHERE id IN (12, 15)",
            )
            .execute(&pool)
            .await
            .unwrap();
        }
    }
    assert_eq!(read, [11, 12, 13, 14, 15, 16, 17]);
}
