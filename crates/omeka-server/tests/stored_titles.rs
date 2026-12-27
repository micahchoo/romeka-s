//! The title a record stores, after the property it is titled by changed.
//!
//! `resource.title` is a copy of the first value of the title property, which the record's item
//! type names. A record given another type, a type that names another property and a type that is
//! deleted each change that property (`Module::refreshResourceTemplateResourceTitles` upstream).
//! The title and the search follow, and a title that came from a private value stays private.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{caller, login_cookie, router, seeded_pool, send};
use omeka_db::ids::VocabularyId;
use omeka_db::repos::PropertyRepo;
use omeka_db::rows::NewProperty;
use serde_json::{Value, json};
use sqlx::SqlitePool;

const PASSWORD: &str = "a-made-up-password";

struct World {
    app: Router,
    pool: SqlitePool,
    /// A visitor, a researcher, an editor and an admin: the role, the cookie, and whether the role
    /// reads every private value.
    readers: Vec<(&'static str, String, bool)>,
    title: u64,
    name: u64,
}

impl World {
    async fn new() -> Self {
        let (pool, seed) = seeded_pool().await;
        let app = router(pool.clone());
        let mut readers = vec![("visitor", String::new(), false)];
        for (role, sees_all) in [
            ("researcher", false),
            ("editor", true),
            ("global_admin", true),
        ] {
            caller(&pool, role).await;
            let email = format!("{role}@example.com");
            sqlx::query("UPDATE user SET password_hash = ? WHERE email = ?")
                .bind(bcrypt::hash(PASSWORD, 4).unwrap())
                .bind(&email)
                .execute(&pool)
                .await
                .unwrap();
            let cookie = login_cookie(app.clone(), &email, PASSWORD).await;
            readers.push((role, cookie, sees_all));
        }
        let title: i64 = sqlx::query_scalar("SELECT id FROM property WHERE local_name = 'title'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let name = property(&pool, seed.vocabulary).await;
        Self {
            app,
            pool,
            readers,
            title: title as u64,
            name,
        }
    }

    async fn ask(&self, method: &str, uri: &str, cookie: &str, body: Value) -> Value {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "localhost")
            .header("origin", "http://localhost")
            .header("content-type", "application/json");
        if !cookie.is_empty() {
            request = request.header("cookie", cookie);
        }
        let body = match body {
            Value::Null => Body::empty(),
            body => Body::from(body.to_string()),
        };
        let answer = send(self.app.clone(), request.body(body).unwrap()).await;
        assert_eq!(
            answer.status,
            StatusCode::OK,
            "{method} {uri}: {}",
            answer.body
        );
        answer.json()
    }

    async fn write(&self, method: &str, uri: &str, body: Value) -> Value {
        self.ask(method, uri, &self.readers[3].1, body).await
    }

    /// An item type that titles by `property`, or by `dcterms:title`.
    async fn item_type(&self, label: &str, property: Option<u64>) -> u64 {
        let title = property.map(|id| json!({"o:id": id}));
        let body = json!({"o:label": label, "o:title_property": title});
        let made = self.write("POST", "/api/resource_templates", body).await;
        made["o:id"].as_u64().unwrap()
    }

    /// A public item with one title and one name, each with whether it is public.
    async fn item(&self, of: Option<u64>, title: (&str, bool), name: (&str, bool)) -> u64 {
        let value = |property: u64, (text, is_public): (&str, bool)| {
            json!([{"type": "literal", "property_id": property, "@value": text,
                    "is_public": is_public}])
        };
        let mut body = json!({
            "dcterms:title": value(self.title, title),
            "dcterms:name": value(self.name, name),
        });
        if let Some(of) = of {
            body["o:resource_template"] = json!({"o:id": of});
        }
        let made = self.write("POST", "/api/items", body).await;
        made["o:id"].as_u64().unwrap()
    }

