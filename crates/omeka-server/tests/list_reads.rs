//! A list reads the rows it shows, not every row it matches.
//!
//! A browse and an item list by site or date are cut by the database. A fulltext search reads the
//! rows its hits name, and a list by id the rows its ids name. A list of pages reads what all their
//! blocks show together.
//!
//! The index answers first, so a search with no hit reads no list row and a search with a few
//! reads those. What a search answers does not change: the named ids, a property row joined with
//! `or`, the order and the total are the ones `Module::searchFulltext` gives.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::atomic::{AtomicU64, Ordering};

use axum::http::StatusCode;
use common::{append_key, get, header, json_request, request, router, send, site_pool};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

/// Rows sqlx has reported, over the whole process.
static ROWS: AtomicU64 = AtomicU64::new(0);
/// Statements sqlx has reported, over the whole process.
static STATEMENTS: AtomicU64 = AtomicU64::new(0);
/// The counters are process-wide, so the tests in this file run one at a time.
static GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct RowCounter;

struct RowsReturned;

impl Visit for RowsReturned {
    fn record_u64(&mut self, field: &Field, value: u64) {
        if field.name() == "rows_returned" {
            ROWS.fetch_add(value, Ordering::Relaxed);
        }
    }

    fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}
}

impl<S: tracing::Subscriber> Layer<S> for RowCounter {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() == "sqlx::query" {
            STATEMENTS.fetch_add(1, Ordering::Relaxed);
            event.record(&mut RowsReturned);
        }
    }
}

/// Count from here on. The first caller installs the counter for the process.
fn install_counter() {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        tracing::subscriber::set_global_default(tracing_subscriber::registry().with(RowCounter))
            .unwrap();
    });
}

/// Add public items `from..=to` to the seeded site, each with one media of the same number plus
/// 500,000, and index the text of both.
async fn shelve(pool: &SqlitePool, from: i64, to: i64, text: &str) {
    let numbers = format!(
        "WITH RECURSIVE n(id) AS (SELECT {from} UNION ALL SELECT id + 1 FROM n WHERE id < {to}) "
    );
    let media = "id + 500000";
    for statement in [
        "INSERT INTO resource (id, title, is_public, created, resource_type) \
         SELECT id, 'Plate ' || id, 1, '2026-01-01 00:00:00', 'Omeka\\Entity\\Item' FROM n"
            .to_string(),
        "INSERT INTO item (id) SELECT id FROM n".to_string(),
        "INSERT INTO item_site (item_id, site_id) \
         SELECT id, (SELECT MIN(id) FROM site) FROM n"
            .to_string(),
        format!(
            "INSERT INTO resource (id, title, is_public, created, resource_type) \
             SELECT {media}, 'Scan ' || id, 1, '2026-01-01 00:00:00', 'Omeka\\Entity\\Media' FROM n"
        ),
        format!(
            "INSERT INTO media (id, item_id, ingester, renderer, has_original, has_thumbnails) \
             SELECT {media}, id, 'upload', 'file', 0, 0 FROM n"
        ),
        format!(
            "INSERT INTO fulltext_search (id, resource, is_public, title, text) \
             SELECT id, 'items', 1, 'Plate', '{text}' FROM n"
        ),
        format!(
            "INSERT INTO fulltext_search (id, resource, is_public, title, text) \
             SELECT {media}, 'media', 1, 'Scan', '{text}' FROM n"
        ),
    ] {
        // `WITH` leads the statement; SQLite takes it before an `INSERT`.
        sqlx::query(sqlx::AssertSqlSafe(format!("{numbers}{statement}")))
            .execute(pool)
            .await
            .unwrap();
    }
}

/// The rows one request reads. Asked twice, so what the first request caches is not counted.
async fn rows_read(pool: &SqlitePool, uri: &str) -> u64 {
    let app = router(pool.clone());
    for last in [false, true] {
        ROWS.store(0, Ordering::Relaxed);
        let answer = send(app.clone(), get(uri, false)).await;
        assert_eq!(answer.status, StatusCode::OK, "{uri}: {}", answer.body);
        if last {
            break;
        }
    }
    ROWS.load(Ordering::Relaxed)
}

