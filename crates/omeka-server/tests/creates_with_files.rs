//! A create of an item with files makes all of it or nothing, whatever the store, the database or
//! the client does. SQLite, or MySQL and MariaDB with `ROMEKA_MYSQL_URL` (`common/engine.rs`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::watched_store;

use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{MULTIPART_BOUNDARY, append_key, engine, get, json_request, send};
use omeka_db::DbPool;
use omeka_media::store::FileStore;
use omeka_server::{Config, Services};
use serde_json::{Value, json};
use watched_store::{OnWrite, WatchedStore};

const LONG: Duration = Duration::from_secs(30);
/// Long enough for a create to store its files and reach the lock.
const STORED: Duration = Duration::from_millis(700);
const TIMEOUT: Duration = Duration::from_secs(1);

struct Site {
    app: Router,
    pool: DbPool,
    files: tempfile::TempDir,
}

async fn site(on_write: OnWrite) -> Site {
    let files = tempfile::tempdir().unwrap();
    // One test holds the lock of a second connection, which a database in memory has not.
    let pool: DbPool = if engine::is_mysql() {
        engine::pool().await
    } else {
        let pool = omeka_db::open_file(files.path().join("romeka.db"));
        let pool = pool.await.unwrap();
        omeka_db::migrate(&pool).await.unwrap();
        pool.into()
    };
    common::seed(&pool).await;
    let store = WatchedStore {
        inner: FileStore::new(files.path(), omeka_server::FILES_URI),
        on_read: |_: &str| {},
        on_range: |_| {},
        on_write: Some(on_write),
        on_delete: None,
    };
    let config = Config {
        request_timeout: TIMEOUT,
        ..Config::default()
    };
    let app = omeka_server::build_router_with_services(
        pool.clone(),
        &config,
        Services::new(Arc::new(store)),
    );
    Site { app, pool, files }
}

fn literal(text: &str) -> Value {
    json!([{ "type": "literal", "property_id": "auto", "@value": text }])
}

