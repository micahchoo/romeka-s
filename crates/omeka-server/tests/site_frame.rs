//! The frame around every page of a public site: its logo, banner and Home link, and what they
//! cost in database queries.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Seed, append_key, get, json_request, router, send, site_pool};
use omeka_db::ids::SiteId;
use omeka_db::repos::{AssetRepo, SiteSettingRepo};
use omeka_db::rows::NewAsset;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

static STATEMENTS: AtomicUsize = AtomicUsize::new(0);
/// The counter is process-wide, so the tests in this file run one at a time.
static GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct StatementCounter;

impl<S: tracing::Subscriber> Layer<S> for StatementCounter {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() == "sqlx::query" {
            STATEMENTS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The seeded site with an empty menu, so its root shows its own index.
async fn without_a_menu() -> (SqlitePool, Seed) {
    let (pool, seed) = site_pool().await;
    sqlx::query("UPDATE site SET navigation = '[]', homepage_id = NULL")
        .execute(&pool)
        .await
        .unwrap();
    (pool, seed)
}

async fn picture(pool: &SqlitePool, name: &str) -> u64 {
    let asset = NewAsset {
        owner_id: None,
        name: format!("{name}.png"),
        media_type: "image/png".to_string(),
        storage_id: name.to_string(),
        extension: Some("png".to_string()),
        alt_text: None,
    };
    AssetRepo::new(pool).create(&asset).await.unwrap().id.0
}

async fn set(pool: &SqlitePool, seed: &Seed, key: &str, value: Value) {
    let site = SiteId::from(seed.site);
    let settings = SiteSettingRepo::new(pool);
    settings.set(site, key, &value).await.unwrap();
}

/// Every kind of page a site answers with, and its status.
fn pages(seed: &Seed) -> Vec<(String, StatusCode)> {
    let too_many: String = (0..41)
        .map(|n| format!("&property[{n}][property]=1&property[{n}][type]=eq&property[{n}][text]=a"))
        .collect();
    let mut pages: Vec<(String, StatusCode)> = [
        "",
        "/page/welcome",
        "/page",
        "/item",
        "/item-set",
        "/item/search",
        "/item-set/search",
        "/index/search?fulltext_search=a",
        "/cross-site-search?fulltext_search=a",
    ]
    .map(|path| (path.to_string(), StatusCode::OK))
    .into();
    pages.extend([
        (format!("/item/{}", seed.item.0), StatusCode::OK),
        (format!("/item-set/{}", seed.item_set.0), StatusCode::OK),
        (format!("/media/{}", seed.media.0), StatusCode::OK),
        ("/item/999999".to_string(), StatusCode::NOT_FOUND),
        (format!("/item?{too_many}"), StatusCode::BAD_REQUEST),
    ]);
    pages
        .into_iter()
        .map(|(path, status)| (format!("/s/museum{path}"), status))
        .collect()
}

#[tokio::test]
async fn every_page_of_a_site_shows_its_logo_and_banner() {
    let _gate = GATE.lock().await;
    let (pool, seed) = without_a_menu().await;
    let (logo, banner) = (picture(&pool, "mark").await, picture(&pool, "front").await);
    let theme = json!({ "logo": logo, "banner": banner });
    set(&pool, &seed, "theme_settings_default", theme).await;
    let app = router(pool);

    let mut without = Vec::new();
    for (path, status) in pages(&seed) {
        let page = send(app.clone(), get(&path, false)).await;
        assert_eq!(page.status, status, "{path}: {}", page.body);
        for shown in [
            "<a class=\"site-logo\" href=\"/s/museum\"><img src=\"http://localhost/files/asset/mark.png\"",
            "<img class=\"site-banner-image\" src=\"http://localhost/files/asset/front.png\"",
        ] {
            if !page.body.contains(shown) {
                without.push((path.clone(), shown));
            }
        }
    }
    assert!(without.is_empty(), "{without:#?}");
}

#[tokio::test]
async fn a_preview_of_an_item_shows_the_logo_of_the_draft() {
    let _gate = GATE.lock().await;
    let (pool, seed) = without_a_menu().await;
    let (stored, draft) = (picture(&pool, "mark").await, picture(&pool, "newer").await);
    set(
        &pool,
        &seed,
        "theme_settings_default",
        json!({ "logo": stored }),
    )
    .await;
    let body = json!({
        "resource_page": { "kind": "items", "id": seed.item.0 },
        "o:theme_settings": { "logo": draft },
    });
    let request = json_request("POST", &append_key("/s/museum/preview"), &body.to_string());
    let page = send(router(pool), request).await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    assert!(
        page.body.contains("/files/asset/newer.png"),
        "{}",
        page.body
    );
    assert!(
        !page.body.contains("/files/asset/mark.png"),
        "{}",
        page.body
    );
}

#[tokio::test]
async fn the_home_link_is_current_only_on_the_sites_own_index() {
    let _gate = GATE.lock().await;
    let (pool, seed) = without_a_menu().await;
    let app = router(pool);

    let mut current = Vec::new();
    for (path, _) in pages(&seed) {
        let page = send(app.clone(), get(&path, false)).await;
        let (_, menu) = page.body.split_once("id=\"top-nav-contents\">").unwrap();
        let (menu, _) = menu.split_once("</ul>").unwrap();
        assert!(menu.contains(">Home</a>"), "{path}: {menu}");
        if menu.contains("aria-current=\"page\"") || menu.contains("current\"") {
            current.push(path);
        }
    }
    assert_eq!(current, ["/s/museum"]);
}

#[tokio::test]
async fn a_logo_a_banner_and_a_favicon_cost_a_list_one_statement() {
    let _gate = GATE.lock().await;
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(StatementCounter))
        .unwrap();
    let (pool, seed) = without_a_menu().await;
    let app = router(pool.clone());
    let cost = async || {
        STATEMENTS.store(0, Ordering::Relaxed);
        let page = send(app.clone(), get("/s/museum/item", false)).await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.body);
        (STATEMENTS.load(Ordering::Relaxed), page.body)
    };
    set(&pool, &seed, "theme_settings_default", json!({})).await;
    let (bare, _) = cost().await;
    assert!(bare > 0, "the counter saw no query");