#[tokio::test]
async fn a_fulltext_search_reads_as_many_rows_as_it_has_hits() {
    let _gate = GATE.lock().await;
    install_counter();
    let (pool, _) = site_pool().await;
    shelve(&pool, 1001, 1003, "bronze").await;
    let uris = [
        "/api/items?fulltext_search=nosuchword",
        "/api/items?fulltext_search=bronze",
        "/api/items?fulltext_search=bronze&sort_by=created",
        "/api/media?fulltext_search=nosuchword",
        "/api/media?fulltext_search=bronze",
        "/s/museum/item?fulltext_search=nosuchword",
        "/s/museum/item?fulltext_search=bronze",
        "/s/museum/index/search?fulltext_search=nosuchword",
    ];
    let mut before = Vec::new();
    for uri in uris {
        before.push(rows_read(&pool, uri).await);
    }
    shelve(&pool, 2001, 2200, "pewter").await;
    for (uri, before) in uris.into_iter().zip(before) {
        assert_eq!(rows_read(&pool, uri).await, before, "{uri}");
    }
}

/// The page editor asks for the media of its blocks by id. The Items screen downloads the ticked
/// items as CSV, in the order on the screen.
#[tokio::test]
async fn a_list_by_id_reads_the_rows_it_names_however_long_the_list_is() {
    let _gate = GATE.lock().await;
    install_counter();
    let (pool, _) = site_pool().await;
    shelve(&pool, 1001, 1003, "bronze").await;
    let uris = [
        "/api/media?id=501001,501003",
        "/api/media?id[]=501001&id[]=501003&is_public=1&sort_by=title",
        "/api/items?id=1001,1003&sort_by=title&sort_order=desc",
        "/api/romeka/items.csv?id=1001,1003",
    ];
    let mut before = Vec::new();
    for uri in uris {
        before.push(rows_read(&pool, uri).await);
    }
    shelve(&pool, 2001, 2200, "pewter").await;
    for (uri, before) in uris.into_iter().zip(before) {
        assert_eq!(rows_read(&pool, uri).await, before, "{uri}");
    }
}

/// A browse, a preview's search and an item list by site or date are cut by the database.
#[tokio::test]
async fn a_list_page_reads_as_many_rows_however_long_the_list_is() {
    let _gate = GATE.lock().await;
    install_counter();
    let (pool, _) = site_pool().await;
    shelve(&pool, 1001, 1030, "bronze").await;
    // A page whose block previews the newest items.
    let page = json!({
        "o:site": { "o:id": 1 },
        "o:title": "Newest",
        "o:slug": "newest",
        "o:is_public": true,
        "o:block": [{
            "o:layout": "browsePreview",
            "o:data": { "resource_type": "items", "query": "", "limit": 5 },
        }],
    });
    let uri = append_key("/api/site_pages");
    let made = send(
        router(pool.clone()),
        json_request("POST", &uri, &page.to_string()),
    )
    .await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.body);
    let uris = [
        "/s/museum/page/newest",
        "/s/museum/item?per_page=5",
        "/s/museum/item?per_page=5&sort_by=modified&sort_order=asc",
        "/s/museum/cross-site-search/items?per_page=5",
        "/api/items?per_page=5&site_id=1",
        "/api/items?per_page=5&sort_by=created",
        "/api/items?per_page=5&sort_by=modified&sort_order=desc",
    ];
    let mut before = Vec::new();
    for uri in uris {
        before.push(rows_read(&pool, uri).await);
    }
    // Newer items stand on the newest page, and each has as much to print as the ones before.
    shelve(&pool, 2001, 2200, "bronze").await;
    for (uri, before) in uris.into_iter().zip(before) {
        assert_eq!(rows_read(&pool, uri).await, before, "{uri}");
    }
}

/// The item ids a browse page links, in order.
fn browsed(body: &str) -> Vec<u64> {
    let mut ids: Vec<u64> = body
        .split("href=\"/s/museum/item/")
        .skip(1)
        .filter_map(|rest| rest.split('"').next().unwrap().parse().ok())
        .collect();
    ids.dedup();
    ids
}

