//! The Romeka carrier at the API and the public page: a write regenerates
//! `o:data.html` from the block's plain renderer and records `plain_hash`; a
//! stored hash that no longer matches is an outside edit and is kept.
//!
//! `docs/compat.md`, "Site pages: the one-way rule", is the rule under test.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use axum::http::StatusCode;
use common::{append_key, get, json_request, router, seeded_pool, send};
use omeka_db::ids::SiteId;
use omeka_db::repos::{AssetRepo, SiteRepo};
use omeka_db::rows::{NewAsset, NewSitePage};
use omeka_site::blocks::romeka::{byte_hash, plain_hash};
use serde_json::{Value, json};

/// One `o:block` for a hero carrier. `html` and `hash` are what the client
/// sends as the stored plain rendering; `None` stands for absent.
fn hero_body(site: u64, settings: Value, html: Option<&str>, hash: Option<&str>) -> String {
    let mut romeka = json!({ "block": "hero", "v": 1, "settings": settings });
    if let Some(hash) = hash {
        romeka["plain_hash"] = Value::String(hash.to_string());
    }
    let mut data = json!({});
    if let Some(html) = html {
        data["html"] = Value::String(html.to_string());
    }
    json!({
        "o:site": { "o:id": site },
        "o:title": "Hero page",
        "o:slug": "hero",
        "o:block": [
            { "o:layout": "html", "o:data": data, "o:layout_data": { "romeka": romeka } }
        ],
    })
    .to_string()
}

/// A public page in the seeded site, so the carrier can reference it.
async fn add_page(pool: &sqlx::SqlitePool, site: u64, slug: &str) -> u64 {
    SiteRepo::new(pool)
        .add_page(&NewSitePage {
            site_id: SiteId::from(site),
            slug: slug.to_string(),
            title: slug.to_string(),
            is_public: true,
            ..NewSitePage::default()
        })
        .await
        .unwrap()
        .id
        .0
}

/// An image asset, so the hero's background resolves to a file URL.
async fn add_asset(pool: &sqlx::SqlitePool) -> u64 {
    AssetRepo::new(pool)
        .create(&NewAsset {
            owner_id: None,
            name: "A shelf".to_string(),
            media_type: "image/png".to_string(),
            storage_id: "abc123".to_string(),
            extension: Some("png".to_string()),
            alt_text: Some("A shelf of books".to_string()),
        })
        .await
        .unwrap()
        .id
        .0
}

/// A write with no `plain_hash` regenerates the stored html from the block's
/// plain renderer and records the hash of what it stored.
#[tokio::test]
async fn a_write_regenerates_the_plain_rendering_and_sets_the_hash() {
    let (pool, seed) = seeded_pool().await;
    let app = router(pool.clone());
    let body = hero_body(
        seed.site,
        json!({ "heading": "Welcome", "subheading": "A library", "body": "<p>Read <em>more</em>.</p>" }),
        None,
        None,
    );
    let created = send(
        app.clone(),
        json_request("POST", &append_key("/api/site_pages"), &body),
    )
    .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    let document = created.json();
    let block = &document["o:block"][0];
    let stored = block["o:data"]["html"].as_str().unwrap();
    assert!(
        stored.contains("<h2>Welcome</h2>"),
        "plain heading missing: {stored}"
    );
    assert!(
        stored.contains("<p>A library</p>"),
        "plain subheading missing: {stored}"
    );
    assert!(
        stored.contains("<p>Read <em>more</em>.</p>"),
        "plain body missing: {stored}"
    );
    let recorded = block["o:layout_data"]["romeka"]["plain_hash"]
        .as_str()
        .unwrap();
    assert_eq!(
        recorded,
        plain_hash(stored),
        "the hash is of the stored html"
    );
    assert_eq!(block["o:layout_data"]["romeka"]["block"], "hero");
    assert_eq!(
        block["o:layout_data"]["romeka"]["v"], 2,
        "the write records the current carrier version"
    );
}