    let logo = picture(&pool, "mark").await;
    set(
        &pool,
        &seed,
        "theme_settings_default",
        json!({ "logo": logo }),
    )
    .await;
    let (with_logo, body) = cost().await;
    assert!(body.contains("/files/asset/mark.png"), "{body}");
    assert_eq!(with_logo, bare + 1);

    let banner = picture(&pool, "front").await;
    let favicon = picture(&pool, "icon").await;
    let theme = json!({ "logo": logo, "banner": banner });
    set(&pool, &seed, "theme_settings_default", theme).await;
    set(&pool, &seed, "favicon", json!(favicon.to_string())).await;
    let (with_all, body) = cost().await;
    for name in ["mark", "front", "icon"] {
        assert!(body.contains(&format!("/files/asset/{name}.png")), "{body}");
    }
    assert_eq!(with_all, bare + 1);
}

#[tokio::test]
async fn a_browser_that_holds_a_list_gets_it_again_when_the_logo_changed() {
    let _gate = GATE.lock().await;
    let (pool, seed) = without_a_menu().await;
    let app = router(pool.clone());
    let ask = async |held: &str| {
        let request = Request::get("/s/museum/item").header("if-none-match", held);
        send(app.clone(), request.body(Body::empty()).unwrap()).await
    };
    let first = picture(&pool, "mark").await;
    let second = picture(&pool, "newer").await;
    set(
        &pool,
        &seed,
        "theme_settings_default",
        json!({ "logo": first }),
    )
    .await;
    let page = ask("\"none\"").await;
    let held = page.headers["etag"].to_str().unwrap().to_string();
    assert_eq!(ask(&held).await.status, StatusCode::NOT_MODIFIED);

    set(
        &pool,
        &seed,
        "theme_settings_default",
        json!({ "logo": second }),
    )
    .await;
    let page = ask(&held).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.body.contains("/files/asset/newer.png"),
        "{}",
        page.body
    );
}