/// A browse lists a private item to its owner alone, and items of one time by id, newest first.
#[tokio::test]
async fn a_browse_page_keeps_the_caller_s_visibility_and_the_id_tie() {
    let _gate = GATE.lock().await;
    let (pool, _) = site_pool().await;
    shelve(&pool, 1001, 1004, "bronze").await;
    let author = common::caller(&pool, "author").await;
    let password = "browse-pass-1";
    for (sql, value) in [
        (
            "UPDATE user SET password_hash = ? WHERE email = 'author@example.com'",
            bcrypt::hash(password, 4).unwrap(),
        ),
        (
            "UPDATE resource SET is_public = 0, owner_id = CAST(? AS INTEGER) WHERE id = 1003",
            author.id.0.to_string(),
        ),
    ] {
        sqlx::query(sql).bind(value).execute(&pool).await.unwrap();
    }
    let app = router(pool.clone());
    let cookie = common::login_cookie(app.clone(), "author@example.com", password).await;
    let uri = "/s/museum/item?id[]=1001&id[]=1002&id[]=1003&id[]=1004&per_page=2";
    for (request, first, second) in [
        (get(uri, false), vec![1004, 1002], vec![1001]),
        (
            common::get_cookie(uri, &cookie),
            vec![1004, 1003],
            vec![1002, 1001],
        ),
    ] {
        let signed_in = request.headers().contains_key("cookie");
        assert_eq!(browsed(&send(app.clone(), request).await.body), first);
        let next = format!("{uri}&page=2");
        let next = if signed_in {
            common::get_cookie(&next, &cookie)
        } else {
            get(&next, false)
        };
        assert_eq!(browsed(&send(app.clone(), next).await.body), second);
    }
}

/// The words and numbers of a browse page's paging links, which follow from the total.
fn pager(body: &str) -> Vec<String> {
    let Some((_, nav)) = body.split_once("<nav class=\"pagination\">") else {
        return Vec::new();
    };
    let nav = nav.split("</nav>").next().unwrap();
    nav.split('<')
        .filter_map(|part| part.split_once('>'))
        .map(|(_, text)| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .collect()
}

/// The database and the server cut the same pages: a property row every item passes, joined with
/// `or`, sends a browse to the path that reads the list whole.
#[tokio::test]
async fn a_browse_page_is_the_same_cut_by_the_database_or_in_memory() {
    let _gate = GATE.lock().await;
    let (pool, _) = site_pool().await;
    shelve(&pool, 1001, 1012, "bronze").await;
    let author = common::caller(&pool, "author").await;
    let password = "browse-pass-1";
    let hash = bcrypt::hash(password, 4).unwrap();
    let owner = author.id.0;
    for sql in [
        format!("UPDATE user SET password_hash = '{hash}' WHERE id = {owner}"),
        // Every fourth item is private, and every eighth is the author's.
        format!(
            "UPDATE resource SET is_public = 0, \
             owner_id = CASE WHEN id % 8 = 0 THEN {owner} END \
             WHERE id BETWEEN 1001 AND 1012 AND id % 4 = 0"
        ),
        // Items share a time in pairs, and some were never changed.
        "UPDATE resource SET created = '2026-01-0' || (1 + (id / 2) % 3) || ' 00:00:00', \
         modified = CASE WHEN id % 3 > 0 THEN '2026-02-0' || (1 + (id / 2) % 2) || ' 00:00:00' END \
         WHERE id BETWEEN 1001 AND 1012"
            .to_string(),
        "INSERT INTO site (id, slug, theme, title, navigation, item_pool, created, is_public) \
         VALUES (77, 'annex', 'default', 'Annex', '[]', '{}', '2026-01-01 00:00:00', 1)"
            .to_string(),
        "UPDATE item_site SET site_id = 77 WHERE item_id = 1001".to_string(),
        "INSERT INTO resource (id, title, is_public, created, resource_type) \
         VALUES (3001, 'Drawer', 0, '2026-01-01 00:00:00', 'Omeka\\Entity\\ItemSet')"
            .to_string(),
        "INSERT INTO item_set (id, is_open) VALUES (3001, 1)".to_string(),
        "INSERT INTO item_item_set (item_id, item_set_id) \
         SELECT id, 3001 FROM item WHERE id BETWEEN 1002 AND 1009"
            .to_string(),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&pool)
            .await
            .unwrap();
    }
    let app = router(pool.clone());
    let cookie = common::login_cookie(app.clone(), "author@example.com", password).await;
    let whole = "property[0][property]=&property[0][type]=ex\
                 &property[1][property]=&property[1][type]=nex&property[1][joiner]=or";
    let mut listed = Vec::new();
    for cookie in ["", cookie.as_str()] {
        for filter in [
            "",
            "&item_set_id=3001",
            "&not_item_set_id=3001",
            "&is_public=0",
            "&has_media=1",
            "&id[]=1001&id[]=1002&id[]=1004&id[]=1008",
            "&site_id=77",
        ] {
            for sort in [
                "",
                "&sort_by=created&sort_order=asc",
                "&sort_by=created&sort_order=desc",
                "&sort_by=modified&sort_order=asc",
                "&sort_by=modified&sort_order=desc",
                "&sort_by=id&sort_order=asc",
            ] {
                // The last of these stands past the end.
                for page in [1, 2, 3, 4, 9] {
                    let uri = format!("/s/museum/item?per_page=4&page={page}{filter}{sort}");
                    let mut answers = Vec::new();
                    for uri in [uri.clone(), format!("{uri}&{whole}")] {
                        let answer = send(app.clone(), common::get_cookie(&uri, cookie)).await;
                        assert_eq!(answer.status, StatusCode::OK, "{uri}: {}", answer.body);
                        answers.push((browsed(&answer.body), pager(&answer.body)));
                    }
                    assert_eq!(answers[0], answers[1], "{uri}");
                    if filter.is_empty() && sort.is_empty() {
                        listed.extend(answers.swap_remove(0).0);
                    }
                }
            }
        }
    }
    // 1001 stands on the other site, 1004 and 1012 are nobody's, 1008 is the author's.
    for (id, times) in [(1001, 0), (1002, 2), (1004, 0), (1008, 1), (1012, 0)] {
        let shown = listed.iter().filter(|shown| **shown == id).count();
        assert_eq!(shown, times, "{id}: {listed:?}");
    }
}