/// A hero background that is an asset the media allow list lets in but no
/// browser draws (a PDF, stored before the picker greyed it) is left out of the
/// plain rendering: upstream would print an `<img>` it cannot show. The
/// reference stays in the settings, so the choice is not lost.
#[tokio::test]
async fn a_non_image_asset_is_not_written_into_the_plain_rendering() {
    let (pool, seed) = seeded_pool().await;
    let app = router(pool.clone());
    let asset = AssetRepo::new(&pool)
        .create(&NewAsset {
            owner_id: None,
            name: "The annual report".to_string(),
            media_type: "application/pdf".to_string(),
            storage_id: "def456".to_string(),
            extension: Some("pdf".to_string()),
            alt_text: None,
        })
        .await
        .unwrap()
        .id
        .0;
    let created = send(
        app.clone(),
        json_request(
            "POST",
            &append_key("/api/site_pages"),
            &hero_body(
                seed.site,
                json!({ "heading": "Welcome", "background": asset }),
                None,
                None,
            ),
        ),
    )
    .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    let block = &created.json()["o:block"][0];
    assert_eq!(block["o:data"]["html"], "<h2>Welcome</h2>");
    assert_eq!(
        block["o:layout_data"]["romeka"]["settings"]["background"],
        asset
    );

    let page = send(app, get("/s/museum/page/hero", false)).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert!(page.body.contains("romeka-hero-no-image"), "{}", page.body);
    assert!(!page.body.contains("def456"), "{}", page.body);
}

/// A carrier version 1 hash was the raw-byte hash. It vouches for its html, so
/// the write is not an outside edit, and the write migrates the carrier to the
/// current version with the canonical hash.
#[tokio::test]
async fn a_version_one_byte_hash_migrates_on_the_next_save() {
    let (pool, seed) = seeded_pool().await;
    let app = router(pool.clone());
    let clean = send(
        app.clone(),
        json_request(
            "POST",
            &append_key("/api/site_pages"),
            &hero_body(seed.site, json!({ "heading": "Welcome" }), None, None),
        ),
    )
    .await;
    let page_id = clean.json()["o:id"].as_u64().unwrap();
    let stored = clean.json()["o:block"][0]["o:data"]["html"]
        .as_str()
        .unwrap()
        .to_string();

    let v1 = hero_body(
        seed.site,
        json!({ "heading": "Welcome" }),
        Some(&stored),
        Some(&byte_hash(&stored)),
    );
    let mut v1 = serde_json::from_str::<Value>(&v1).unwrap();
    v1["o:block"][0]["o:layout_data"]["romeka"]["v"] = json!(1);
    let migrated = send(
        app,
        json_request(
            "PUT",
            &append_key(&format!("/api/site_pages/{page_id}")),
            &v1.to_string(),
        ),
    )
    .await;

    assert_eq!(migrated.status, StatusCode::OK, "{}", migrated.body);
    let block = &migrated.json()["o:block"][0];
    assert_eq!(block["o:layout_data"]["romeka"]["v"], 2);
    assert_eq!(
        block["o:layout_data"]["romeka"]["plain_hash"],
        plain_hash(block["o:data"]["html"].as_str().unwrap())
    );
}

/// A stored hash that disagrees with the stored html is an outside edit: the
/// write keeps both the html and the hash.
#[tokio::test]
async fn a_write_keeps_an_outside_edit_and_its_old_hash() {
    let (pool, seed) = seeded_pool().await;
    let app = router(pool.clone());
    let clean = send(
        app.clone(),
        json_request(
            "POST",
            &append_key("/api/site_pages"),
            &hero_body(seed.site, json!({ "heading": "Welcome" }), None, None),
        ),
    )
    .await;
    let page_id = clean.json()["o:id"].as_u64().unwrap();
    let first_hash = clean.json()["o:block"][0]["o:layout_data"]["romeka"]["plain_hash"]
        .as_str()
        .unwrap()
        .to_string();

    let edited = send(
        app.clone(),
        json_request(
            "PUT",
            &append_key(&format!("/api/site_pages/{page_id}")),
            &hero_body(
                seed.site,
                json!({ "heading": "Welcome" }),
                Some("<p>edited outside</p>"),
                Some(&first_hash),
            ),
        ),
    )
    .await;
    assert_eq!(edited.status, StatusCode::OK, "{}", edited.body);
    let block = &edited.json()["o:block"][0];
    assert_eq!(block["o:data"]["html"], "<p>edited outside</p>");
    assert_eq!(block["o:layout_data"]["romeka"]["plain_hash"], first_hash);
}

