//! The records that link to an item, on its public page.
//!
//! The page reads them in groups, so its cost does not grow with each link. What it shows does not
//! change: a link per value in value order, each one only to a caller who may see the record.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::sync::atomic::{AtomicU64, Ordering};

use axum::http::StatusCode;
use common::{caller, get, get_cookie, login_cookie, router, send, site_pool};
use sqlx::SqlitePool;
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

static STATEMENTS: AtomicU64 = AtomicU64::new(0);
static ROWS: AtomicU64 = AtomicU64::new(0);
/// The counters are process-wide, so the tests in this file run one at a time.
static GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Counter;

struct RowsReturned;

impl Visit for RowsReturned {
    fn record_u64(&mut self, field: &Field, value: u64) {
        if field.name() == "rows_returned" {
            ROWS.fetch_add(value, Ordering::Relaxed);
        }
    }

    fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}
}

impl<S: tracing::Subscriber> Layer<S> for Counter {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() == "sqlx::query" {
            STATEMENTS.fetch_add(1, Ordering::Relaxed);
            event.record(&mut RowsReturned);
        }
    }
}

fn install_counter() {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        tracing::subscriber::set_global_default(tracing_subscriber::registry().with(Counter))
            .unwrap();
    });
}

/// The linked item's id, and the id its files start from.
const TARGET: i64 = 900;
const FILES: i64 = 1_000_000;

