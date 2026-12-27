//! An update of an item type is stored whole, and keeps what another write stored since it read the
//! item type. SQLite, or MySQL and MariaDB with `ROMEKA_MYSQL_URL` (`common/engine.rs`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::time::Duration;

use axum::Router;
use common::{append_key, engine, get, json_request, router, send};
use omeka_db::DbPool;
use serde_json::{Value, json};

/// Long enough for an update to reach the lock.
const READ: Duration = Duration::from_millis(700);
/// A property that no item type lists.
const NOT_LISTED: i64 = 900_001;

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

    async fn run(&self, sql: &str) {
        let sql = sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_string()));
        match &self.pool {
            DbPool::Sqlite(pool) => drop(sql.execute(pool).await.unwrap()),
            DbPool::MySql(pool) => drop(sql.execute(pool).await.unwrap()),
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

fn item_type(seed: &common::Seed) -> String {
    format!("/api/resource_templates/{}", seed.template.0)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_keeps_what_another_write_stored_in_the_other_members() {
    let world = World::new(item_type).await;
    let (id, class) = (world.seed.template.0, world.seed.class.0);
    let sql = |class: &str| {
        format!("UPDATE resource_template SET resource_class_id = {class} WHERE id = {id}")
    };
    world
        .patch_beside(&json!({ "o:label": "First" }), &sql("NULL"))
        .await;
    let read = world.read().await;
    assert_eq!(
        (&read["o:label"], &read["o:resource_class"]),
        (&json!("First"), &Value::Null)
    );

    world
        .patch_beside(&json!({ "o:label": "Second" }), &sql(&class.to_string()))
        .await;
    let read = world.read().await;
    assert_eq!(read["o:label"], "Second");
    assert_eq!(read["o:resource_class"]["o:id"], class);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_write_that_the_database_refuses_stores_no_part() {
    let world = World::new(item_type).await;
    world
        .run(&format!(
            "INSERT INTO property (id, vocabulary_id, local_name, label)
             VALUES ({NOT_LISTED}, {}, 'other', 'Other')",
            world.seed.vocabulary.0
        ))
        .await;
    let before = world.read().await;
    let list = || get("/api/resource_templates", true);
    let all = send(world.app.clone(), list()).await.json();
    // The database refuses each new row of a list of properties.
    let refuse = "CREATE TRIGGER refuse BEFORE INSERT ON resource_template_property";
    let refuse = if engine::is_mysql() {
        format!("{refuse} FOR EACH ROW SIGNAL SQLSTATE '45000'")
    } else {
        format!("{refuse} BEGIN SELECT RAISE(ABORT, 'refused'); END")
    };
    world.run(&refuse).await;
    let body = json!({
        "o:label": "Mine",
        "o:resource_template_property": [{ "o:property": { "o:id": NOT_LISTED } }],
    });

    assert_eq!(world.patch(&body).await.status, 500);
    assert_eq!(world.read().await, before);

    let uri = append_key("/api/resource_templates");
    let post = json_request("POST", &uri, &body.to_string());
    assert_eq!(send(world.app.clone(), post).await.status, 500);
    assert_eq!(send(world.app.clone(), list()).await.json(), all);
}