/// Clearing the hash (the editor's "Use the Romeka version") makes the next
/// write regenerate the plain rendering and re-set the hash.
#[tokio::test]
async fn clearing_the_hash_restores_the_romeka_plain_rendering() {
    let (pool, seed) = seeded_pool().await;
    let app = router(pool.clone());
    let body = hero_body(seed.site, json!({ "heading": "Welcome" }), None, None);
    let created = send(
        app.clone(),
        json_request("POST", &append_key("/api/site_pages"), &body),
    )
    .await;
    let page_id = created.json()["o:id"].as_u64().unwrap();
    let edited = hero_body(
        seed.site,
        json!({ "heading": "Welcome" }),
        Some("<p>edited outside</p>"),
        Some("0000000000000000"),
    );
    let kept = send(
        app.clone(),
        json_request(
            "PUT",
            &append_key(&format!("/api/site_pages/{page_id}")),
            &edited,
        ),
    )
    .await;
    let stored_edited = kept.json()["o:block"][0]["o:data"]["html"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(stored_edited, "<p>edited outside</p>");

    let restored = send(
        app.clone(),
        json_request(
            "PUT",
            &append_key(&format!("/api/site_pages/{page_id}")),
            &hero_body(
                seed.site,
                json!({ "heading": "Hello again" }),
                Some("<p>edited outside</p>"),
                None,
            ),
        ),
    )
    .await;
    let block = &restored.json()["o:block"][0];
    let stored = block["o:data"]["html"].as_str().unwrap();
    assert!(
        stored.contains("<h2>Hello again</h2>"),
        "the plain rendering was not regenerated: {stored}"
    );
    assert_eq!(
        block["o:layout_data"]["romeka"]["plain_hash"],
        plain_hash(stored)
    );
}

/// An `html` block with no carrier is stored exactly as before: the write does
/// not touch it.
#[tokio::test]
async fn an_html_block_without_a_carrier_is_untouched() {
    let (pool, seed) = seeded_pool().await;
    let app = router(pool.clone());
    let body = json!({
        "o:site": { "o:id": seed.site },
        "o:title": "Plain page",
        "o:slug": "plain",
        "o:block": [
            { "o:layout": "html", "o:data": { "html": "<p>hand written</p>" } }
        ],
    })
    .to_string();
    let created = send(
        app,
        json_request("POST", &append_key("/api/site_pages"), &body),
    )
    .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    assert_eq!(
        created.json()["o:block"][0]["o:data"]["html"],
        "<p>hand written</p>"
    );
}

/// The plain rendering resolves the background asset to a relative file URL and
/// the call to action page to the site's page URL.
#[tokio::test]
async fn the_plain_rendering_resolves_the_asset_and_the_page() {
    let (pool, seed) = seeded_pool().await;
    let app = router(pool.clone());
    let asset = add_asset(&pool).await;
    let about = add_page(&pool, seed.site, "about").await;
    let body = hero_body(
        seed.site,
        json!({
            "heading": "Welcome",
            "background": asset,
            "cta_label": "Read on",
            "cta_page": about,
        }),
        None,
        None,
    );
    let created = send(
        app,
        json_request("POST", &append_key("/api/site_pages"), &body),
    )
    .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    let stored = created.json()["o:block"][0]["o:data"]["html"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        stored.contains("<img src=\"/files/asset/abc123.png\" alt=\"A shelf of books\">"),
        "the background asset did not resolve: {stored}"
    );
    assert!(
        stored.contains("<a href=\"/s/museum/page/about\""),
        "the call to action page did not resolve: {stored}"
    );
}

/// A saved carrier whose hash still matches renders the rich banner on the
/// public page, with the background image and the call to action.
#[tokio::test]
async fn a_clean_carrier_renders_the_rich_banner() {
    let (pool, seed) = seeded_pool().await;
    let app = router(pool.clone());
    let asset = add_asset(&pool).await;
    let body = hero_body(
        seed.site,
        json!({
            "heading": "Welcome",
            "subheading": "A library",
            "background": asset,
            "overlay": "strong",
            "alignment": "center",
            "cta_label": "Browse",
            "cta_url": "https://example.org/browse",
        }),
        None,
        None,
    );
    let created = send(
        app.clone(),
        json_request("POST", &append_key("/api/site_pages"), &body),
    )
    .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);

    let page = send(app.clone(), get("/s/museum/page/hero", false)).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert!(
        page.body
            .contains(
                "class=\"romeka-hero romeka-hero-align-center romeka-hero-overlay-strong romeka-hero-height-medium\""
            ),
        "the rich banner did not render: {}",
        page.body
    );
    assert!(
        page.body
            .contains("<h2 class=\"romeka-hero-heading\">Welcome</h2>"),
        "{}",
        page.body
    );
    assert!(
        page.body.contains("class=\"romeka-hero-background\""),
        "the background image did not render: {}",
        page.body
    );
    assert!(
        page.body.contains(
            "<a href=\"https://example.org/browse\" class=\"romeka-hero-cta\">Browse</a>"
        ),
        "{}",
        page.body
    );
}

