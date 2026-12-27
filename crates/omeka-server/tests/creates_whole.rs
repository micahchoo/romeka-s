//! A create whose values cannot be stored leaves no record behind. Another write deletes the item
//! that the new record links to, after the create checked the link and before it stores it. SQLite,
//! or MySQL and MariaDB with `ROMEKA_MYSQL_URL` (`common/engine.rs`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::time::Duration;

use common::{append_key, engine, get, json_request, router_with_store, send};
use omeka_db::DbPool;
use omeka_media::store::FileStore;
use serde_json::{Value, json};

/// Long enough for a create to check its body and reach the lock.
const CHECKED: Duration = Duration::from_millis(700);

#[tokio::test(flavor = "multi_thread")]
async fn a_create_that_cannot_store_its_values_leaves_no_record() {
    let dir = tempfile::tempdir().unwrap();
    let pool: DbPool = if engine::is_mysql() {
        engine::pool().await
    } else {
        let file = dir.path().join("romeka.db");
        let pool = omeka_db::open_file(file).await.unwrap();
        omeka_db::migrate(&pool).await.unwrap();
        pool.into()
    };
    let seed = common::seed(&pool).await;
    let app = router_with_store(pool.clone(), FileStore::new(dir.path(), "/files"));
    let of_item =
        json!({ "o:ingester": "html", "html": "text", "o:item": { "o:id": seed.item.0 } });
    for (kind, mut body) in [("item_sets", json!({})), ("media", of_item)] {
        let path = append_key(&format!("/api/{kind}"));
        let ids = async || -> Vec<Value> {
            let list = send(app.clone(), get(&path, false)).await.json();
            let list = list.as_array().unwrap();
            list.iter().map(|record| record["o:id"].clone()).collect()
        };
        let before = ids().await;
        let post = json_request("POST", &append_key("/api/items"), "{}");
        let linked = send(app.clone(), post).await.json()["o:id"].clone();

        let delete = format!("DELETE FROM resource WHERE id = {linked}");
        body["dcterms:title"] = json!([
            { "type": "literal", "property_id": "auto", "@value": "New" },
            { "type": "resource:item", "property_id": "auto", "value_resource_id": linked },
        ]);
        let post = json_request("POST", &path, &body.to_string());
        let create = send(app.clone(), post);
        let answer = match &pool {
            DbPool::Sqlite(pool) => {
                let mut other = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
                sqlx::query(sqlx::AssertSqlSafe(delete))
                    .execute(&mut *other)
                    .await
                    .unwrap();
                let create = tokio::spawn(create);
                tokio::time::sleep(CHECKED).await;
                other.commit().await.unwrap();
                create.await.unwrap()
            }
            DbPool::MySql(pool) => {
                let mut other = pool.begin().await.unwrap();
                sqlx::query(sqlx::AssertSqlSafe(delete))
                    .execute(&mut *other)
                    .await
                    .unwrap();
                let create = tokio::spawn(create);
                tokio::time::sleep(CHECKED).await;
                other.commit().await.unwrap();
                create.await.unwrap()
            }
        };
        assert_eq!(answer.status, 500, "{kind}: {}", answer.body);
        assert_eq!(ids().await, before, "{kind}: {}", answer.body);
    }
}
