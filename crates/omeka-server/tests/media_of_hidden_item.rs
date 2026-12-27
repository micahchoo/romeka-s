//! A public media whose item the reader may not see, read over HTTP by a visitor and all six roles.
//!
//! Upstream's `Module::filterMedia` joins the item on every media read: a caller without `view-all`
//! reads a media only when its item is public or theirs, whoever owns the media. The port asks it
//! wherever a media is opened, listed, counted, linked or shown, so no two of them disagree.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::iiif_fixture;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{append_key, caller, json_request, login_cookie, multipart_asset_request, send};
use iiif_fixture::{Bytes, iiif_seed, png, send_bytes};
use serde_json::{Value, json};
use sqlx::SqlitePool;

const PASSWORD: &str = "a-made-up-password";
/// The item's title, the media's, and a subject only the media carries.
const ITEM: &str = "Hiddenparent";
const MEDIA: &str = "Openfile";
const TAG: &str = "Rarespelling";

struct Reader {
    name: &'static str,
    id: Option<i64>,
    cookie: String,
    sees_all: bool,
}

struct World {
    app: Router,
    pool: SqlitePool,
    readers: Vec<Reader>,
    item: u64,
    media: u64,
    storage: String,
    /// A public item the media's value points at.
    target: u64,
    /// A public item whose value points at the media.
    pointer: u64,
    /// A public item whose stored primary media is this media of another item.
    borrower: u64,
    /// A public set whose first item is the hidden one.
    set: u64,
    class: i64,
    title: u64,
    _dir: tempfile::TempDir,
}

async fn readers(app: &Router, pool: &SqlitePool) -> Vec<Reader> {
    let mut readers = vec![Reader {
        name: "visitor",
        id: None,
        cookie: String::new(),
        sees_all: false,
    }];
    for (name, sees_all) in [
        ("global_admin", true),
        ("site_admin", true),
        ("editor", true),
        ("reviewer", true),
        ("author", false),
        ("researcher", false),
    ] {
        let made = caller(pool, name).await;
        let email = format!("{name}@example.com");
        sqlx::query("UPDATE user SET password_hash = ? WHERE email = ?")
            .bind(bcrypt::hash(PASSWORD, 4).unwrap())
            .bind(&email)
            .execute(pool)
            .await
            .unwrap();
        readers.push(Reader {
            name,
            id: Some(made.id.0 as i64),
            cookie: login_cookie(app.clone(), &email, PASSWORD).await,
            sees_all,
        });
    }
    readers
}