/// A carrier whose hash disagrees renders the stored html, not the banner.
#[tokio::test]
async fn an_edited_carrier_renders_the_edited_html() {
    let (pool, seed) = seeded_pool().await;
    let app = router(pool.clone());
    let body = hero_body(
        seed.site,
        json!({ "heading": "Welcome" }),
        Some("<p>edited outside</p>"),
        Some("0000000000000000"),
    );
    let created = send(
        app.clone(),
        json_request("POST", &append_key("/api/site_pages"), &body),
    )
    .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    let answer = send(app, get("/s/museum/page/hero", false)).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert!(
        answer.body.contains("<p>edited outside</p>"),
        "the edited html did not render: {}",
        answer.body
    );
    assert!(
        !answer.body.contains("romeka-hero-heading"),
        "the rich banner rendered over the edit: {}",
        answer.body
    );
}

/// Keys the write does not know survive: a `romeka` key beyond the carrier's
/// own and any other `o:layout_data` member.
#[tokio::test]
async fn the_write_keeps_unknown_carrier_keys() {
    let (pool, seed) = seeded_pool().await;
    let app = router(pool.clone());
    let body = json!({
        "o:site": { "o:id": seed.site },
        "o:title": "Extras",
        "o:slug": "extras",
        "o:block": [{
            "o:layout": "html",
            "o:data": { "html": "" },
            "o:layout_data": {
                "class": "hero",
                "romeka": {
                    "block": "hero",
                    "v": 1,
                    "settings": { "heading": "Welcome" },
                    "future": { "keep": true }
                }
            }
        }],
    })
    .to_string();
    let created = send(
        app,
        json_request("POST", &append_key("/api/site_pages"), &body),
    )
    .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    let layout_data = &created.json()["o:block"][0]["o:layout_data"];
    assert_eq!(layout_data["class"], "hero");
    assert_eq!(layout_data["romeka"]["future"]["keep"], true);
    assert!(
        layout_data["romeka"]["plain_hash"].is_string(),
        "the write recorded no hash: {layout_data}"
    );
}

/// A carrier that names no registered block is an ordinary html block: the
/// write leaves its stored html alone.
#[tokio::test]
async fn a_carrier_naming_an_unknown_block_is_untouched() {
    let (pool, seed) = seeded_pool().await;
    let app = router(pool.clone());
    let body = json!({
        "o:site": { "o:id": seed.site },
        "o:title": "Unknown",
        "o:slug": "unknown",
        "o:block": [{
            "o:layout": "html",
            "o:data": { "html": "<p>from another product</p>" },
            "o:layout_data": { "romeka": { "block": "someFutureBlock", "v": 1 } }
        }],
    })
    .to_string();
    let created = send(
        app,
        json_request("POST", &append_key("/api/site_pages"), &body),
    )
    .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    let block = &created.json()["o:block"][0];
    assert_eq!(block["o:data"]["html"], "<p>from another product</p>");
    assert!(
        block["o:layout_data"]["romeka"]["plain_hash"].is_null(),
        "{}",
        block["o:layout_data"]
    );
}

/// A stored page with the carrier blocks a test wrote, as an API caller reads it: by id, in the
/// list and as its first version.
struct Stored {
    pool: sqlx::SqlitePool,
    app: axum::Router,
    page: u64,
}

