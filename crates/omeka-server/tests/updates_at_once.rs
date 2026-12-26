//! A record that changes between the read of an update and its write. The update is decided again
//! over what is stored then: what its caller is not shown stays as the other write left it, and what
//! the caller sent wins.
//!
//! Each test holds the lock of the write, lets an update read the record and wait, changes the
//! record and lets go. SQLite, or MySQL and MariaDB with `ROMEKA_MYSQL_URL` (`common/engine.rs`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::time::Duration;

use axum::Router;
use common::{engine, get, json_request, router, send};
use omeka_db::repos::{ApiKeyRepo, UserRepo};
use omeka_db::rows::{NewApiKey, NewUser};
use omeka_db::{DbPool, with_db};
use serde_json::{Value, json};
use sqlx::{MySql, Sqlite, Transaction};

/// Long enough for an update to read its record and reach the lock.
const READ: Duration = Duration::from_millis(700);
const KEY: &str = "key_identity=authoraaaaaaaaaaaaaaaaaaaaaaaaaa&key_credential=author-credential";
/// The note the other write stores.
const NEW_NOTE: i64 = 900_001;

/// A write transaction of somebody else.
enum Held {
    Sqlite(Transaction<'static, Sqlite>),
    MySql(Transaction<'static, MySql>),
}

impl Held {
    async fn run(&mut self, sql: &str) {
        match self {
            Self::Sqlite(tx) => drop(sqlx::query(sql).execute(&mut **tx).await.unwrap()),
            Self::MySql(tx) => drop(sqlx::query(sql).execute(&mut **tx).await.unwrap()),
        }
    }

    async fn commit(self) {
        match self {
            Self::Sqlite(tx) => tx.commit().await.unwrap(),
            Self::MySql(tx) => tx.commit().await.unwrap(),
        }
    }
}

struct World {
    pool: DbPool,
    app: Router,
    record: i64,
    path: String,
    relation: i64,
    class: i64,
    /// A private item of another person.
    closed: i64,
    _dir: tempfile::TempDir,
}

impl World {
    /// A record of the author's, of a `kind` as the API names it. It links to an item the author may
    /// not open, with a note.
    async fn new(kind: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let pool = if engine::is_mysql() {
            engine::pool().await
        } else {
            let pool = omeka_db::open_file(dir.path().join("romeka.db"))
                .await
                .unwrap();
            omeka_db::migrate(&pool).await.unwrap();
            pool.into()
        };
        let seed = common::seed(&pool).await;
        let author = with_db!(&pool, |db| UserRepo::new(db)
            .create(&NewUser {
                email: "author@example.com".into(),
                name: "Author".into(),
                password_hash: None,
                role: "author".into(),
                is_active: true,
                created: None,
            })
            .await)
        .unwrap();
        with_db!(&pool, |db| ApiKeyRepo::new(db)
            .create(&NewApiKey {
                id: "authoraaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
                owner_id: author.id,
                label: "key".into(),
                credential_hash: bcrypt::hash("author-credential", 4).unwrap(),
                last_ip: None,
                last_accessed: None,
                created: None,
            })
            .await)
        .unwrap();
        let record = match kind {
            "items" => seed.item.0,
            "item_sets" => seed.item_set.0,
            _ => seed.media.0,
        } as i64;
        let world = Self {
            app: router(pool.clone()),
            pool,
            record,
            path: format!("/api/{kind}/{record}"),
            relation: 900_010,
            class: seed.class.0 as i64,
            closed: 900_020,
            _dir: dir,
        };
        let mut tx = world.hold().await;
        for sql in [
            format!(
                "INSERT INTO property (id, vocabulary_id, local_name, label) \
                 VALUES ({}, {}, 'relation', 'Relation')",
                world.relation, seed.vocabulary.0
            ),
            format!(
                "INSERT INTO resource (id, owner_id, is_public, created, resource_type) \
                 VALUES ({}, {}, 0, '2026-12-20 10:00:00', 'Omeka\\Entity\\Item')",
                world.closed, seed.user.0
            )
            .replace('\\', if engine::is_mysql() { "\\\\" } else { "\\" }),
            format!("INSERT INTO item (id) VALUES ({})", world.closed),
            format!(
                "UPDATE resource SET owner_id = {}, resource_class_id = NULL, resource_template_id = NULL WHERE id = {record}",
                author.id.0
            ),
        ] {
            tx.run(&sql).await;
        }
        world.link(&mut tx, 900_000, "the first note").await;
        tx.commit().await;
        world
    }

    async fn hold(&self) -> Held {
        match &self.pool {
            DbPool::Sqlite(pool) => Held::Sqlite(pool.begin_with("BEGIN IMMEDIATE").await.unwrap()),
            DbPool::MySql(pool) => {
                let mut tx = Held::MySql(pool.begin().await.unwrap());
                tx.run(&format!(
                    "SELECT id FROM resource WHERE id = {} FOR UPDATE",
                    self.record
                ))
                .await;
                tx
            }
        }
    }

    /// Give the record its one link to the closed item, with a note of this id and text.
    async fn link(&self, tx: &mut Held, note: i64, text: &str) {
        let (record, relation, closed) = (self.record, self.relation, self.closed);
        for sql in [
            format!("DELETE FROM value WHERE resource_id = {record} AND property_id = {relation}"),
            format!(
                "INSERT INTO resource (id, is_public, created, resource_type) \
                 VALUES ({note}, 1, '2026-12-20 10:00:00', 'Omeka@Entity@ValueAnnotation')"
            )
            .replace('@', if engine::is_mysql() { "\\\\" } else { "\\" }),
            format!("INSERT INTO value_annotation (id) VALUES ({note})"),
            format!(
                "INSERT INTO `value` (resource_id, property_id, type, value, is_public) \
                 VALUES ({note}, {relation}, 'literal', '{text}', 1)"
            ),
            format!(
                "INSERT INTO `value` (resource_id, property_id, type, value_resource_id, value_annotation_id, is_public) \
                 VALUES ({record}, {relation}, 'resource:item', {closed}, {note}, 1)"
            ),
        ] {
            tx.run(&sql).await;
        }
    }

    async fn read(&self, query: &str) -> Value {
        let answer = send(
            self.app.clone(),
            get(&format!("{}?{query}", self.path), false),
        )
        .await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        answer.json()
    }

    /// Send `body` as the author, and run `meanwhile` between its read and its write.
    async fn send(&self, method: &str, body: &Value, meanwhile: impl AsyncFnOnce(&mut Held)) {
        // The key stores its time at its first use, and not again within the minute.
        let shown = self.read(KEY).await;
        assert!(shown.get("dcterms:relation").is_none(), "{shown}");
        let mut tx = self.hold().await;
        let uri = format!("{}?{KEY}", self.path);
        let update = tokio::spawn(send(
            self.app.clone(),
            json_request(method, &uri, &body.to_string()),
        ));
        tokio::time::sleep(READ).await;
        assert!(!update.is_finished(), "the update did not wait");
        meanwhile(&mut tx).await;
        tx.commit().await;
        let answer = update.await.unwrap();
        assert_eq!(answer.status, 200, "{}", answer.body);
    }

    /// The record as an administrator reads it holds `title` and, once, the link with `note`.
    async fn holds(&self, title: &str, note: &str) -> Value {
        let all = self
            .read(&format!(
                "key_identity={}&key_credential={}",
                common::KEY_IDENTITY,
                common::KEY_CREDENTIAL
            ))
            .await;
        let texts = |list: &Value| -> Vec<String> {
            let values = list.as_array().cloned().unwrap_or_default();
            let text = |value: &Value| value["@value"].as_str().map(str::to_string);
            values.iter().filter_map(text).collect()
        };
        assert_eq!(texts(&all["dcterms:title"]), [title], "{all}");
        let links = all["dcterms:relation"].as_array().unwrap();
        assert_eq!(links.len(), 1, "{all}");
        assert_eq!(links[0]["value_resource_id"], self.closed);
        let stored = &links[0]["@annotation"]["dcterms:relation"];
        assert_eq!(texts(stored), [note], "{all}");
        all
    }
}

fn title(text: &str) -> Value {
    json!({ "dcterms:title": [{ "type": "literal", "property_id": "auto", "@value": text }] })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_update_keeps_what_another_write_stored_unseen() {
    for kind in ["items", "item_sets", "media"] {
        let world = World::new(kind).await;
        world
            .send("PUT", &title("Mine"), async |tx| {
                world.link(tx, NEW_NOTE, "stored since").await;
            })
            .await;
        world.holds("Mine", "stored since").await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_of_one_field_keeps_what_another_write_stored_in_the_others() {
    for kind in ["items", "item_sets", "media"] {
        let world = World::new(kind).await;
        world
            .send("PATCH", &title("Mine"), async |tx| {
                world.link(tx, NEW_NOTE, "stored since").await;
                let (class, record) = (world.class, world.record);
                tx.run(&format!(
                    "UPDATE resource SET resource_class_id = {class} WHERE id = {record}"
                ))
                .await;
            })
            .await;
        let all = world.holds("Mine", "stored since").await;
        assert_eq!(all["o:resource_class"]["o:id"], world.class, "{all}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_without_values_keeps_the_title_another_write_stored() {
    for kind in ["items", "item_sets", "media"] {
        let world = World::new(kind).await;
        world
            .send("PATCH", &json!({ "o:is_public": false }), async |tx| {
                let record = world.record;
                for sql in [
                    format!("UPDATE resource SET title = 'Theirs' WHERE id = {record}"),
                    format!(
                        "UPDATE `value` SET value = 'Theirs' WHERE resource_id = {record} AND type = 'literal'"
                    ),
                ] {
                    tx.run(&sql).await;
                }
            })
            .await;
        let all = world.holds("Theirs", "the first note").await;
        assert_eq!(all["o:title"], "Theirs");
        assert_eq!(all["o:is_public"], false);
    }
}
