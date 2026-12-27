//! An update of a site is stored whole, and keeps what another write stored since it read the site.
//! SQLite, or MySQL and MariaDB with `ROMEKA_MYSQL_URL` (`common/engine.rs`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::time::Duration;

use axum::Router;
use common::{append_key, engine, get, json_request, router, send};
use omeka_db::DbPool;
use serde_json::{Value, json};

/// Long enough for an update to reach the lock.
const READ: Duration = Duration::from_millis(700);

struct World {
    pool: DbPool,
    app: Router,
    path: String,
    seed: common::Seed,
    _dir: tempfile::TempDir,
}

impl World {
    async fn new(path: impl FnOnce(&common::Seed) -> String) -> Self {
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
        Self {
            app: router(pool.clone()),
            pool,
            path: path(&seed),
            seed,
            _dir: dir,
        }
    }

    async fn read(&self) -> Value {
        let answer = send(self.app.clone(), get(&self.path, true)).await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        answer.json()
    }

    async fn patch(&self, body: &Value) -> common::Answer {
        let uri = append_key(&self.path);
        send(
            self.app.clone(),
            json_request("PATCH", &uri, &body.to_string()),
        )
        .await
    }

    /// Send `body` while somebody else stores `write`.
    async fn patch_beside(&self, body: &Value, write: &str) {
        // The key stores its time at its first use, and not again within the minute.
        self.read().await;
        let write = sqlx::AssertSqlSafe(write.to_string());
        let answer = match &self.pool {
            DbPool::Sqlite(pool) => {
                let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
                sqlx::query(write).execute(&mut *tx).await.unwrap();
                let commit = async {
                    tokio::time::sleep(READ).await;
                    tx.commit().await.unwrap();
                };
                tokio::join!(self.patch(body), commit).0
            }
            DbPool::MySql(pool) => {
                let mut tx = pool.begin().await.unwrap();
                sqlx::query(write).execute(&mut *tx).await.unwrap();
                let commit = async {
                    tokio::time::sleep(READ).await;
                    tx.commit().await.unwrap();
                };
                tokio::join!(self.patch(body), commit).0
            }
        };
        assert_eq!(answer.status, 200, "{}", answer.body);
    }
}

fn site(seed: &common::Seed) -> String {
    format!("/api/sites/{}", seed.site)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_keeps_what_another_write_stored_in_the_other_members() {
    let world = World::new(site).await;
    let id = world.seed.site;
    world
        .patch_beside(
            &json!({ "o:title": "Mine", "o:site_settings": { "show_breadcrumbs": true } }),
            &format!("UPDATE site SET summary = 'Theirs', is_public = 0 WHERE id = {id}"),
        )
        .await;
    let site = world.read().await;
    assert_eq!(site["o:title"], "Mine");
    assert_eq!(site["o:site_settings"]["show_breadcrumbs"], true);
    assert_eq!(site["o:summary"], "Theirs");
    assert_eq!(site["o:is_public"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_update_keeps_what_another_write_stored_in_the_other_members() {
    let mut world = World::new(site).await;
    let made = send(
        world.app.clone(),
        json_request(
            "POST",
            &append_key("/api/site_pages"),
            &json!({
                "o:site": { "o:id": world.seed.site },
                "o:title": "First",
                "o:slug": "first",
                "o:is_public": true,
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(made.status, 200, "{}", made.body);
    let id = made.json()["o:id"].as_u64().unwrap();
    world.path = format!("/api/site_pages/{id}");
    world
        .patch_beside(
            &json!({ "o:title": "Mine" }),
            &format!("UPDATE site_page SET is_public = 0 WHERE id = {id}"),
        )
        .await;
    let page = world.read().await;
    assert_eq!(page["o:title"], "Mine");
    assert_eq!(page["o:is_public"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_update_stores_no_part() {
    let world = World::new(site).await;
    let before = world.read().await;
    for (member, refused) in [
        ("o:slug", json!("not a slug!")),
        ("o:site_item_set", json!(["no object"])),
        ("o:site_settings", json!(["no object"])),
    ] {
        let mut body = json!({
            "o:title": "Mine",
            "o:site_permission": [],
            "o:site_item_set": [],
            "o:page": [],
        });
        body[member] = refused;
        let answer = world.patch(&body).await;
        assert_eq!(answer.status, 422, "{member}: {}", answer.body);
        assert_eq!(world.read().await, before, "{member}");
    }
}