impl Stored {
    /// Save one block for each `(name, settings)`.
    async fn save(pool: sqlx::SqlitePool, site: u64, blocks: &[(&str, Value)]) -> Self {
        let app = router(pool.clone());
        let blocks: Vec<Value> = blocks
            .iter()
            .map(|(name, settings)| {
                let layout = if *name == "iiifImage" { name } else { "html" };
                json!({"o:layout": layout, "o:data": {}, "o:layout_data": {"romeka":
                    {"block": name, "v": 2, "settings": settings}}})
            })
            .collect();
        let body = json!({"o:site": {"o:id": site}, "o:title": "Stored", "o:slug": "stored",
                          "o:is_public": true, "o:block": blocks});
        let path = append_key("/api/site_pages");
        let made = send(app.clone(), json_request("POST", &path, &body.to_string())).await;
        assert_eq!(made.status, StatusCode::OK, "{}", made.body);
        let page = made.json()["o:id"].as_u64().unwrap();
        Self { pool, app, page }
    }

    /// Write the stored columns of the block at `index`, as another version left them.
    async fn put(&self, index: i64, html: &str, romeka: Value) {
        let done = sqlx::query(
            "UPDATE site_page_block SET data = ?, layout_data = ? WHERE id = \
             (SELECT id FROM site_page_block WHERE page_id = ? ORDER BY id LIMIT 1 OFFSET ?)",
        )
        .bind(json!({ "html": html }).to_string())
        .bind(json!({ "romeka": romeka }).to_string())
        .bind(self.page as i64)
        .bind(index)
        .execute(&self.pool)
        .await
        .unwrap();
        assert_eq!(done.rows_affected(), 1);
    }

    /// The blocks that `uri` answers.
    async fn blocks(&self, uri: &str) -> Vec<Value> {
        let answer = send(self.app.clone(), get(&append_key(uri), false)).await;
        assert_eq!(answer.status, StatusCode::OK, "{uri}: {}", answer.body);
        let mut document = answer.json();
        if document.is_array() {
            document = document[0].take();
        }
        document["o:block"].as_array().unwrap().clone()
    }

    /// The blocks of the page, which one read and the list answer alike.
    async fn now(&self) -> Vec<Value> {
        let one = self.blocks(&format!("/api/site_pages/{}", self.page)).await;
        let listed = format!("/api/site_pages?id={}", self.page);
        assert_eq!(self.blocks(&listed).await, one);
        one
    }
}

/// The html of a block, whose recorded hash is of that html.
fn html_of(block: &Value) -> &str {
    let html = block["o:data"]["html"].as_str().unwrap();
    let hash = &block["o:layout_data"]["romeka"]["plain_hash"];
    assert_eq!(hash, &plain_hash(html), "{block}");
    html
}

/// A block shows what is left when the records it names are deleted: the words its editor wrote.
#[tokio::test]
async fn a_page_is_read_after_the_records_of_its_blocks_are_deleted() {
    let (pool, seed) = seeded_pool().await;
    let asset = add_asset(&pool).await;
    let (item, media) = (seed.item.0, seed.media.0);
    sqlx::query(
        "UPDATE media SET storage_id = 'scan1', extension = 'jpg', has_thumbnails = 1, \
         media_type = 'image/jpeg', alt_text = 'A scan' WHERE id = ?",
    )
    .bind(media as i64)
    .execute(&pool)
    .await
    .unwrap();
    let picture = json!({"source": "media", "media": [{"item": item, "media": media}]});
    let hero = json!({"heading": "Words", "background": asset});
    let page = Stored::save(
        pool,
        seed.site,
        &[
            ("quote", json!({"text": "Words", "item": item})),
            ("gallery", picture),
            ("hero", hero),
            ("iiifImage", json!({"source": "media", "media": media})),
        ],
    )
    .await;
    let before = page.now().await;
    let link = format!("/item/{item}\"");
    assert!(html_of(&before[0]).contains(&link), "{}", before[0]);
    assert!(html_of(&before[1]).contains("scan1"), "{}", before[1]);
    assert!(html_of(&before[2]).contains("abc123"), "{}", before[2]);
    assert_ne!(before[3]["o:data"]["image_url"], "");

    for uri in [
        format!("/api/assets/{asset}"),
        format!("/api/media/{media}"),
        format!("/api/items/{item}"),
    ] {
        let gone = json_request("DELETE", &append_key(&uri), "");
        let gone = send(page.app.clone(), gone).await;
        assert_eq!(gone.status, StatusCode::OK, "{uri}: {}", gone.body);
    }
    let version = format!("/api/site_pages/{}/versions/1", page.page);
    for blocks in [page.now().await, page.blocks(&version).await] {
        let quote = html_of(&blocks[0]);
        assert!(
            quote.contains("Words") && !quote.contains("/item/"),
            "{quote}"
        );
        assert_eq!(html_of(&blocks[1]), "");
        let hero = html_of(&blocks[2]);
        assert!(hero.contains("Words") && !hero.contains("<img"), "{hero}");
        assert_eq!(blocks[3]["o:data"]["image_url"], "");
    }
}