impl World {
    async fn new() -> Self {
        let seed = iiif_seed().await;
        let omeka_db::DbPool::Sqlite(pool) = seed.pool.clone() else {
            panic!("the fixture is SQLite");
        };
        let app = seed.app.clone();
        let property = async |term: &str| {
            let uri = format!("/api/properties?term={term}");
            send(app.clone(), common::get(&uri, false)).await.json()[0]["o:id"]
                .as_u64()
                .unwrap()
        };
        let title = property("dcterms:title").await;
        let vocabulary: i64 = sqlx::query_scalar("SELECT vocabulary_id FROM property WHERE id = ?")
            .bind(title as i64)
            .fetch_one(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO property (vocabulary_id, local_name, label) VALUES (?, 'subject', 'Subject') \
             ON CONFLICT DO NOTHING",
        )
        .bind(vocabulary)
        .execute(&pool)
        .await
        .unwrap();
        let subject = property("dcterms:subject").await;
        let class: i64 = sqlx::query_scalar("SELECT id FROM resource_class ORDER BY id LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap();
        let named = |text: &str| json!([{"type": "literal", "property_id": title, "@value": text}]);
        let make = async |body: Value| {
            let made = send(
                app.clone(),
                json_request("POST", &append_key("/api/items"), &body.to_string()),
            )
            .await;
            assert_eq!(made.status, StatusCode::OK, "{}", made.body);
            made.json()["o:id"].as_u64().unwrap()
        };
        let set = send(
            app.clone(),
            json_request(
                "POST",
                &append_key("/api/item_sets"),
                &json!({"o:is_public": true, "dcterms:title": named("Shelf")}).to_string(),
            ),
        )
        .await
        .json()["o:id"]
            .as_u64()
            .unwrap();
        let target = make(json!({"dcterms:title": named("Target")})).await;
        let body = json!({
            "dcterms:title": named(ITEM),
            "o:item_set": [{"o:id": set}],
            "o:media": [{
                "o:ingester": "upload", "file_index": 0,
                "o:resource_class": {"o:id": class},
                "dcterms:title": named(MEDIA),
                "dcterms:subject": [
                    {"type": "literal", "property_id": subject, "@value": TAG},
                    {"type": "resource:item", "property_id": subject, "value_resource_id": target},
                ],
            }],
        });
        let made = send(
            app.clone(),
            multipart_asset_request(
                &append_key("/api/items"),
                "chart.png",
                &png(300, 200),
                &body.to_string(),
            ),
        )
        .await;
        assert_eq!(made.status, StatusCode::OK, "{}", made.body);
        let made = made.json();
        let item = made["o:id"].as_u64().unwrap();
        let media = made["o:media"][0]["o:id"].as_u64().unwrap();
        common::settle_derivatives(seed.pool.clone(), std::sync::Arc::new(seed.store.clone()))
            .await;
        let pointer = make(json!({
            "dcterms:title": named("Pointer"),
            "dcterms:subject": [
                {"type": "resource:media", "property_id": subject, "value_resource_id": media},
            ],
        }))
        .await;
        let borrower = make(json!({"dcterms:title": named("Borrower")})).await;
        sqlx::query("UPDATE item SET primary_media_id = ? WHERE id = ?")
            .bind(media as i64)
            .bind(borrower as i64)
            .execute(&pool)
            .await
            .unwrap();
        let site: i64 = sqlx::query_scalar("SELECT id FROM site WHERE slug = 'museum'")
            .fetch_one(&pool)
            .await
            .unwrap();
        for id in [item, pointer, borrower] {
            sqlx::query("INSERT OR IGNORE INTO item_site (item_id, site_id) VALUES (?, ?)")
                .bind(id as i64)
                .bind(site)
                .execute(&pool)
                .await
                .unwrap();
        }
        let storage = sqlx::query_scalar("SELECT storage_id FROM media WHERE id = ?")
            .bind(media as i64)
            .fetch_one(&pool)
            .await
            .unwrap();
        let world = Self {
            readers: readers(&app, &pool).await,
            app,
            pool,
            item,
            media,
            storage,
            target,
            pointer,
            borrower,
            set,
            class,
            title,
            _dir: seed.dir,
        };
        world.pages(site).await;
        world
    }

    /// One page per way a block shows the media.
    async fn pages(&self, site: i64) {
        let romeka = |block: &str, settings: Value| json!({"romeka": {"block": block, "v": 2, "settings": settings}});
        let attached = self
            .page(
                site,
                "attached",
                json!({
                    "o:layout": "media", "o:data": {},
                    "o:attachment": [{"o:item": {"o:id": self.item}, "o:media": {"o:id": self.media}}],
                }),
            )
            .await;
        self.page(
            site,
            "listed",
            json!({
                "o:layout": "browsePreview",
                "o:data": {"resource_type": "media", "query": "sort_by=id&sort_order=desc", "limit": 50},
            }),
        )
        .await;
        self.page(
            site,
            "background",
            json!({
                "o:layout": "html", "o:data": {},
                "o:layout_data": romeka("hero", json!({
                    "heading": "Maps", "background_source": "media", "background_media": self.media,
                })),
            }),
        )
        .await;
        self.page(
            site,
            "cards",
            json!({
                "o:layout": "listOfPages",
                "o:data": {"pagelist": json!([
                    {"id": "p1", "text": "Attached", "type": "sitePage", "data": {"id": attached}},
                ]).to_string()},
                "o:layout_data": romeka("listOfPages", json!({"display": "cards"})),
            }),
        )
        .await;
    }

    async fn page(&self, site: i64, slug: &str, block: Value) -> u64 {
        let body = json!({
            "o:site": {"o:id": site}, "o:title": slug, "o:slug": slug,
            "o:is_public": true, "o:block": [block],
        });
        let made = send(
            self.app.clone(),
            json_request("POST", &append_key("/api/site_pages"), &body.to_string()),
        )
        .await;
        assert_eq!(made.status, StatusCode::OK, "{slug}: {}", made.body);
        made.json()["o:id"].as_u64().unwrap()
    }

    async fn set(&self, sql: &str, value: Option<i64>, id: u64) {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(value)
            .bind(id as i64)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    async fn read(&self, reader: &Reader, path: &str) -> Bytes {
        let mut request = Request::builder().uri(path);
        if !reader.cookie.is_empty() {
            request = request.header("cookie", &reader.cookie);
        }
        send_bytes(self.app.clone(), request.body(Body::empty()).unwrap()).await
    }

    async fn json(&self, reader: &Reader, path: &str) -> Value {
        let answer = self.read(reader, path).await;
        assert_eq!(answer.status, StatusCode::OK, "{}: {path}", reader.name);
        answer.json()
    }

    /// The ids of a list and its total, which are held to each other.
    async fn list(&self, reader: &Reader, path: &str) -> Vec<u64> {
        let answer = self.read(reader, path).await;
        assert_eq!(answer.status, StatusCode::OK, "{}: {path}", reader.name);
        let ids: Vec<u64> = answer
            .json()
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["o:id"].as_u64().unwrap())
            .collect();
        let total = answer.header("omeka-s-total-results").unwrap();
        assert_eq!(total, ids.len().to_string(), "{}: {path}", reader.name);
        ids
    }

    /// Every route says the same of the media to one reader.
    async fn check(&self, reader: &Reader, sees: bool, state: &str) {
        let (name, media) = (reader.name, self.media);
        let who = format!("{name}, {state}");
        let named = |body: &[u8]| {
            let body = String::from_utf8_lossy(body).into_owned();
            [MEDIA, TAG, self.storage.as_str()]
                .into_iter()
                .find(|word| body.contains(word))
                .map(str::to_string)
        };

        for path in [
            format!("/s/museum/media/{media}"),
            format!("/s/museum/media/{media}/download"),
            format!("/api/media/{media}"),
            format!("/api/resources/{media}"),
            format!("/api/romeka/links/{media}"),
            format!("/api/romeka/media/{media}/player"),
            format!("/annotations/media/{media}/"),
            format!("/iiif/image/3/{media}/info.json"),
            format!("/iiif/image/3/{media}/full/max/0/default.jpg"),
            format!("/iiif/3/media/{media}/manifest"),
        ] {
            let answer = self.read(reader, &path).await;
            let want = if sees {
                StatusCode::OK
            } else {
                StatusCode::NOT_FOUND
            };
            assert_eq!(answer.status, want, "{who}: {path}");
            if !sees {
                assert_eq!(named(&answer.body), None, "{who}: {path}");
                let body = String::from_utf8_lossy(&answer.body);
                assert!(!body.contains(ITEM), "{who}: {path}");
            }
        }

        // Both ways a list is cut, by the database and in memory, and the mixed list.
        for path in [
            "/api/media?per_page=200".to_string(),
            "/api/media?per_page=200&sort_by=title".to_string(),
            format!("/api/media?per_page=200&id[]={media}"),
            format!("/api/media?per_page=200&item_id={}", self.item),
            format!("/api/media?per_page=200&fulltext_search={MEDIA}"),
            "/api/resources?per_page=200".to_string(),
        ] {
            let ids = self.list(reader, &path).await;
            assert_eq!(ids.contains(&media), sees, "{who}: {path}");
        }

        // The counts that stand for a list.
        let counts = self
            .json(reader, "/api/romeka/classes/counts?resource_type=media")
            .await;
        let counted = counts["classes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|class| class["id"] == json!(self.class))
            .map_or(0, |class| class["count"].as_u64().unwrap());
        let path = format!("/api/media?per_page=200&resource_class_id={}", self.class);
        let listed = self.list(reader, &path).await;
        assert_eq!(counted, listed.len() as u64, "{who}: the class count");
        assert_eq!(listed.contains(&media), sees, "{who}: {path}");
        let links = self
            .json(reader, &format!("/api/romeka/links/{}", self.target))
            .await;
        let linked: u64 = links["links"]
            .as_array()
            .unwrap()
            .iter()
            .map(|link| link["count"].as_u64().unwrap())
            .sum();
        assert_eq!(linked, u64::from(sees), "{who}: the link count");

        // A search by the linked media's title finds what the document names.
        let path = format!(
            "/api/items?property[0][property]=dcterms:subject&property[0][type]=eq&property[0][text]={MEDIA}"
        );
        let found = self.list(reader, &path).await;
        let want: &[u64] = if sees { &[self.pointer] } else { &[] };
        assert_eq!(found, want, "{who}: {path}");

        // Where another record or a page shows the media.
        for path in [
            "/api/tags".to_string(),
            format!("/api/items/{}", self.target),
            format!("/api/items/{}", self.pointer),
            format!("/api/item_sets/{}", self.set),
            format!("/s/museum/item/{}", self.target),
            format!("/s/museum/item/{}", self.pointer),
            format!("/s/museum/item/{}", self.borrower),
            "/s/museum/item".to_string(),
            "/s/museum/page/attached".to_string(),
            "/s/museum/page/listed".to_string(),
            "/s/museum/page/background".to_string(),
            "/s/museum/page/cards".to_string(),
        ] {
            let answer = self.read(reader, &path).await;
            assert_eq!(answer.status, StatusCode::OK, "{who}: {path}");
            let name = named(&answer.body);
            assert_eq!(name.is_some(), sees, "{who}: {path}: {name:?}");
        }
    }
}

const OWNER: &str = "UPDATE resource SET owner_id = ? WHERE id = ?";
const PUBLIC: &str = "UPDATE resource SET is_public = ? WHERE id = ?";

#[tokio::test]
async fn a_media_is_seen_only_by_who_may_see_its_item() {
    let world = World::new().await;
    for reader in &world.readers {
        world.check(reader, true, "item public").await;
    }

    let hidden = send(
        world.app.clone(),
        json_request(
            "PATCH",
            &append_key(&format!("/api/items/{}", world.item)),
            &json!({"o:is_public": false}).to_string(),
        ),
    )
    .await;
    assert_eq!(hidden.status, StatusCode::OK, "{}", hidden.body);
    let kept: bool = sqlx::query_scalar("SELECT is_public FROM resource WHERE id = ?")
        .bind(world.media as i64)
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert!(kept, "the media keeps its own visibility");
    for reader in &world.readers {
        world.check(reader, reader.sees_all, "item private").await;
    }

    for name in ["author", "researcher"] {
        let id = world
            .readers
            .iter()
            .find(|reader| reader.name == name)
            .unwrap()
            .id;
        // Owning the media is not enough.
        world.set(OWNER, id, world.media).await;
        for reader in &world.readers {
            let state = format!("item private, media the {name}'s");
            world.check(reader, reader.sees_all, &state).await;
        }
        // Owning the item is.
        world.set(OWNER, None, world.media).await;
        world.set(OWNER, id, world.item).await;
        for reader in &world.readers {
            let sees = reader.sees_all || reader.name == name;
            let state = format!("item private, item the {name}'s");
            world.check(reader, sees, &state).await;
        }
        world.set(OWNER, None, world.item).await;
    }

    // A private media of a public item stays hidden, as before.
    world.set(PUBLIC, Some(1), world.item).await;
    world.set(PUBLIC, Some(0), world.media).await;
    for reader in &world.readers {
        world.check(reader, reader.sees_all, "media private").await;
    }
}

/// Upstream finds the media of an update or a delete through the same filter, so a write by
/// someone who may change the media but may not see its item is a 404. One who may not change the
/// media is refused, as before.
#[tokio::test]
async fn a_write_answers_with_no_media_its_caller_may_not_see() {
    let world = World::new().await;
    let author = &world.readers[5];
    assert_eq!(author.name, "author");
    let write = async |method: &str, title: &str| {
        let body = json!({"dcterms:title": [
            {"type": "literal", "property_id": world.title, "@value": title},
        ]});
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/media/{}", world.media))
            .header("cookie", &author.cookie)
            .header("content-type", "application/json")
            .header("origin", "http://localhost")
            .body(Body::from(body.to_string()))
            .unwrap();
        send_bytes(world.app.clone(), request).await.status
    };
    world.set(PUBLIC, Some(0), world.item).await;
    for method in ["PATCH", "DELETE"] {
        assert_eq!(
            write(method, "New").await,
            StatusCode::FORBIDDEN,
            "{method}"
        );
    }
    world.set(OWNER, author.id, world.media).await;
    for method in ["PATCH", "DELETE"] {
        assert_eq!(
            write(method, "New").await,
            StatusCode::NOT_FOUND,
            "{method}"
        );
    }
    world.set(OWNER, author.id, world.item).await;
    assert_eq!(write("PATCH", "New").await, StatusCode::OK);
    assert_eq!(write("DELETE", "New").await, StatusCode::OK);
}
