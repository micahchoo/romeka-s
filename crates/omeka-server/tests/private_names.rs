//! The names of private things, read over HTTP by a visitor and all six roles.
//!
//! A title that stands only in a private value, the title of a private record and the title of a
//! private page each show to a caller who may see the value, the record or the page, and to nobody
//! else: in the bulk preview, the item history, the pages an item page lists and the item sets the
//! advanced search offers. The HTML a page block stores is read by everyone, so it holds public
//! titles, whoever saved the page.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::atomic::{AtomicU64, Ordering};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Answer, Seed, caller, login_cookie, router, send, site_pool};
use omeka_db::ids::{BulkId, ItemId, SiteId};
use omeka_db::repos::{BulkRepo, PropertyRepo, SiteRepo};
use omeka_db::rows::{
    BulkPhase, HistorySource, HistoryStamp, NewProperty, NewSiteBlock, NewSitePage, TrashKind,
};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

const PASSWORD: &str = "a-made-up-password";
static STATEMENTS: AtomicU64 = AtomicU64::new(0);
/// The counter is process-wide, so the tests in this file run one at a time.
static GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Counter;

impl<S: tracing::Subscriber> Layer<S> for Counter {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() == "sqlx::query" {
            STATEMENTS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

struct Reader {
    role: &'static str,
    id: Option<i64>,
    cookie: String,
    /// Holds upstream's `view-all` on resources.
    sees_all: bool,
}

struct World {
    app: Router,
    pool: SqlitePool,
    seed: Seed,
    readers: Vec<Reader>,
    title: u64,
    relation: u64,
}

async fn ask(app: &Router, method: &str, uri: &str, cookie: &str, body: &Value) -> Answer {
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
    send(app.clone(), request.body(body).unwrap()).await
}

impl World {
    async fn new() -> Self {
        let (pool, seed) = site_pool().await;
        let app = router(pool.clone());
        let mut readers = vec![Reader {
            role: "visitor",
            id: None,
            cookie: String::new(),
            sees_all: false,
        }];
        for (role, sees_all) in [
            ("global_admin", true),
            ("site_admin", true),
            ("editor", true),
            ("reviewer", true),
            ("author", false),
            ("researcher", false),
        ] {
            let made = caller(&pool, role).await;
            let email = format!("{role}@example.com");
            sqlx::query("UPDATE user SET password_hash = ? WHERE email = ?")
                .bind(bcrypt::hash(PASSWORD, 4).unwrap())
                .bind(&email)
                .execute(&pool)
                .await
                .unwrap();
            readers.push(Reader {
                role,
                id: Some(made.id.0 as i64),
                cookie: login_cookie(app.clone(), &email, PASSWORD).await,
                sees_all,
            });
        }
        let found = ask(
            &app,
            "GET",
            "/api/properties?term=dcterms:title",
            "",
            &Value::Null,
        );
        let title = found.await.json()[0]["o:id"].as_u64().unwrap();
        let relation = PropertyRepo::new(&pool)
            .create(&NewProperty {
                owner_id: None,
                vocabulary_id: seed.vocabulary,
                local_name: "relation".to_string(),
                label: "Relation".to_string(),
                comment: None,
            })
            .await
            .unwrap()
            .id
            .0;
        Self {
            app,
            pool,
            seed,
            readers,
            title,
            relation,
        }
    }

    fn admin(&self) -> &str {
        &self.readers[1].cookie
    }

    /// Create a record as the administrator and answer its id.
    async fn create(&self, kind: &str, body: Value) -> u64 {
        let uri = format!("/api/{kind}");
        let made = ask(&self.app, "POST", &uri, self.admin(), &body).await;
        assert_eq!(made.status, StatusCode::OK, "{kind}: {}", made.body);
        made.json()["o:id"].as_u64().unwrap()
    }

    /// A record with these title values, in order, each with whether it is public.
    async fn titled(&self, kind: &str, is_public: bool, titles: &[(&str, bool)]) -> u64 {
        let titles: Vec<Value> = titles
            .iter()
            .map(|(text, is_public)| {
                json!({"type": "literal", "property_id": self.title, "@value": text,
                       "is_public": is_public})
            })
            .collect();
        self.create(
            kind,
            json!({"o:is_public": is_public, "dcterms:title": titles}),
        )
        .await
    }