/// A query that the database refuses is refused at a save. A page that holds one is read, and the
/// block shows no item.
#[tokio::test]
async fn a_page_is_read_when_the_query_of_a_block_is_refused() {
    let (pool, seed) = seeded_pool().await;
    let items = json!({"source": "items", "items": [seed.item.0]});
    let quote = json!({"text": "Words", "item": seed.item.0});
    let page = Stored::save(pool, seed.site, &[("timeline", items), ("quote", quote)]).await;
    let before = page.now().await;
    assert!(html_of(&before[0]).contains("/item/"), "{}", before[0]);

    let refused = json!({"source": "query", "query": refused_query()});
    let carrier = json!({"block": "timeline", "v": 2, "settings": refused});
    let body = json!({"o:block": [{"o:layout": "html", "o:data": {},
                                  "o:layout_data": {"romeka": carrier}}]});
    let path = append_key(&format!("/api/site_pages/{}", page.page));
    let saved = json_request("PATCH", &path, &body.to_string());
    let saved = send(page.app.clone(), saved).await;
    assert_ne!(saved.status, StatusCode::OK, "{}", saved.body);

    let html = html_of(&before[0]);
    let mut carrier = carrier;
    carrier["plain_hash"] = json!(plain_hash(html));
    page.put(0, html, carrier).await;
    let blocks = page.now().await;
    assert_eq!(html_of(&blocks[0]), "");
    assert_eq!(blocks[1], before[1], "the other blocks are whole");
}

/// The carriers that other versions wrote: a version 1 hash, settings in a shape this version does
/// not read, and a block it does not know.
#[tokio::test]
async fn a_page_with_the_carriers_of_other_versions_is_read() {
    let (pool, seed) = seeded_pool().await;
    let quote = json!({"text": "Words", "item": seed.item.0});
    let blocks = [(); 5].map(|()| ("quote", quote.clone()));
    let page = Stored::save(pool, seed.site, &blocks).await;
    let words = html_of(&page.now().await[0]).to_string();
    let other = "<p>Other words</p>\n";
    let carrier = |block: &str, v: i64, settings: Value, hash: Option<String>| json!({"block": block, "v": v, "settings": settings, "plain_hash": hash});
    let old_shape = json!({"item_ids": [seed.item.0]});
    for (index, romeka) in [
        carrier("quote", 1, quote, Some(byte_hash(other))),
        carrier("timeline", 1, old_shape, Some(byte_hash(other))),
        carrier(
            "someFutureBlock",
            3,
            json!({"keep": 1}),
            Some(plain_hash(other)),
        ),
        carrier("someFutureBlock", 3, json!({}), None),
        carrier(
            "someFutureBlock",
            3,
            json!({}),
            Some(plain_hash("<p>Before the edit</p>")),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        page.put(index as i64, other, romeka).await;
    }
    let blocks = page.now().await;
    assert_eq!(html_of(&blocks[0]), words);
    assert_eq!(blocks[0]["o:layout_data"]["romeka"]["v"], 2);
    assert_eq!(html_of(&blocks[1]), "");
    assert_eq!(html_of(&blocks[2]), "");
    let unknown = &blocks[2]["o:layout_data"]["romeka"];
    assert_eq!(
        (&unknown["v"], &unknown["settings"]),
        (&json!(3), &json!({"keep": 1}))
    );
    for block in &blocks[3..] {
        assert_eq!(
            block["o:data"]["html"], other,
            "no save of this product made it"
        );
    }
}

/// More item types than one statement of the database takes.
fn refused_query() -> String {
    ["resource_template_id[]=1"; 40_000].join("&")
}