async fn run(pool: &SqlitePool, sql: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(pool)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

/// The first two properties by id, with their labels.
async fn properties(pool: &SqlitePool) -> Vec<(i64, String)> {
    sqlx::query_as("SELECT id, label FROM property ORDER BY id LIMIT 2")
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn record(pool: &SqlitePool, id: i64, kind: &str, title: &str, public: bool, owner: &str) {
    run(
        pool,
        &format!(
            "INSERT INTO resource (id, title, is_public, owner_id, created, resource_type) \
             VALUES ({id}, '{title}', {public}, (SELECT id FROM user WHERE email = '{owner}'), \
             '2026-01-01 00:00:00', 'Omeka\\Entity\\{kind}')"
        ),
    )
    .await;
}

async fn item(pool: &SqlitePool, id: i64, title: &str, public: bool, owner: &str) {
    record(pool, id, "Item", title, public, owner).await;
    run(pool, &format!("INSERT INTO item (id) VALUES ({id})")).await;
}

async fn media(pool: &SqlitePool, id: i64, item: i64, position: i64, public: bool, owner: &str) {
    record(pool, id, "Media", &format!("File {id}"), public, owner).await;
    run(
        pool,
        &format!(
            "INSERT INTO media (id, item_id, ingester, renderer, media_type, storage_id, \
             extension, has_original, has_thumbnails, position) \
             VALUES ({id}, {item}, 'upload', 'file', 'image/jpeg', 'stored{id}', 'jpg', 1, 1, \
             {position})"
        ),
    )
    .await;
}

async fn link(pool: &SqlitePool, from: i64, property: i64, public: bool) {
    run(
        pool,
        &format!(
            "INSERT INTO value (resource_id, property_id, value_resource_id, type, is_public) \
             VALUES ({from}, {property}, {TARGET}, 'resource', {public})"
        ),
    )
    .await;
}

/// Items `from..=to`, each with a link to the target and `files` files.
async fn linkers(pool: &SqlitePool, from: i64, to: i64, files: i64) {
    let property = properties(pool).await[0].0;
    let numbers = format!(
        "WITH RECURSIVE n(id) AS (SELECT {from} UNION ALL SELECT id + 1 FROM n WHERE id < {to}), \
         f(k) AS (SELECT 1 UNION ALL SELECT k + 1 FROM f WHERE k < {files}) "
    );
    let file = format!("{FILES} + id * 100 + k");
    run(
        pool,
        &format!(
            "{numbers} INSERT INTO resource (id, title, is_public, created, resource_type) \
             SELECT id, 'Letter ' || id, 1, '2026-01-01 00:00:00', 'Omeka\\Entity\\Item' FROM n; \
             {numbers} INSERT INTO item (id) SELECT id FROM n; \
             {numbers} INSERT INTO value (resource_id, property_id, value_resource_id, type, \
             is_public) SELECT id, {property}, {TARGET}, 'resource', 1 FROM n; \
             {numbers} INSERT INTO resource (id, title, is_public, created, resource_type) \
             SELECT {file}, 'Scan', 1, '2026-01-01 00:00:00', 'Omeka\\Entity\\Media' FROM n, f; \
             {numbers} INSERT INTO media (id, item_id, ingester, renderer, storage_id, position, \
             has_original, has_thumbnails) \
             SELECT {file}, id, 'upload', 'file', 'scan' || ({file}), k, 0, 1 FROM n, f"
        ),
    )
    .await;
}

/// The page's answer, and the statements and rows its second reading costs.
async fn cost(pool: &SqlitePool, uri: &str) -> (String, u64, u64) {
    let app = router(pool.clone());
    send(app.clone(), get(uri, false)).await;
    STATEMENTS.store(0, Ordering::Relaxed);
    ROWS.store(0, Ordering::Relaxed);
    let answer = send(app, get(uri, false)).await;
    assert_eq!(answer.status, StatusCode::OK, "{uri}: {}", answer.body);
    (
        answer.body,
        STATEMENTS.load(Ordering::Relaxed),
        ROWS.load(Ordering::Relaxed),
    )
}

/// The part of an item page that lists its linked records.
fn linked(body: &str) -> &str {
    body.split_once("<div id=\"linked-resources\">")
        .map_or("", |(_, rest)| rest.split("</table></div>").next().unwrap())
}

/// Every linked record's title, in page order, with the table captions between them.
fn listed(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in linked(body).split('<') {
        if let Some(caption) = part.strip_prefix("caption class=\"linked-resource-property\">") {
            out.push(format!("[{caption}]"));
        } else if let Some(name) = part.strip_prefix("span class=\"resource-name\">") {
            out.push(name.to_string());
        }
    }
    out
}

#[tokio::test]
async fn a_page_reads_its_linked_records_together() {
    let _gate = GATE.lock().await;
    install_counter();
    let (pool, _) = site_pool().await;
    item(&pool, TARGET, "Person", true, "").await;
    let uri = format!("/s/museum/item/{TARGET}");
    linkers(&pool, 1001, 1003, 2).await;
    let (_, few, few_rows) = cost(&pool, &uri).await;
    linkers(&pool, 1004, 1063, 20).await;
    let (body, many, many_rows) = cost(&pool, &uri).await;
    assert_eq!(listed(&body).len(), 1 + 63, "one caption and every link");
    assert_eq!(many, few, "60 more links cost no more statements");
    // A link costs its value, its record and one file, not the 20 files it has.
    assert!(
        many_rows - few_rows <= 60 * 4,
        "60 more links read {} more rows",
        many_rows - few_rows
    );
}

/// More links than one group holds: every one is listed, in value order.
#[tokio::test]
async fn a_page_lists_every_link_across_groups() {
    let _gate = GATE.lock().await;
    let (pool, _) = site_pool().await;
    item(&pool, TARGET, "Person", true, "").await;
    linkers(&pool, 1001, 1501, 1).await;
    // The first record links once more, after all the others.
    link(&pool, 1001, properties(&pool).await[0].0, true).await;
    let (body, _, _) = cost(&pool, &format!("/s/museum/item/{TARGET}")).await;
    let mut want: Vec<String> = (1001..=1501).map(|id| format!("Letter {id}")).collect();
    want.push("Letter 1001".to_string());
    assert_eq!(listed(&body)[1..], want);
    for id in [1001, 1500, 1501] {
        let file = FILES + id * 100 + 1;
        assert!(
            body.contains(&format!("scan{file}.jpg")),
            "the file of {id}"
        );
    }
}

#[tokio::test]
async fn a_linked_record_shows_only_to_callers_who_may_see_it() {
    let _gate = GATE.lock().await;
    let (pool, seed) = site_pool().await;
    let author = "author@example.com";
    let password = "linked-pass-1";
    let mut callers = vec![("visitor", None, false, false)];
    for (role, own, all) in [
        ("researcher", false, false),
        ("author", true, false),
        ("reviewer", false, true),
        ("editor", false, true),
        ("site_admin", false, true),
        ("global_admin", false, true),
    ] {
        caller(&pool, role).await;
        callers.push((role, Some(format!("{role}@example.com")), own, all));
    }
    sqlx::query("UPDATE user SET password_hash = ?")
        .bind(bcrypt::hash(password, 4).unwrap())
        .execute(&pool)
        .await
        .unwrap();
    run(
        &pool,
        "INSERT INTO property (vocabulary_id, local_name, label) \
         SELECT vocabulary_id, 'relation', 'Relation' FROM property LIMIT 1",
    )
    .await;
    let fields = properties(&pool).await;
    let (first, second) = (fields[0].0, fields[1].0);

    item(&pool, TARGET, "Person", true, "").await;
    // Public, with a private first file: a visitor is shown the second.
    item(&pool, 1001, "Open", true, author).await;
    media(&pool, 5001, 1001, 1, false, author).await;
    media(&pool, 5002, 1001, 2, true, author).await;
    // Private, and the author's own.
    item(&pool, 1002, "Owned", false, author).await;
    media(&pool, 5003, 1002, 1, true, author).await;
    // Private, and nobody's.
    item(&pool, 1003, "Nobodys", false, "").await;
    // The stored primary file is private: no other file stands in for it.
    item(&pool, 1004, "Primary", true, author).await;
    media(&pool, 5004, 1004, 1, true, author).await;
    media(&pool, 5005, 1004, 2, false, author).await;
    run(
        &pool,
        "UPDATE item SET primary_media_id = 5005 WHERE id = 1004",
    )
    .await;
    // The title comes from a private value: nobody is shown it on a site.
    item(&pool, 1005, "Secret", true, author).await;
    let title = "SELECT p.id FROM property p JOIN vocabulary v ON v.id = p.vocabulary_id \
                 WHERE v.prefix = 'dcterms' AND p.local_name = 'title'";
    run(
        &pool,
        &format!(
            "INSERT INTO value (resource_id, property_id, type, value, is_public) \
             VALUES (1005, ({title}), 'literal', 'Secret', 0)"
        ),
    )
    .await;
    record(&pool, 1006, "ItemSet", "Open set", true, author).await;
    record(&pool, 1007, "ItemSet", "Owned set", false, author).await;
    run(
        &pool,
        "INSERT INTO item_set (id, is_open) VALUES (1006, 1), (1007, 1)",
    )
    .await;
    // A stored primary file of another item is shown. An item's own thumbnail is not, an item set's is.
    item(&pool, 1008, "Borrower", true, author).await;
    run(
        &pool,
        "INSERT INTO asset (id, name, media_type, storage_id, extension) \
         VALUES (1, 'Cover', 'image/png', 'cover', 'png'); \
         UPDATE item SET primary_media_id = 5002 WHERE id = 1008; \
         UPDATE resource SET thumbnail_id = 1 WHERE id IN (1006, 1008)",
    )
    .await;
    // The stored primary file belongs to a private item: only who sees that item is shown it.
    item(&pool, 1009, "Lender", true, author).await;
    run(
        &pool,
        "UPDATE item SET primary_media_id = 5003 WHERE id = 1009",
    )
    .await;
    // Links in an order that is not the records' own; one record under two fields.
    for (from, property, public) in [
        (1005, first, true),
        (1001, first, true),
        (1002, first, true),
        (1003, first, true),
        (1004, first, true),
        (1008, first, true),
        (1009, first, true),
        (1004, second, false),
        (1001, second, true),
        (1007, second, true),
        (1006, second, true),
        (5001, second, true),
        (5002, second, true),
        (5003, second, true),
    ] {
        link(&pool, from, property, public).await;
    }
    // The other site leaves out the items and item sets it does not hold.
    run(
        &pool,
        &format!(
            "INSERT INTO site (id, slug, theme, title, navigation, item_pool, created, is_public) \
             VALUES (70, 'strict', 'default', 'Strict', '[]', '[]', '2026-01-01 00:00:00', 1); \
             INSERT INTO site_setting (id, site_id, value) \
             VALUES ('exclude_resources_not_in_site', 70, 'true'); \
             INSERT INTO item_site (item_id, site_id) VALUES (1001, 70), (1002, 70), \
             (1004, {site}); \
             INSERT INTO site_item_set (site_id, item_set_id, position) VALUES (70, 1007, 1)",
            site = seed.site
        ),
    )
    .await;

    let app = router(pool.clone());
    let caption =
        |kind: &str, field: usize| format!("[{kind} with &quot;{}: Person&quot;]", fields[field].1);
    for (name, email, own, all) in callers {
        let sees_owned = own || all;
        let cookie = match email {
            Some(email) => Some(login_cookie(app.clone(), &email, password).await),
            None => None,
        };
        for strict in [false, true] {
            let uri = format!(
                "/s/{}/item/{TARGET}",
                if strict { "strict" } else { "museum" }
            );
            let request = match &cookie {
                Some(cookie) => get_cookie(&uri, cookie),
                None => get(&uri, false),
            };
            let body = send(app.clone(), request).await.body;
            let mut want = vec![caption("Items", 0)];
            let mut add = |shown: bool, title: &str| {
                if shown {
                    want.push(title.to_string());
                }
            };
            add(!strict, "[Untitled]");
            add(true, "Open");
            add(sees_owned, "Owned");
            add(all && !strict, "Nobodys");
            add(!strict, "Primary");
            add(!strict, "Borrower");
            add(!strict, "Lender");
            add(true, &caption("Items", 1));
            add(true, "Open");
            add(sees_owned || !strict, &caption("Item sets", 1));
            add(sees_owned, "Owned set");
            add(!strict, "Open set");
            add(true, &caption("Media", 1));
            add(sees_owned, "File 5001");
            add(true, "File 5002");
            add(sees_owned, "File 5003");
            assert_eq!(listed(&body), want, "{name} {uri}");
            assert!(!body.contains("Secret"), "{name} {uri}");
            let table = linked(&body);
            let file = |id: i64| table.contains(&format!("stored{id}.jpg"));
            assert_eq!(file(5001), sees_owned, "{name} {uri}: a private first file");
            assert_eq!(
                file(5005),
                sees_owned && !strict,
                "{name} {uri}: a private primary"
            );
            // Its own link, its item's and the lender's.
            let shown = if sees_owned {
                2 + usize::from(!strict)
            } else {
                0
            };
            assert_eq!(
                table.matches("stored5003.jpg").count(),
                shown,
                "{name} {uri}: a public file of a private item"
            );
            assert!(!file(5004), "{name} {uri}: a file that is not the primary");
            // Its own link, the borrower's, and both of its item's where the first file is hidden.
            let shown = 1 + usize::from(!strict) + if sees_owned { 0 } else { 2 };
            assert_eq!(
                table.matches("stored5002.jpg").count(),
                shown,
                "{name} {uri}: a borrowed primary"
            );
            assert_eq!(
                table.matches("cover.png").count(),
                usize::from(!strict),
                "{name} {uri}: the item set's thumbnail"
            );
        }
    }
}

/// The files a page shows of the target, as the item with metadata lists them.
fn files_listed(body: &str) -> Vec<String> {
    let list = body
        .split_once("<dl class=\"media-list\">")
        .map_or("", |(_, rest)| rest.split("</dl>").next().unwrap());
    list.split("<span class=\"resource-name\">")
        .skip(1)
        .map(|part| part.split('<').next().unwrap().to_string())
        .collect()
}

/// A page whose blocks show the target: a media block, an item with metadata and a featured item.
async fn block_page(pool: &SqlitePool) -> &'static str {
    // The hash is the one of an empty plain rendering, so the site draws the featured item itself.
    run(
        pool,
        &format!(
            "INSERT INTO site_page (id, site_id, slug, title, is_public, created) \
             SELECT 700, id, 'pictures', 'Pictures', 1, '2026-01-01 00:00:00' FROM site \
             WHERE slug = 'museum'; \
             INSERT INTO site_page_block (id, page_id, layout, data, position, layout_data) \
             VALUES (701, 700, 'media', '{{}}', 1, NULL), \
             (702, 700, 'itemWithMetadata', '{{}}', 2, NULL), \
             (703, 700, 'html', '{{\"html\":\"\"}}', 3, '{{\"romeka\":{{\"block\":\"featuredItem\",\
             \"v\":2,\"plain_hash\":\"cbf29ce484222325\",\"settings\":{{\"item\":{TARGET}}}}}}}'); \
             INSERT INTO site_block_attachment (block_id, item_id, caption, position) \
             VALUES (701, {TARGET}, '', 1), (702, {TARGET}, '', 1)"
        ),
    )
    .await;
    "/s/museum/page/pictures"
}

/// No block prints an item's other files' markup, so 19 more files cost a block page no statement.
/// The item with metadata still lists every one. The item starts with two files: the titles of
/// the files after the first are read together, in one statement that an item of one file saves.
#[tokio::test]
async fn more_files_of_an_attached_item_cost_a_block_page_no_statement() {
    let _gate = GATE.lock().await;
    install_counter();
    let (pool, _) = site_pool().await;
    item(&pool, TARGET, "Person", true, "").await;
    media(&pool, 5001, TARGET, 1, true, "").await;
    media(&pool, 5002, TARGET, 2, true, "").await;
    let uri = block_page(&pool).await;
    let (_, few, _) = cost(&pool, uri).await;
    for id in 5003..=5021 {
        media(&pool, id, TARGET, id - 5000, true, "").await;
    }
    let (body, many, _) = cost(&pool, uri).await;
    assert_eq!(files_listed(&body).len(), 21, "{body}");
    assert_eq!(many, few, "19 more files cost no statement");
}

/// A search hit and a block that lists no files read one file of an item, whatever it holds. The
/// item with metadata lists each file, and reads each once.
#[tokio::test]
async fn an_items_files_are_read_only_where_they_are_listed() {
    let _gate = GATE.lock().await;
    install_counter();
    let (pool, _) = site_pool().await;
    item(&pool, TARGET, "Person", true, "").await;
    media(&pool, 5001, TARGET, 1, true, "").await;
    run(
        &pool,
        &format!(
            "INSERT INTO item_site (item_id, site_id) \
             SELECT {TARGET}, id FROM site WHERE slug = 'museum'"
        ),
    )
    .await;
    let listing = block_page(&pool).await;
    run(
        &pool,
        "INSERT INTO site_page (id, site_id, slug, title, is_public, created) \
         SELECT 710, site_id, 'plain', 'Plain', 1, created FROM site_page WHERE id = 700; \
         INSERT INTO site_page_block (id, page_id, layout, data, position, layout_data) \
         SELECT id + 10, 710, layout, data, position, layout_data FROM site_page_block \
         WHERE page_id = 700 AND layout != 'itemWithMetadata'; \
         INSERT INTO site_block_attachment (block_id, item_id, caption, position) \
         SELECT block_id + 10, item_id, caption, position FROM site_block_attachment \
         WHERE block_id = 701",
    )
    .await;
    let pages = [
        ("/s/museum/cross-site-search/items", 0),
        ("/s/museum/page/plain", 0),
        (listing, 20),
    ];
    let mut before = Vec::new();
    for (uri, _) in pages {
        before.push(cost(&pool, uri).await);
    }
    for id in 5002..=5021 {
        media(&pool, id, TARGET, id - 5000, true, "").await;
    }
    for ((uri, listed), (body, _, few)) in pages.into_iter().zip(before) {
        assert!(body.contains("Person"), "{uri}: {body}");
        let (_, _, many) = cost(&pool, uri).await;
        assert_eq!(many - few, listed, "{uri}: rows read for 20 more files");
    }
}

/// A block lists an item's private file to its owner, and to no visitor.
#[tokio::test]
async fn a_block_lists_a_private_file_only_to_callers_who_may_see_it() {
    let _gate = GATE.lock().await;
    let (pool, _) = site_pool().await;
    let author = "author@example.com";
    caller(&pool, "author").await;
    let hash = bcrypt::hash("linked-pass-1", 4).unwrap();
    sqlx::query("UPDATE user SET password_hash = ?")
        .bind(hash)
        .execute(&pool)
        .await
        .unwrap();
    item(&pool, TARGET, "Person", true, author).await;
    media(&pool, 5001, TARGET, 1, false, author).await;
    media(&pool, 5002, TARGET, 2, true, author).await;
    let uri = block_page(&pool).await;
    let app = router(pool.clone());

    let visitor = send(app.clone(), get(uri, false)).await.body;
    assert_eq!(files_listed(&visitor), ["File 5002"], "{visitor}");
    assert!(!visitor.contains("stored5001"), "{visitor}");
    // Each of the three blocks draws the file that stands first for this caller.
    assert!(visitor.matches("stored5002").count() >= 3, "{visitor}");

    let cookie = login_cookie(app.clone(), author, "linked-pass-1").await;
    let owner = send(app, get_cookie(uri, &cookie)).await.body;
    assert_eq!(files_listed(&owner), ["File 5001", "File 5002"], "{owner}");
    assert!(owner.matches("stored5001").count() >= 3, "{owner}");
}

/// A card prints no record that links to its item, so a list reads none.
#[tokio::test]
async fn a_list_reads_no_record_that_links_to_its_cards() {
    let _gate = GATE.lock().await;
    install_counter();
    let (pool, _) = site_pool().await;
    item(&pool, TARGET, "Person", true, "").await;
    run(
        &pool,
        &format!(
            "INSERT INTO item_site (item_id, site_id) \
             SELECT {TARGET}, id FROM site WHERE slug = 'museum'"
        ),
    )
    .await;
    let uri = "/s/museum/item";
    let (_, few, few_rows) = cost(&pool, uri).await;
    linkers(&pool, 1001, 1200, 1).await;
    let (body, many, many_rows) = cost(&pool, uri).await;
    assert!(body.contains("Person"), "{body}");
    assert_eq!((many, many_rows), (few, few_rows), "200 links cost nothing");
}

/// No block prints the records that link to the item it shows, so a block page reads none.
#[tokio::test]
async fn records_that_link_to_an_attached_item_cost_a_block_page_nothing() {
    let _gate = GATE.lock().await;
    install_counter();
    let (pool, _) = site_pool().await;
    item(&pool, TARGET, "Person", true, "").await;
    media(&pool, 5001, TARGET, 1, true, "").await;
    let uri = block_page(&pool).await;
    let (before, few, few_rows) = cost(&pool, uri).await;
    linkers(&pool, 1001, 1200, 2).await;
    let (after, many, many_rows) = cost(&pool, uri).await;
    assert!(before.contains("Person"), "{before}");
    assert_eq!(after, before, "a block prints no linking record");
    assert_eq!((many, many_rows), (few, few_rows), "200 links cost nothing");
}