    /// What each reader is shown as the title, and what a search by a word finds.
    async fn assert_titled(&self, item: u64, public: Option<&str>, all: &str, step: &str) {
        for (role, cookie, sees_all) in &self.readers {
            let shown = if *sees_all { Some(all) } else { public };
            let one = self
                .ask("GET", &format!("/api/items/{item}"), cookie, Value::Null)
                .await;
            assert_eq!(one["o:title"].as_str(), shown, "{step}: {role}");
            let uri = format!("/api/items?id={item}&sort_by=title");
            let list = self.ask("GET", &uri, cookie, Value::Null).await;
            assert_eq!(list[0]["o:title"].as_str(), shown, "{step}: {role}: a list");
        }
        let row: Option<String> = sqlx::query_scalar(
            "SELECT title FROM fulltext_search WHERE id = ? AND resource = 'items'",
        )
        .bind(item as i64)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        assert_eq!(
            row.as_deref(),
            public,
            "{step}: the index holds the public title"
        );
    }
}

async fn property(pool: &SqlitePool, vocabulary: VocabularyId) -> u64 {
    let new = NewProperty {
        owner_id: None,
        vocabulary_id: vocabulary,
        local_name: "name".to_string(),
        label: "Name".to_string(),
        comment: None,
    };
    PropertyRepo::new(pool).create(&new).await.unwrap().id.0
}

#[tokio::test]
async fn an_item_given_another_type_is_titled_by_it() {
    let world = World::new().await;
    let named = world.item_type("Named", Some(world.name)).await;
    let item = world
        .item(None, ("Closedtitle", false), ("Openname", true))
        .await;
    world
        .assert_titled(item, None, "Closedtitle", "before")
        .await;
    let uri = format!("/api/items/{item}");
    let body = json!({"o:resource_template": {"o:id": named}});
    world.write("PATCH", &uri, body).await;
    world
        .assert_titled(item, Some("Openname"), "Openname", "after")
        .await;
    let body = json!({"o:resource_template": null});
    world.write("PATCH", &uri, body).await;
    world.assert_titled(item, None, "Closedtitle", "back").await;
}

#[tokio::test]
async fn a_changed_and_a_deleted_type_title_their_items_again() {
    let world = World::new().await;
    let kind = world.item_type("Kind", None).await;
    let other = world.item_type("Other", None).await;
    let closed = world
        .item(Some(kind), ("Closedtitle", false), ("Openname", true))
        .await;
    let open = world
        .item(Some(kind), ("Opentitle", true), ("Closedname", false))
        .await;
    let apart = world
        .item(Some(other), ("Aparttitle", true), ("Apartname", true))
        .await;
    let modified = |pool: SqlitePool| async move {
        sqlx::query_scalar::<_, Option<String>>("SELECT modified FROM resource ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap()
    };
    let before = modified(world.pool.clone()).await;

    let uri = format!("/api/resource_templates/{kind}");
    let body = json!({"o:title_property": {"o:id": world.name}});
    world.write("PATCH", &uri, body).await;
    world
        .assert_titled(closed, Some("Openname"), "Openname", "changed")
        .await;
    world
        .assert_titled(open, None, "Closedname", "changed")
        .await;
    world
        .assert_titled(apart, Some("Aparttitle"), "Aparttitle", "another type")
        .await;

    world.write("DELETE", &uri, Value::Null).await;
    world
        .assert_titled(closed, None, "Closedtitle", "deleted")
        .await;
    world
        .assert_titled(open, Some("Opentitle"), "Opentitle", "deleted")
        .await;
    assert_eq!(
        before,
        modified(world.pool.clone()).await,
        "no item was edited"
    );
}

/// Upstream can share the database, and it stores titles by its own rule.
#[tokio::test]
async fn a_stored_title_from_a_private_value_stays_private() {
    let world = World::new().await;
    let item = world
        .item(None, ("Opentitle", true), ("Closedname", false))
        .await;
    sqlx::query("UPDATE resource SET title = 'Closedname' WHERE id = ?")
        .bind(item as i64)
        .execute(&world.pool)
        .await
        .unwrap();
    for (role, cookie, sees_all) in &world.readers {
        let uri = format!("/api/items/{item}");
        let one = world.ask("GET", &uri, cookie, Value::Null).await;
        let shown = if *sees_all { "Closedname" } else { "Opentitle" };
        assert_eq!(one["o:title"], shown, "{role}");
        let found = world
            .ask(
                "GET",
                "/api/resources?search=closedname",
                cookie,
                Value::Null,
            )
            .await;
        let found = found.as_array().unwrap().len();
        assert_eq!(found, usize::from(*sees_all), "{role}: a search");
    }
}

/// The delete of a property takes its values, and the values that stay give the title.
#[tokio::test]
async fn an_item_is_titled_by_the_values_that_a_deleted_property_leaves() {
    let world = World::new().await;
    let named = world.item_type("Named", Some(world.name)).await;
    let typed = world
        .item(Some(named), ("Opentitle", true), ("Closedname", false))
        .await;
    let old = world
        .item(None, ("Othertitle", true), ("Closedother", false))
        .await;
    sqlx::query("UPDATE resource SET title = 'Closedother' WHERE id = ?")
        .bind(old as i64)
        .execute(&world.pool)
        .await
        .unwrap();
    world
        .assert_titled(typed, None, "Closedname", "before")
        .await;
    let uri = format!("/api/properties/{}", world.name);
    world.write("DELETE", &uri, Value::Null).await;
    world
        .assert_titled(typed, Some("Opentitle"), "Opentitle", "deleted")
        .await;
    world
        .assert_titled(old, Some("Othertitle"), "Othertitle", "deleted")
        .await;
}