/// A request may name more ids than a statement has parameters.
#[tokio::test]
async fn a_browse_page_takes_a_long_list_of_ids() {
    let _gate = GATE.lock().await;
    let (pool, _) = site_pool().await;
    shelve(&pool, 1001, 1003, "bronze").await;
    let many = format!("id=1002{}", ",1".repeat(20_000));
    for path in ["/s/museum/item", "/api/items"] {
        let uri = format!("{path}?per_page=5&{many}");
        let answer = send(router(pool.clone()), get(&uri, false)).await;
        assert_eq!(answer.status, StatusCode::OK, "{path}: {}", answer.body);
        assert!(answer.body.contains("/1002\""), "{path}: {}", answer.body);
    }
}

/// The ids and the total a list answers to the administrator.
async fn listed(pool: &SqlitePool, path: &str) -> (Vec<u64>, String) {
    let answer = send(router(pool.clone()), request("GET", &append_key(path))).await;
    assert_eq!(answer.status, StatusCode::OK, "{path}: {}", answer.body);
    let ids = answer
        .json()
        .as_array()
        .unwrap()
        .iter()
        .map(|document| document["o:id"].as_u64().unwrap())
        .collect();
    let total = header(&answer, "omeka-s-total-results")
        .unwrap()
        .to_string();
    (ids, total)
}