    /// Three records: a public one whose first title is private, a private one, and a public one
    /// with only a private title, for the caller to own.
    async fn three(&self, kind: &str, name: &str) -> [u64; 3] {
        let (hidden, open) = (format!("Hidden{name}"), format!("Open{name}"));
        [
            self.titled(kind, true, &[(&hidden, false), (&open, true)])
                .await,
            self.titled(kind, false, &[(&format!("Shut{name}"), true)])
                .await,
            self.titled(kind, true, &[(&format!("Own{name}"), false)])
                .await,
        ]
    }

    async fn own(&self, record: u64, reader: &Reader) {
        sqlx::query("UPDATE resource SET owner_id = ? WHERE id = ?")
            .bind(reader.id)
            .bind(record as i64)
            .execute(&self.pool)
            .await
            .unwrap();
    }
}

/// `answer` holds exactly the names its reader may see: of the three records of [`World::three`],
/// the last one the reader's own.
fn assert_names(answer: &Answer, name: &str, reader: &Reader) {
    let role = reader.role;
    for (word, shows) in [
        ("Hidden", reader.sees_all),
        ("Open", !reader.sees_all),
        ("Shut", reader.sees_all),
        ("Own", reader.sees_all || reader.id.is_some()),
    ] {
        let text = format!("{word}{name}");
        let named = answer.body.contains(&text);
        assert_eq!(named, shows, "{role}, {text}: {}", answer.body);
    }
}

/// Only an author opens the bulk preview and the history and does not see everything.
#[tokio::test]
async fn the_bulk_preview_and_the_history_name_what_the_caller_may_see() {
    let _gate = GATE.lock().await;
    let world = World::new().await;
    let records = world.three("items", "record").await;
    let sets = world.three("item_sets", "shelf").await;
    let links: Vec<Value> = records
        .iter()
        .map(|id| json!({"type": "resource:item", "property_id": world.relation, "value_resource_id": id}))
        .collect();
    let set_refs: Vec<Value> = sets.iter().map(|id| json!({"o:id": id})).collect();
    let mine = world
        .create(
            "items",
            json!({"dcterms:relation": links, "o:item_set": set_refs}),
        )
        .await;
    let history = format!("/api/romeka/items/{mine}/history");
    let preview = json!({"query": {"id": [mine]}, "change": {"kind": "edit", "values": [
        {"op": "clear", "property": world.relation},
    ]}});
    for reader in &world.readers {
        for id in [mine, records[2], sets[2]] {
            world.own(id, reader).await;
        }
        let role = reader.role;
        let edit = ask(
            &world.app,
            "POST",
            "/api/romeka/bulk",
            &reader.cookie,
            &preview,
        )
        .await;
        let entries = ask(&world.app, "GET", &history, &reader.cookie, &Value::Null).await;
        if ["visitor", "researcher"].contains(&role) {
            assert_eq!(edit.status, StatusCode::FORBIDDEN, "{role}: {}", edit.body);
            assert_eq!(entries.status, StatusCode::FORBIDDEN, "{role}");
            continue;
        }
        assert_eq!(edit.status, StatusCode::CREATED, "{role}: {}", edit.body);
        assert_eq!(entries.status, StatusCode::OK, "{role}: {}", entries.body);
        assert_names(&edit, "record", reader);
        assert_names(&entries, "record", reader);
        assert_names(&entries, "shelf", reader);
    }

    // The sets go to the trash, the last one as the author's.
    let author = &world.readers[5];
    world.own(sets[2], author).await;
    let body = json!({"query": {"id": sets}, "change": {"kind": "delete", "of": "item_sets"}});
    let run = ask(&world.app, "POST", "/api/romeka/bulk", world.admin(), &body).await;
    let run = BulkId(run.json()["id"].as_u64().unwrap());
    let stamp = HistoryStamp {
        user: None,
        source: HistorySource::Bulk(run),
    };
    let started = BulkRepo::new(&world.pool).start(run, BulkPhase::Run).await;
    assert!(started.unwrap());
    for set in sets {
        BulkRepo::new(&world.pool)
            .trash_target(run, TrashKind::ItemSet, ItemId(set), &stamp, |_| None)
            .await
            .unwrap();
    }
    for reader in &world.readers[1..6] {
        world.own(mine, reader).await;
        let entries = ask(&world.app, "GET", &history, &reader.cookie, &Value::Null).await;
        let shown = |set: u64| {
            let document = entries.json();
            let changes = document["entries"].as_array().unwrap().iter();
            changes
                .flat_map(|entry| entry["changes"].as_array().unwrap().clone())
                .filter(|change| change["field"] == "item_sets")
                .flat_map(|change| change["before"].as_array().unwrap().clone())
                .find(|shown| shown["id"] == set)
        };
        let trashed = |id: u64, title: Option<&str>| {
            Some(json!({"id": id, "title": title, "state": "trash"}))
        };
        let (role, all) = (reader.role, reader.sees_all);
        let first = all.then_some("Hiddenshelf");
        assert_eq!(shown(sets[0]), trashed(sets[0], first), "{role}");
        let second = trashed(sets[1], Some("Shutshelf")).filter(|_| all);
        assert_eq!(shown(sets[1]), second, "{role}");
        assert_eq!(shown(sets[2]), trashed(sets[2], Some("Ownshelf")), "{role}");
        assert_eq!(entries.body.contains("Hiddenshelf"), all, "{role}");
    }
}

/// The titles of a preview's links cost the same whatever their number.
#[tokio::test]
async fn a_bulk_preview_reads_the_titles_of_its_links_together() {
    let _gate = GATE.lock().await;
    let world = World::new().await;
    // No other test of this file counts, so the first and only subscriber is this one.
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(Counter)).unwrap();
    let author = &world.readers[5];
    let mut costs = Vec::new();
    for links in [1, 12] {
        let mut values = Vec::new();
        for _ in 0..links {
            let id = world.titled("items", true, &[("Plain", true)]).await;
            values.push(
                json!({"type": "resource:item", "property_id": world.relation,
                               "value_resource_id": id}),
            );
        }
        let item = world
            .create("items", json!({"dcterms:relation": values}))
            .await;
        world.own(item, author).await;
        let body = json!({"query": {"id": [item]}, "change": {"kind": "edit", "values": [
            {"op": "clear", "property": world.relation},
        ]}});
        STATEMENTS.store(0, Ordering::Relaxed);
        let answer = ask(
            &world.app,
            "POST",
            "/api/romeka/bulk",
            &author.cookie,
            &body,
        )
        .await;
        costs.push(STATEMENTS.load(Ordering::Relaxed));
        assert_eq!(answer.body.matches("Plain").count(), links);
    }
    assert!(costs[0] > 0, "the counter saw no statement");
    assert_eq!(costs[0], costs[1], "11 more links cost no more statements");
}

/// `SitePageVisibilityFilter`: a private page shows to the administrators and to the site's people.
#[tokio::test]
async fn an_item_page_lists_the_site_pages_the_caller_may_see() {
    let _gate = GATE.lock().await;
    let world = World::new().await;
    let sites = SiteRepo::new(&world.pool);
    let site = SiteId::from(world.seed.site);
    let item = world.titled("items", true, &[("Lamp", true)]).await;
    sqlx::query("INSERT OR IGNORE INTO item_site (item_id, site_id) VALUES (?, ?)")
        .bind(item as i64)
        .bind(site.0 as i64)
        .execute(&world.pool)
        .await
        .unwrap();
    for (slug, title, is_public) in [
        ("openpage", "Openpage", true),
        ("shutpage", "Shutpage", false),
    ] {
        let page = sites
            .add_page(&NewSitePage {
                site_id: site,
                slug: slug.to_string(),
                title: title.to_string(),
                is_public,
                ..NewSitePage::default()
            })
            .await
            .unwrap();
        let block = sites
            .add_block(&NewSiteBlock {
                page_id: page.id,
                layout: "media".to_string(),
                data: json!({}),
                layout_data: None,
                position: 1,
            })
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO site_block_attachment (block_id, item_id, caption, position) \
             VALUES (?, ?, '', 1)",
        )
        .bind(block.id.0 as i64)
        .bind(item as i64)
        .execute(&world.pool)
        .await
        .unwrap();
    }
    let uri = format!("/s/museum/item/{item}");
    for reader in &world.readers {
        let role = reader.role;
        let answer = ask(&world.app, "GET", &uri, &reader.cookie, &Value::Null).await;
        assert_eq!(answer.status, StatusCode::OK, "{role}");
        assert!(answer.body.contains("Openpage"), "{role}: {}", answer.body);
        let admin = ["global_admin", "site_admin"].contains(&role);
        for text in ["Shutpage", "shutpage"] {
            assert_eq!(answer.body.contains(text), admin, "{role}: {}", answer.body);
        }
        let Some(id) = reader.id else { continue };
        // A person of the site, by a permission.
        sqlx::query("INSERT INTO site_permission (site_id, user_id, role) VALUES (?, ?, 'viewer')")
            .bind(site.0 as i64)
            .bind(id)
            .execute(&world.pool)
            .await
            .unwrap();
        let answer = ask(&world.app, "GET", &uri, &reader.cookie, &Value::Null).await;
        assert!(answer.body.contains("Shutpage"), "{role}: {}", answer.body);
    }
    // The site's owner.
    let author = &world.readers[5];
    sqlx::query("DELETE FROM site_permission")
        .execute(&world.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE site SET owner_id = ? WHERE id = ?")
        .bind(author.id)
        .bind(site.0 as i64)
        .execute(&world.pool)
        .await
        .unwrap();
    let answer = ask(&world.app, "GET", &uri, &author.cookie, &Value::Null).await;
    assert!(answer.body.contains("Shutpage"), "{}", answer.body);
}

/// The site names a set by its public title to everyone, so the reader's own set has one here.
#[tokio::test]
async fn the_advanced_search_offers_the_item_sets_the_caller_may_see() {
    let _gate = GATE.lock().await;
    let world = World::new().await;
    let open = world
        .titled("item_sets", true, &[("Openshelf", true)])
        .await;
    let shut = world
        .titled("item_sets", false, &[("Shutshelf", true)])
        .await;
    let own = world
        .titled("item_sets", false, &[("Ownshelf", true)])
        .await;
    for (position, set) in [open, shut, own].into_iter().enumerate() {
        sqlx::query("INSERT INTO site_item_set (site_id, item_set_id, position) VALUES (?, ?, ?)")
            .bind(world.seed.site as i64)
            .bind(set as i64)
            .bind(position as i64 + 10)
            .execute(&world.pool)
            .await
            .unwrap();
    }
    for reader in &world.readers {
        if reader.id.is_some() {
            world.own(own, reader).await;
        }
        for uri in [
            "/s/museum/item/search",
            "/s/museum/cross-site-search/items-advanced",
        ] {
            let role = reader.role;
            let answer = ask(&world.app, "GET", uri, &reader.cookie, &Value::Null).await;
            assert_eq!(answer.status, StatusCode::OK, "{role}: {uri}");
            for (set, title, shows) in [
                (open, "Openshelf", true),
                (shut, "Shutshelf", reader.sees_all),
                (own, "Ownshelf", reader.id.is_some()),
            ] {
                let offered = answer.body.contains(&format!("value=\"{set}\""));
                assert_eq!(offered, shows, "{role}: {uri}: {title}");
                assert_eq!(answer.body.contains(title), shows, "{role}: {uri}: {title}");
            }
        }
    }
}

/// Whoever saves the page, and also when the item is their own.
#[tokio::test]
async fn a_page_block_stores_the_public_title_of_an_item() {
    let _gate = GATE.lock().await;
    let world = World::new().await;
    let named = world
        .titled("items", true, &[("Hiddenlamp", false), ("Openlamp", true)])
        .await;
    let unnamed = world.titled("items", true, &[("Onlysecret", false)]).await;
    let plain = world.titled("items", true, &[("Plainlamp", true)]).await;
    let mut saved = 0;
    for reader in &world.readers {
        let role = reader.role;
        for id in [named, unnamed] {
            world.own(id, reader).await;
        }
        if let Some(id) = reader.id {
            sqlx::query("UPDATE site SET owner_id = ? WHERE id = ?")
                .bind(id)
                .bind(world.seed.site as i64)
                .execute(&world.pool)
                .await
                .unwrap();
        }
        let body = json!({
            "o:site": {"o:id": world.seed.site},
            "o:title": role, "o:slug": format!("page-{role}"), "o:is_public": true,
            "o:block": [{
                "o:layout": "html", "o:data": {},
                "o:layout_data": {"romeka": {"block": "timeline", "v": 2, "settings": {
                    "source": "items", "items": [named, unnamed, plain],
                }}},
            }],
        });
        let made = ask(&world.app, "POST", "/api/site_pages", &reader.cookie, &body).await;
        if made.status != StatusCode::OK {
            assert!(["visitor", "researcher"].contains(&role), "{}", made.body);
            continue;
        }
        saved += 1;
        let uri = format!("/api/site_pages/{}", made.json()["o:id"]);
        for asking in &world.readers {
            let page = ask(&world.app, "GET", &uri, &asking.cookie, &Value::Null).await;
            let page = page.json();
            let html = page["o:block"][0]["o:data"]["html"].as_str().unwrap();
            for secret in ["Hiddenlamp", "Onlysecret"] {
                assert!(!html.contains(secret), "{role}: {html}");
            }
            for name in ["Openlamp", "[Untitled]", "Plainlamp"] {
                assert!(html.contains(name), "{role}: {html}");
            }
        }
    }
    assert!(saved >= 5, "{saved} roles saved a page");
}

/// Who finds an item by the title of a record it links to: who may open that record now.
#[tokio::test]
async fn a_search_by_a_linked_title_follows_the_linked_record() {
    let _gate = GATE.lock().await;
    let world = World::new().await;
    let linked = world.titled("items", true, &[("Firstname", true)]).await;
    let uri = format!("/api/items/{linked}");
    let letter = world
        .create(
            "items",
            json!({"dcterms:relation": [{
                "type": "resource:item", "property_id": world.relation, "value_resource_id": linked,
            }]}),
        )
        .await;
    let title = |text: &str| json!({"dcterms:title": [{"type": "literal", "property_id": world.title, "@value": text}]});
    for (step, change, word, open) in [
        ("as made", Value::Null, "firstname", true),
        ("renamed", title("Lastname"), "lastname", true),
        ("the old name", Value::Null, "firstname", false),
        ("private", json!({"o:is_public": false}), "lastname", false),
        ("public", json!({"o:is_public": true}), "lastname", true),
    ] {
        if !change.is_null() {
            let saved = ask(&world.app, "PATCH", &uri, world.admin(), &change).await;
            assert_eq!(saved.status, StatusCode::OK, "{step}: {}", saved.body);
        }
        for reader in &world.readers {
            let role = reader.role;
            let search = format!("/api/items?fulltext_search={word}");
            let found = ask(&world.app, "GET", &search, &reader.cookie, &Value::Null).await;
            let found: Vec<u64> = found
                .json()
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["o:id"].as_u64().unwrap())
                .collect();
            let finds = open || (step == "private" && reader.sees_all);
            assert_eq!(found.contains(&letter), finds, "{step}: {role}");
        }
    }
    let gone = ask(&world.app, "DELETE", &uri, world.admin(), &Value::Null).await;
    assert_eq!(gone.status, StatusCode::OK, "{}", gone.body);
    let search = "/api/items?fulltext_search=lastname";
    let found = ask(&world.app, "GET", search, world.admin(), &Value::Null).await;
    assert_eq!(found.json(), json!([]), "deleted");
}

