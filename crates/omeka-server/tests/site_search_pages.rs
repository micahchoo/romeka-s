//! The pages of a cross-site list, `/s/:site/cross-site-search/items` and its
//! `item-sets` sibling: which rows each page shows, the total beside them, and
//! what a page costs in database queries, there and on a site's item browse.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};

use axum::http::StatusCode;
use common::{get, router, send, site_pool};
use omeka_db::repos::{ItemRepo, MediaRepo};
use omeka_db::rows::{NewItem, NewMedia, NewResource};
use sqlx::SqlitePool;
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

/// Statements sqlx has reported, over the whole process.
static QUERIES: AtomicUsize = AtomicUsize::new(0);
/// The counter is process-wide, so the tests in this file run one at a time.
static GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct QueryCounter;

impl<S: tracing::Subscriber> Layer<S> for QueryCounter {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() == "sqlx::query" {
            QUERIES.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Count from here on. The first caller installs the counter for the process.
fn install_counter() {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        tracing::subscriber::set_global_default(tracing_subscriber::registry().with(QueryCounter))
            .unwrap();
    });
}

/// Add public items `Plate <from>` to `Plate <to>` to the seeded site. A later
/// number is a later creation, so the default order (newest first) lists them
/// from `to` down, before the seeded item.
async fn plates(pool: &SqlitePool, from: u32, to: u32) {
    for number in from..=to {
        let row = ItemRepo::new(pool)
            .create(&NewItem {
                resource: NewResource {
                    title: Some(format!("Plate {number:02}")),
                    is_public: true,
                    ..NewResource::default()
                },
                primary_media_id: None,
            })
            .await
            .unwrap();
        let id = i64::try_from(row.id().0).unwrap();
        sqlx::query("UPDATE resource SET created = ? WHERE id = ?")
            .bind(format!("2090-01-01 00:00:{number:02}"))
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO item_site (item_id, site_id) SELECT ?, id FROM site LIMIT 1")
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
    }
}

/// The titles a cross-site list prints, in order.
fn titles(body: &str) -> Vec<&str> {
    body.split("class=\"result-title\">")
        .skip(1)
        .filter(|part| !part.starts_with('<'))
        .map(|part| part.split('<').next().unwrap())
        .collect()
}

#[tokio::test]
async fn a_later_page_shows_its_own_rows_and_the_whole_total() {
    let _gate = GATE.lock().await;
    let (pool, _seed) = site_pool().await;
    plates(&pool, 1, 11).await;
    let app = router(pool);

    let page = |query: &str| {
        let uri = format!("/s/museum/cross-site-search/items?{query}");
        let app = app.clone();
        async move { send(app, get(&uri, false)).await }
    };

    let second = page("per_page=5&page=2").await;
    assert_eq!(second.status, StatusCode::OK);
    assert_eq!(
        titles(&second.body),
        ["Plate 06", "Plate 05", "Plate 04", "Plate 03", "Plate 02"]
    );
    assert!(
        second.body.contains("12 results · page 2 of 3"),
        "the total counts every match: {}",
        second.body
    );

    let last = page("per_page=5&page=3").await;
    assert_eq!(titles(&last.body), ["Plate 01", "A picture of a cat"]);

    // Past the end, and the largest numbers a request can name.
    for query in [
        "per_page=5&page=4".to_string(),
        format!("per_page=5&page={}", usize::MAX),
    ] {
        let past = page(&query).await;
        assert_eq!(past.status, StatusCode::OK, "{query}");
        assert!(titles(&past.body).is_empty(), "{query}: {}", past.body);
        assert!(
            past.body.contains("12 results"),
            "{query} keeps the total: {}",
            past.body
        );
    }
    let widest = page(&format!("per_page={0}&page={0}", usize::MAX)).await;
    assert_eq!(widest.status, StatusCode::OK);
    assert!(titles(&widest.body).is_empty(), "{}", widest.body);
    let everything = page(&format!("per_page={}", usize::MAX)).await;
    assert_eq!(titles(&everything.body).len(), 12);
}