#[tokio::test]
async fn named_ids_and_an_or_property_row_never_widen_a_fulltext_search() {
    let _gate = GATE.lock().await;
    let (pool, _) = site_pool().await;
    shelve(&pool, 1001, 1003, "bronze").await;
    shelve(&pool, 2001, 2003, "pewter").await;
    // No value on these items, so both rows keep every item and media.
    let either = "&property[0][property]=&property[0][type]=nex\
                  &property[1][property]=&property[1][type]=nex&property[1][joiner]=or";
    for (list, first) in [("items", 1001), ("media", 501_001)] {
        let search = format!("/api/{list}?fulltext_search=bronze");
        let all = (vec![first, first + 1, first + 2], "3".to_string());
        assert_eq!(listed(&pool, &search).await, all, "{list}");
        assert_eq!(listed(&pool, &format!("{search}{either}")).await, all);
        let hit = first + 1;
        let miss = first + 1000;
        for rows in ["", either] {
            assert_eq!(
                listed(&pool, &format!("{search}&id[]={hit}&id[]={miss}{rows}")).await,
                (vec![hit], "1".to_string()),
                "{list}{rows}"
            );
            assert_eq!(
                listed(&pool, &format!("{search}&id[]={miss}{rows}")).await,
                (vec![], "0".to_string()),
                "{list}{rows}"
            );
        }
    }

    // The public list reads its rows on a path of its own.
    for rows in ["", either] {
        let uri = format!("/s/museum/item?fulltext_search=bronze&id[]=1002&id[]=2002{rows}");
        let answer = send(router(pool.clone()), get(&uri, false)).await;
        assert_eq!(answer.status, StatusCode::OK, "{uri}: {}", answer.body);
        let shown: Vec<i64> = (1001..=1003)
            .chain(2001..=2003)
            .filter(|id| answer.body.contains(&format!("/s/museum/item/{id}\"")))
            .collect();
        assert_eq!(shown, vec![1002], "{uri}");
    }
}

/// A selector hands its ids to the database itself. The hits narrow those ids and never replace
/// them, or an action on two named items would reach every hit.
#[tokio::test]
async fn a_selector_with_ids_and_a_fulltext_search_takes_only_the_items_in_both() {
    let _gate = GATE.lock().await;
    let (pool, _) = site_pool().await;
    shelve(&pool, 1001, 1003, "bronze").await;
    shelve(&pool, 2001, 2003, "pewter").await;
    let site: i64 = sqlx::query_scalar("SELECT MIN(id) FROM site")
        .fetch_one(&pool)
        .await
        .unwrap();
    for (ids, matched) in [(json!([1002, 2002]), 1), (json!([2002]), 0)] {
        let body = json!({
            "action": "remove",
            "query": { "fulltext_search": "bronze", "id": ids },
            "dry_run": true,
        });
        let uri = append_key(&format!("/api/sites/{site}/items"));
        let answer = send(
            router(pool.clone()),
            json_request("POST", &uri, &body.to_string()),
        )
        .await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        assert_eq!(answer.json()["matched"], matched, "{body}");
    }
}

/// More hits than one statement names: the list is read whole, and answers the same.
#[tokio::test]
async fn a_search_with_more_hits_than_a_statement_names_counts_every_hit() {
    let _gate = GATE.lock().await;
    let (pool, _) = site_pool().await;
    shelve(&pool, 1001, 2000, "bronze").await;
    let search = "/api/items?fulltext_search=bronze&per_page=2&sort_by=id&sort_order=desc";
    assert_eq!(
        listed(&pool, search).await,
        (vec![2000, 1999], "1000".to_string())
    );
    shelve(&pool, 2001, 2002, "bronze").await;
    assert_eq!(
        listed(&pool, search).await,
        (vec![2002, 2001], "1002".to_string())
    );

    // The request names every hit but the last, which is still more than one statement names.
    let named = |from: i64| -> String {
        (from..=from + 1000)
            .map(|id| format!("&id[]={id}"))
            .collect()
    };
    assert_eq!(
        listed(&pool, &format!("{search}{}", named(1001))).await,
        (vec![2001, 2000], "1001".to_string())
    );
    let media = search.replace("items", "media");
    assert_eq!(
        listed(&pool, &format!("{media}{}", named(501_001))).await,
        (vec![502_001, 502_000], "1001".to_string())
    );
    let uri = format!(
        "/s/museum/item?fulltext_search=bronze&sort_by=id&sort_order=desc{}",
        named(1001)
    );
    let answer = send(router(pool.clone()), get(&uri, false)).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert!(answer.body.contains("/s/museum/item/2001\""));
    assert!(!answer.body.contains("/s/museum/item/2002\""));
}