/// A page block shows its items as they are now: in the page, in the list of pages and in an old
/// version. A search finds the page by the words its editor wrote. A read writes nothing.
#[tokio::test]
async fn a_page_block_answers_what_its_items_show_now() {
    let _gate = GATE.lock().await;
    let world = World::new().await;
    let item = world.titled("items", true, &[("Lampname", true)]).await;
    let uri = format!("/api/items/{item}");
    // A query block finds the items of its own site.
    let on_site = json!({"o:site": [{"o:id": world.seed.site}]});
    let saved = ask(&world.app, "PATCH", &uri, world.admin(), &on_site).await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    let romeka = |block: &str, settings: Value| {
        json!({"o:layout": "html", "o:data": {},
               "o:layout_data": {"romeka": {"block": block, "v": 2, "settings": settings}}})
    };
    let page = world
        .create(
            "site_pages",
            json!({
                "o:site": {"o:id": world.seed.site},
                "o:title": "Lamps", "o:slug": "lamps", "o:is_public": true,
                "o:block": [
                    romeka("timeline", json!({"source": "items", "items": [item]})),
                    romeka("timeline", json!({"source": "query", "query": format!("id={item}")})),
                    romeka("quote", json!({"text": "Quotedword", "item": item})),
                    {"o:layout": "html", "o:data": {"html": "<p>Writtenword</p>"}},
                ],
            }),
        )
        .await;
    let stored = async || {
        let blocks: Vec<String> =
            sqlx::query_scalar("SELECT data FROM site_page_block WHERE page_id = ? ORDER BY id")
                .bind(page as i64)
                .fetch_all(&world.pool)
                .await
                .unwrap();
        let modified: Option<String> =
            sqlx::query_scalar("SELECT modified FROM site_page WHERE id = ?")
                .bind(page as i64)
                .fetch_one(&world.pool)
                .await
                .unwrap();
        let versions: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM romeka_site_page_version WHERE page_id = ?")
                .bind(page as i64)
                .fetch_one(&world.pool)
                .await
                .unwrap();
        (blocks, modified, versions)
    };
    let before = stored().await;
    assert_eq!(
        before
            .0
            .iter()
            .filter(|data| data.contains("Lampname"))
            .count(),
        3
    );

    let title = json!({"dcterms:title": [
        {"type": "literal", "property_id": world.title, "@value": "Newname"},
    ]});
    let steps = [
        ("as made", "", Value::Null, "Lampname"),
        ("renamed", "PATCH", title, "Newname"),
        ("private", "PATCH", json!({"o:is_public": false}), ""),
        ("public", "PATCH", json!({"o:is_public": true}), "Newname"),
        ("deleted", "DELETE", Value::Null, ""),
    ];
    for (step, method, change, shown) in steps {
        if !method.is_empty() {
            let saved = ask(&world.app, method, &uri, world.admin(), &change).await;
            assert_eq!(saved.status, StatusCode::OK, "{step}: {}", saved.body);
        }
        for reader in &world.readers {
            let role = reader.role;
            let mut uris = vec![
                format!("/api/site_pages/{page}"),
                format!("/api/site_pages?id={page}"),
            ];
            if reader.id.is_some() {
                uris.push(format!("/api/site_pages/{page}/versions/1"));
            }
            for uri in uris {
                let answer = ask(&world.app, "GET", &uri, &reader.cookie, &Value::Null).await;
                assert_eq!(answer.status, StatusCode::OK, "{step}: {role}: {uri}");
                let mut document = answer.json();
                if document.is_array() {
                    document = document[0].take();
                }
                for block in 0..3 {
                    let block = &document["o:block"][block];
                    let html = block["o:data"]["html"].as_str().unwrap();
                    for name in ["Lampname", "Newname"] {
                        assert_eq!(html.contains(name), name == shown, "{step}: {role}: {html}");
                    }
                    let hash = &block["o:layout_data"]["romeka"]["plain_hash"];
                    assert_eq!(
                        hash,
                        &omeka_site::blocks::romeka::plain_hash(html),
                        "{step}"
                    );
                }
                assert_eq!(
                    document["o:block"][3]["o:data"]["html"],
                    "<p>Writtenword</p>"
                );
            }
            for (word, finds) in [
                ("lampname", false),
                ("newname", false),
                ("quotedword", true),
                ("writtenword", true),
            ] {
                let uri = format!("/api/site_pages?fulltext_search={word}");
                let found = ask(&world.app, "GET", &uri, &reader.cookie, &Value::Null).await;
                let found = !found.json().as_array().unwrap().is_empty();
                assert_eq!(found, finds, "{step}: {role}: {word}");
            }
        }
        assert_eq!(stored().await, before, "{step}: the page is not written");
    }
}