/// The create of `item` with a file for each of `media`.
fn create(item: &Value, media: &[Value]) -> Request<Body> {
    let mut data = item.clone();
    data["o:media"] = media
        .iter()
        .enumerate()
        .map(|(at, media)| {
            let mut media = media.clone();
            media["o:ingester"] = json!("upload");
            media["file_index"] = json!(at);
            media
        })
        .collect();
    let mut body = format!(
        "--{MULTIPART_BOUNDARY}\r\nContent-Disposition: form-data; name=\"data\"\r\n\r\n{data}\r\n"
    )
    .into_bytes();
    for at in 0..media.len() {
        let head = format!(
            "--{MULTIPART_BOUNDARY}\r\nContent-Disposition: form-data; name=\"file[{at}]\"; \
             filename=\"{at}.png\"\r\nContent-Type: image/png\r\n\r\n"
        );
        body.extend_from_slice(head.as_bytes());
        body.extend_from_slice(PNG);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{MULTIPART_BOUNDARY}--\r\n").as_bytes());
    Request::post(append_key("/api/items"))
        .header(
            "content-type",
            format!("multipart/form-data; boundary={MULTIPART_BOUNDARY}"),
        )
        .body(body.into())
        .unwrap()
}

/// One pixel.
const PNG: &[u8] = &[
    0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0x0D, b'I', b'H', b'D', b'R', 0, 0, 0,
    1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1F, 0x15, 0xC4, 0x89, 0, 0, 0, 0x0D, b'I', b'D', b'A', b'T',
    0x78, 0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0xF0, 0x1F, 0, 5, 0, 1, 0xFF, 0x89, 0x99, 0x3D, 0x1D, 0, 0,
    0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
];

impl Site {
    async fn list(&self, query: &str) -> Vec<Value> {
        let list = send(self.app.clone(), get(&append_key(query), false)).await;
        list.json().as_array().unwrap().clone()
    }

    /// The items that hold `word` or have a file that does.
    async fn with_word(&self, word: &str) -> Vec<Value> {
        self.list(&format!("/api/items?fulltext_search={word}"))
            .await
    }

    fn originals(&self) -> usize {
        std::fs::read_dir(self.files.path().join("original")).map_or(0, Iterator::count)
    }

    /// A site that takes each new item whose class is `pool`'s.
    async fn synced(&self, slug: &str, pool: Value) -> Value {
        let body = json!({
            "o:slug": slug,
            "o:title": slug,
            "o:theme": "default",
            "o:assign_new_items": true,
            "o:item_pool": pool,
        });
        let post = json_request("POST", &append_key("/api/sites"), &body.to_string());
        let made = send(self.app.clone(), post).await;
        assert_eq!(made.status, StatusCode::OK, "{}", made.body);
        made.json()["o:id"].clone()
    }

    /// Everything a create of two files makes.
    async fn assert_whole(&self, item: &Value, sites: &[&Value]) {
        let id = &item["o:id"];
        assert_eq!(item["o:media"].as_array().unwrap().len(), 2, "{item}");
        for media in self.list(&format!("/api/media?item_id={id}")).await {
            assert_eq!(
                media["o-module-romeka:preview"]["state"], "pending",
                "{media}"
            );
            assert_eq!(media["o-module-romeka:access"]["state"], "none", "{media}");
        }
        for word in ["alpha", "bravo"] {
            let found = self.with_word(word).await;
            assert_eq!(found.len(), 1, "{word}");
            assert_eq!(found[0]["o:id"], *id);
        }
        let joined: Vec<&Value> = item["o:site"]
            .as_array()
            .unwrap()
            .iter()
            .map(|site| &site["o:id"])
            .collect();
        assert_eq!(joined, sites);
    }
}

fn two_files() -> Vec<Value> {
    ["alpha", "bravo"]
        .map(|word| json!({ "dcterms:title": literal(word) }))
        .to_vec()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_leaves_gets_the_whole_item_all_the_same() {
    let (reached, at_gate) = mpsc::channel();
    let (release, wait) = mpsc::channel::<()>();
    let (reached, wait) = (Mutex::new(Some(reached)), Mutex::new(wait));
    let site = site(Box::new(move |path, _| {
        if path.starts_with("original/")
            && let Some(reached) = reached.lock().unwrap().take()
        {
            reached.send(()).unwrap();
            let _ = wait.lock().unwrap().recv_timeout(LONG);
        }
    }))
    .await;
    let every = site.synced("every", json!({})).await;
    let public = site.synced("public", json!({ "is_public": "1" })).await;
    let by_word = site
        .synced("word", json!({ "fulltext_search": "bravo" }))
        .await;
    site.synced("private", json!({ "is_public": "0" })).await;
    let post = create(&json!({}), &two_files());
    let asked = tokio::spawn(send(site.app.clone(), post));
    tokio::task::spawn_blocking(move || at_gate.recv_timeout(LONG).unwrap())
        .await
        .unwrap();

    asked.abort();
    release.send(()).unwrap();

    let made = async {
        loop {
            // The site that searches by words is the last to get the item.
            let found = site.with_word("bravo").await;
            if found
                .first()
                .is_some_and(|item| item["o:site"].as_array().unwrap().len() == 3)
            {
                break found[0].clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let made = tokio::time::timeout(LONG, made).await.expect("an item");
    site.assert_whole(&made, &[&every, &public, &by_word]).await;
}

/// The item is stored before a site that searches by words can find it.
#[tokio::test(flavor = "multi_thread")]
async fn a_site_that_cannot_take_the_item_does_not_make_the_create_fail() {
    let site = site(Box::new(|_, _| {})).await;
    // The trigger is written for SQLite.
    let DbPool::Sqlite(pool) = &site.pool else {
        return;
    };
    let pool_of = |word: &str| json!({ "fulltext_search": word });
    let broken = site.synced("broken", pool_of("alpha")).await;
    let whole = site.synced("whole", pool_of("bravo")).await;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE TRIGGER refuse BEFORE INSERT ON item_site WHEN NEW.site_id = {broken}
         BEGIN SELECT RAISE(ABORT, 'refused'); END"
    )))
    .execute(pool)
    .await
    .unwrap();

    let made = send(site.app.clone(), create(&json!({}), &two_files())).await;

    assert_eq!(made.status, StatusCode::OK, "{}", made.body);
    site.assert_whole(&made.json(), &[&whole]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_store_slower_than_the_request_may_be_is_waited_for() {
    let site = site(Box::new(|path, _| {
        if path.starts_with("original/") {
            std::thread::sleep(TIMEOUT * 6 / 10);
        }
    }))
    .await;

    let made = send(site.app.clone(), create(&json!({}), &two_files())).await;

    assert_eq!(made.status, StatusCode::OK, "{}", made.body);
    site.assert_whole(&made.json(), &[]).await;
}

/// The second file links to an item that another write deletes after the create checked the link.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_the_database_refuses_leaves_no_item_and_no_file() {
    let site = site(Box::new(|_, _| {})).await;
    let post = json_request("POST", &append_key("/api/items"), "{}");
    let linked = send(site.app.clone(), post).await.json()["o:id"].clone();
    let mut files = two_files();
    let link = json!({
        "type": "resource:item", "property_id": "auto", "value_resource_id": linked,
    });
    files[1]["dcterms:title"].as_array_mut().unwrap().push(link);
    let post = create(&json!({ "dcterms:title": literal("charlie") }), &files);

    let delete = format!("DELETE FROM resource WHERE id = {linked}");
    macro_rules! beside_the_delete {
        ($pool:expr, $begin:expr) => {{
            let mut other = $begin.await.unwrap();
            sqlx::query(sqlx::AssertSqlSafe(delete))
                .execute(&mut *other)
                .await
                .unwrap();
            let create = tokio::spawn(send(site.app.clone(), post));
            tokio::time::sleep(STORED).await;
            other.commit().await.unwrap();
            create.await.unwrap()
        }};
    }
    let answer = match &site.pool {
        DbPool::Sqlite(pool) => beside_the_delete!(pool, pool.begin_with("BEGIN IMMEDIATE")),
        DbPool::MySql(pool) => beside_the_delete!(pool, pool.begin()),
    };

    assert_eq!(
        answer.status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "{}",
        answer.body
    );
    for word in ["alpha", "bravo", "charlie"] {
        assert!(site.with_word(word).await.is_empty(), "{word}");
    }
    assert_eq!(site.originals(), 0);
}