/// The file holds the items' values, so it reads neither their media nor the records that link to
/// them.
#[tokio::test]
async fn the_items_csv_reads_no_media_and_no_records_that_link_to_the_items() {
    let _gate = GATE.lock().await;
    install_counter();
    let (pool, _) = site_pool().await;
    shelve(&pool, 1001, 1001, "bronze").await;
    let uri = "/api/romeka/items.csv?id=1001";
    let before = rows_read(&pool, uri).await;
    // Forty more media of the item, each with a value that names the item.
    let numbers = "WITH RECURSIVE n(id) AS (SELECT 700001 UNION ALL SELECT id + 1 FROM n \
                   WHERE id < 700040) ";
    for statement in [
        "INSERT INTO resource (id, title, is_public, created, resource_type) \
         SELECT id, 'Scan', 1, '2026-01-01 00:00:00', 'Omeka\\Entity\\Media' FROM n",
        "INSERT INTO media (id, item_id, ingester, renderer, has_original, has_thumbnails) \
         SELECT id, 1001, 'upload', 'file', 0, 0 FROM n",
        "INSERT INTO value (resource_id, property_id, type, value_resource_id, is_public) \
         SELECT id, (SELECT MIN(id) FROM property), 'resource:item', 1001, 1 FROM n",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(format!("{numbers}{statement}")))
            .execute(&pool)
            .await
            .unwrap();
    }
    assert_eq!(rows_read(&pool, uri).await, before);
}

/// Public pages `from..=to`, each with a block of every kind that shows other records. Page `n`
/// shows the items `2n - 1` and `2n` of [`shelve`], their media, a picture of its own and the page
/// before it.
async fn write_pages(pool: &SqlitePool, from: u64, to: u64) {
    let site: i64 = sqlx::query_scalar("SELECT MIN(id) FROM site")
        .fetch_one(pool)
        .await
        .unwrap();
    let romeka = |block: &str, settings: Value| {
        json!({"o:layout": "html", "o:data": {},
               "o:layout_data": {"romeka": {"block": block, "v": 2, "settings": settings}}})
    };
    let app = router(pool.clone());
    let last = sqlx::query_scalar("SELECT MAX(id) FROM site_page").fetch_one(pool);
    let mut before: i64 = last.await.unwrap();
    for number in from..=to {
        let (first, second) = (10_000 + 2 * number - 1, 10_000 + 2 * number);
        let file = first + 500_000;
        sqlx::query(
            "INSERT INTO asset (id, name, media_type, storage_id, extension) \
             VALUES (?, 'Shelf', 'image/png', ?, 'png')",
        )
        .bind(i64::try_from(number).unwrap())
        .bind(format!("asset{number}"))
        .execute(pool)
        .await
        .unwrap();
        let body = json!({
            "o:site": {"o:id": site}, "o:is_public": true,
            "o:title": format!("Page {number}"), "o:slug": format!("page-{number}"),
            "o:block": [
                romeka("timeline", json!({"source": "items", "items": [first, second]})),
                romeka("quote", json!({"text": "Words", "item": second})),
                romeka("featuredItem", json!({"item": first})),
                romeka("map", json!({"source": "query", "query": "search=Plate 100"})),
                romeka("gallery", json!({"source": "media", "media": [
                    {"item": first, "media": file}, {"item": second},
                ]})),
                romeka("hero", json!({"heading": "Words",                     "background": number,
                    "cta_label": "Before", "cta_page": before})),
                {"o:layout": "iiifImage", "o:data": {},
                 "o:layout_data": {"romeka": {"block": "iiifImage", "v": 2,
                     "settings": {"source": "media", "media": file}}}},
            ],
        });
        let made = json_request("POST", &append_key("/api/site_pages"), &body.to_string());
        let made = send(app.clone(), made).await;
        assert_eq!(made.status, StatusCode::OK, "{}", made.body);
        before = made.json()["o:id"].as_i64().unwrap();
    }
}