/// An edit of the block's HTML made in upstream's admin is a person's text, and stays.
#[tokio::test]
async fn html_that_upstream_edited_is_answered_and_found_as_it_is() {
    let _gate = GATE.lock().await;
    let world = World::new().await;
    let item = world.titled("items", true, &[("Lampname", true)]).await;
    let page = world
        .create(
            "site_pages",
            json!({
                "o:site": {"o:id": world.seed.site},
                "o:title": "Lamps", "o:slug": "lamps", "o:is_public": true,
                "o:block": [{"o:layout": "html", "o:data": {}, "o:layout_data": {"romeka": {
                    "block": "timeline", "v": 2, "settings": {"source": "items", "items": [item]},
                }}}],
            }),
        )
        .await;
    let edited = "<p>Upstreamword</p>";
    sqlx::query("UPDATE site_page_block SET data = ? WHERE page_id = ?")
        .bind(json!({"html": edited}).to_string())
        .bind(page as i64)
        .execute(&world.pool)
        .await
        .unwrap();
    omeka_db::repos::FulltextRepo::new(&world.pool)
        .index_page(page.into(), omeka_api::write::block_carrier::html_is_made)
        .await
        .unwrap();
    let uri = "/api/site_pages?fulltext_search=upstreamword";
    let found = ask(&world.app, "GET", uri, "", &Value::Null).await.json();
    assert_eq!(found[0]["o:block"][0]["o:data"]["html"], edited);
}