#[tokio::test]
async fn an_item_set_page_past_the_end_is_empty() {
    let _gate = GATE.lock().await;
    let (pool, _seed) = site_pool().await;
    let app = router(pool);
    let uri = "/s/museum/cross-site-search/item-sets?per_page=1";

    let first = send(app.clone(), get(uri, false)).await;
    assert_eq!(titles(&first.body), ["Featured photographs"]);

    let past = send(app, get(&format!("{uri}&page={}", usize::MAX), false)).await;
    assert_eq!(past.status, StatusCode::OK);
    assert!(titles(&past.body).is_empty(), "{}", past.body);
}

/// Each listed item costs several queries, so a page must build only the items
/// it shows, however many match.
#[tokio::test]
async fn the_query_count_does_not_grow_with_the_matches() {
    let _gate = GATE.lock().await;
    install_counter();
    let (pool, _seed) = site_pool().await;
    let app = router(pool.clone());
    let count = || async {
        QUERIES.store(0, Ordering::Relaxed);
        let uri = "/s/museum/cross-site-search/items?per_page=5";
        let answer = send(app.clone(), get(uri, false)).await;
        assert_eq!(titles(&answer.body).len(), 5, "{}", answer.body);
        QUERIES.load(Ordering::Relaxed)
    };

    plates(&pool, 1, 10).await;
    let few = count().await;
    plates(&pool, 11, 40).await;
    let many = count().await;

    assert!(few > 0, "the counter sees the queries");
    assert_eq!(
        few, many,
        "a page of 5 ran {few} queries at 11 matches and {many} at 41"
    );
}

/// A card shows no embed, so an item's further files must cost a browse
/// nothing: the player, the captions and the notes belong to the item's page.
#[tokio::test]
async fn a_browse_costs_the_same_however_many_files_an_item_has() {
    let _gate = GATE.lock().await;
    install_counter();
    let (pool, seed) = site_pool().await;
    let app = router(pool.clone());
    let count = |files: usize| {
        let app = app.clone();
        async move {
            QUERIES.store(0, Ordering::Relaxed);
            let answer = send(app, get("/s/museum/item", false)).await;
            let queries = QUERIES.load(Ordering::Relaxed);
            assert!(
                answer.body.contains(&format!("{files} files")),
                "{}",
                answer.body
            );
            queries
        }
    };
    let add_files = |number: usize| {
        let pool = pool.clone();
        async move {
            for _ in 0..number {
                MediaRepo::new(&pool)
                    .create(&NewMedia {
                        resource: NewResource {
                            is_public: true,
                            ..NewResource::default()
                        },
                        item_id: seed.item,
                        ingester: "upload".to_string(),
                        renderer: "file".to_string(),
                        data: None,
                        source: None,
                        media_type: Some("image/jpeg".to_string()),
                        storage_id: None,
                        extension: None,
                        sha256: None,
                        size: None,
                        has_original: false,
                        has_thumbnails: false,
                        position: None,
                        lang: None,
                        alt_text: None,
                    })
                    .await
                    .unwrap();
            }
        }
    };

    add_files(1).await;
    let few = count(2).await;
    add_files(6).await;
    let many = count(8).await;
    assert!(few > 0, "the counter sees the queries");
    assert_eq!(
        few, many,
        "a browse ran {few} queries at 2 files and {many} at 8"
    );
}

/// The value of `name="..."` in one tag.
fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let start = tag.find(&format!(" {name}=\""))? + name.len() + 3;
    tag[start..].split('"').next()
}