/// Items and media that pages can show, with a file and a described picture each.
async fn shelve_pictures(pool: &SqlitePool, pages: i64) {
    shelve(pool, 10_001, 10_000 + 2 * pages, "plate").await;
    sqlx::raw_sql(
        "UPDATE media SET storage_id = 'file' || id, extension = 'jpg', has_original = 1, \
         has_thumbnails = 1, media_type = 'image/jpeg' WHERE id > 500000; \
         INSERT INTO setting (id, value) VALUES ('media_alt_text_property', '\"dcterms:title\"'); \
         INSERT INTO value (resource_id, property_id, type, value, is_public) \
         SELECT r.id, p.id, 'literal', r.title, 1 FROM resource r, property p \
         WHERE r.id > 10000 AND p.local_name = 'title'",
    )
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_list_of_pages_asks_as_many_statements_however_many_pages_it_has() {
    let _gate = GATE.lock().await;
    install_counter();
    let (pool, _) = site_pool().await;
    shelve_pictures(&pool, 20).await;
    let mut counts = Vec::new();
    for (from, to) in [(1, 1), (2, 5), (6, 20)] {
        write_pages(&pool, from, to).await;
        let uri = "/api/site_pages?per_page=100";
        rows_read(&pool, uri).await;
        let before = STATEMENTS.load(Ordering::Relaxed);
        let app = router(pool.clone());
        let answer = send(app, get(uri, false)).await;
        counts.push(STATEMENTS.load(Ordering::Relaxed) - before);
        let pages = answer.json();
        let pages = pages.as_array().unwrap().iter();
        let made = pages.filter(|page| page["o:slug"].as_str().unwrap().starts_with("page-"));
        let mut read = 0;
        for page in made {
            read += 1;
            let blocks = page["o:block"].as_array().unwrap();
            for (block, words) in blocks.iter().zip([
                "Plate 1",
                "Plate 1",
                "Plate 1",
                "",
                "alt=\"Scan 1",
                "asset",
                "",
            ]) {
                let html = block["o:data"]["html"].as_str().unwrap_or("");
                assert!(html.contains(words), "{words}: {block}");
            }
            assert!(blocks[5].to_string().contains("/page/"), "{}", blocks[5]);
            let address = blocks[6]["o:data"]["image_url"].as_str().unwrap();
            assert!(!address.is_empty(), "{}", blocks[6]);
        }
        assert_eq!(read, to);
    }
    assert_eq!(counts, [counts[0]; 3]);

    // One more for a query that no other block has.
    let map = json!({"block": "map", "v": 2,
        "settings": {"source": "query", "query": "search=Plate 1002"}});
    let block = json!({"o:layout": "html", "o:data": {}, "o:layout_data": {"romeka": map}});
    let body = json!({"o:site": {"o:id": 1}, "o:title": "Map", "o:slug": "map", "o:is_public": true,
                      "o:block": [block.clone(), block]});
    let made = json_request("POST", &append_key("/api/site_pages"), &body.to_string());
    let made = send(router(pool.clone()), made).await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.body);
    let uri = "/api/site_pages?per_page=100";
    rows_read(&pool, uri).await;
    let before = STATEMENTS.load(Ordering::Relaxed);
    send(router(pool.clone()), get(uri, false)).await;
    assert_eq!(STATEMENTS.load(Ordering::Relaxed) - before, counts[0] + 1);
}

/// The documents of a long list are made in groups of rows. A page of ordinary length is one group.
#[tokio::test]
async fn a_page_of_a_hundred_asks_as_many_statements_as_a_page_of_one() {
    let _gate = GATE.lock().await;
    install_counter();
    let (pool, _) = site_pool().await;
    shelve(&pool, 1001, 1100, "bronze").await;
    for kind in ["items", "media"] {
        let mut counts = Vec::new();
        for length in [1, 25, 100] {
            let uri = format!("/api/{kind}?per_page={length}");
            rows_read(&pool, &uri).await;
            let app = router(pool.clone());
            let before = STATEMENTS.load(Ordering::Relaxed);
            let answer = send(app, get(&uri, false)).await;
            counts.push(STATEMENTS.load(Ordering::Relaxed) - before);
            assert_eq!(answer.json().as_array().unwrap().len(), length, "{uri}");
        }
        assert_eq!(counts, [counts[0]; 3], "{kind}");
    }
}