/// What a browser sends for the advanced form in `body`: each named control with its value, where a
/// select with no chosen option sends its first. `chosen` replaces the values of the controls it
/// names.
fn submission(body: &str, chosen: &[(&str, String)]) -> String {
    let form = body.split("<form id=\"advanced-search\"").nth(1).unwrap();
    let form = form.split("</form>").next().unwrap();
    let mut pairs = Vec::new();
    for part in form.split('<').skip(1) {
        let Some(name) = attribute(part, "name") else {
            continue;
        };
        let own = if part.starts_with("select") {
            let options = form.split(part).nth(1).unwrap();
            let options = options.split("</select>").next().unwrap();
            let option = options
                .split("<option")
                .skip(1)
                .find(|option| option.contains("selected"))
                .or_else(|| options.split("<option").nth(1));
            option.and_then(|option| attribute(option, "value"))
        } else {
            attribute(part, "value")
        };
        let value = chosen
            .iter()
            .find(|(wanted, _)| *wanted == name)
            .map_or(own.unwrap_or(""), |(_, value)| value);
        pairs.push(format!("{name}={value}"));
    }
    for (name, _) in chosen {
        assert!(
            pairs
                .iter()
                .any(|pair| pair.starts_with(&format!("{name}="))),
            "no {name}: {form}"
        );
    }
    pairs.join("&")
}

/// The form works as it is sent, with no script: an untouched form is the whole list in the site's
/// order, and each choice narrows it, on the site and across sites.
#[tokio::test]
async fn the_advanced_form_finds_what_its_fields_say() {
    let _gate = GATE.lock().await;
    let (pool, seed) = site_pool().await;
    plates(&pool, 1, 4).await;
    let app = router(pool);
    let read = |uri: String| {
        let app = app.clone();
        async move { send(app, get(&uri, false)).await }
    };
    let plates = ["Plate 04", "Plate 03", "Plate 02", "Plate 01"];
    let cat = ["A picture of a cat"];
    let all: Vec<&str> = plates.iter().chain(&cat).copied().collect();
    let (class, set) = (seed.class.0.to_string(), seed.item_set.0.to_string());
    for (form, list) in [
        ("/s/museum/item/search", "/s/museum/item"),
        (
            "/s/museum/cross-site-search/items-advanced",
            "/s/museum/cross-site-search/items",
        ),
    ] {
        let blank = read(form.to_string()).await.body;
        for (chosen, wanted) in [
            (vec![], &all[..]),
            (vec![("resource_class_id[]", class.clone())], &cat[..]),
            (vec![("item_set_id[]", set.clone())], &cat[..]),
            (vec![("not_item_set_id[]", set.clone())], &plates[..]),
            (vec![("has_media", "1".to_string())], &cat[..]),
            (
                vec![
                    ("property[0][type]", "sw".to_string()),
                    ("property[0][text]", "A pic".to_string()),
                ],
                &cat[..],
            ),
        ] {
            let query = submission(&blank, &chosen).replace(' ', "%20");
            let answer = read(format!("{list}?{query}")).await;
            let found: Vec<&str> = all
                .iter()
                .copied()
                .filter(|title| answer.body.contains(&format!(">{title}<")))
                .collect();
            assert_eq!(found, wanted, "{list}?{query}");
            let places: Vec<_> = wanted
                .iter()
                .map(|title| answer.body.find(&format!(">{title}<")))
                .collect();
            assert!(places.is_sorted(), "{list}?{query}: the site's own order");
            // The way back to the form keeps the choices, and adds none.
            let again = read(format!("{form}?{query}")).await.body;
            assert_eq!(submission(&again, &[]).replace(' ', "%20"), query, "{form}");
        }
    }
}

#[tokio::test]
async fn a_browse_page_always_searches_its_own_site() {
    let _gate = GATE.lock().await;
    let (pool, _seed) = site_pool().await;
    plates(&pool, 1, 2).await;
    let app = router(pool);
    for query in ["site_id=999", "in_sites=0"] {
        for list in ["item", "cross-site-search/items"] {
            let answer = send(
                app.clone(),
                get(&format!("/s/museum/{list}?{query}"), false),
            )
            .await;
            assert!(answer.body.contains("Plate 01"), "{list}?{query}");
        }
    }
}
