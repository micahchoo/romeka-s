//! A create whose answer was lost is sent again with the same `Idempotency-Key`
//! (`omeka_api::request_key`). SQLite, or MySQL and MariaDB with `ROMEKA_MYSQL_URL`
//! (`common/engine.rs`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use axum::Router;
use axum::http::StatusCode;
use common::{
    AUTHOR_KEY, MULTIPART_BOUNDARY, append_key, json_request, multipart_body, request,
    seeded_engine_pool, send,
};
use omeka_db::DbPool;
use serde_json::{Value, json};

const KEY: &str = "5d0f1c5e-form-1";

struct Office {
    pool: DbPool,
    app: Router,
}

impl Office {
    async fn open() -> Self {
        let (pool, _) = seeded_engine_pool().await;
        common::author(&pool).await;
        Self {
            app: common::router(pool.clone()),
            pool,
        }
    }

    async fn create(&self, path: &str, body: &Value, key: Option<&str>) -> (StatusCode, Value) {
        self.create_at(&append_key(path), body, key).await
    }

    async fn create_at(&self, uri: &str, body: &Value, key: Option<&str>) -> (StatusCode, Value) {
        let mut request = json_request("POST", uri, &body.to_string());
        if let Some(key) = key {
            let headers = request.headers_mut();
            headers.insert("idempotency-key", key.parse().unwrap());
        }
        let answer = send(self.app.clone(), request).await;
        (answer.status, answer.json())
    }

    async fn save(&self, method: &str, path: &str, body: &Value) -> (StatusCode, Value) {
        let request = json_request(method, &append_key(path), &body.to_string());
        let answer = send(self.app.clone(), request).await;
        (answer.status, answer.json())
    }

    /// The titles of the records under `path`.
    async fn titles(&self, path: &str) -> Vec<Value> {
        let answer = send(self.app.clone(), request("GET", &append_key(path))).await;
        let list = answer.json();
        list.as_array()
            .unwrap()
            .iter()
            .map(|one| one["o:title"].clone())
            .collect()
    }
}

fn titled(title: &str) -> Value {
    json!({"dcterms:title": [{"type": "literal", "property_id": "auto", "@value": title}]})
}

#[tokio::test]
async fn a_create_sent_again_with_its_key_answers_the_first_record() {
    let office = Office::open().await;
    let (status, item) = office.create("/api/items", &titled("Of it"), None).await;
    assert_eq!(status, StatusCode::OK, "{item}");
    let mut html = titled("A note");
    html["o:ingester"] = json!("html");
    html["html"] = json!("<p>A note</p>");
    html["o:item"] = json!({"o:id": item["o:id"]});

    for (path, body) in [
        ("/api/items", titled("A letter")),
        ("/api/item_sets", titled("Letters")),
        ("/api/media", html),
    ] {
        let before = office.titles(path).await.len();
        let key = format!("{KEY}:{}", path.replace('/', "."));
        let (status, first) = office.create(path, &body, Some(&key)).await;
        assert_eq!(status, StatusCode::OK, "{path}: {first}");

        let (status, again) = office.create(path, &body, Some(&key)).await;
        assert_eq!(status, StatusCode::OK, "{path}: {again}");
        assert_eq!(again["o:id"], first["o:id"], "{path}");
        assert_eq!(office.titles(path).await.len(), before + 1, "{path}");

        // Another form has another key, and a client without keys creates as before.
        office.create(path, &body, Some(&format!("{key}2"))).await;
        office.create(path, &body, None).await;
        assert_eq!(office.titles(path).await.len(), before + 3, "{path}");
    }
}

#[tokio::test]
async fn creates_with_one_key_at_the_same_time_make_one_record() {
    let office = Office::open().await;
    let body = titled("Once");
    let before = office.titles("/api/items").await.len();
    let runs = (0..8).map(|_| office.create("/api/items", &body, Some(KEY)));
    let answers = futures_util::future::join_all(runs).await;
    let ids: Vec<&Value> = answers.iter().map(|(_, item)| &item["o:id"]).collect();
    for (status, item) in &answers {
        assert_eq!(*status, StatusCode::OK, "{item}");
    }
    assert!(ids.iter().all(|id| *id == ids[0] && id.is_u64()), "{ids:?}");
    assert_eq!(office.titles("/api/items").await.len(), before + 1);
}

#[tokio::test]
async fn newer_text_with_the_same_key_goes_into_the_first_record_by_an_update() {
    let office = Office::open().await;
    let before = office.titles("/api/items").await.len();
    let (_, first) = office
        .create("/api/items", &titled("Draft"), Some(KEY))
        .await;

    let (status, refused) = office
        .create("/api/items", &titled("Final"), Some(KEY))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    let refused = &refused["errors"];
    assert_eq!(refused["o:id"], first["o:id"]);
    assert_eq!(office.titles("/api/items").await.len(), before + 1);

    let path = format!("/api/items/{}", first["o:id"]);
    let mut update = titled("Final");
    update["romeka_replaces"] = refused["romeka_revision"].clone();
    let (status, saved) = office.save("PUT", &path, &update).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["o:title"], "Final");

    // The refusal names the record as it was made, so a save by somebody else is not undone.
    let (_, refused) = office
        .create("/api/items", &titled("Later"), Some(KEY))
        .await;
    let mut update = titled("Later");
    update["romeka_replaces"] = refused["errors"]["romeka_revision"].clone();
    let (status, answer) = office.save("PUT", &path, &update).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
}

#[tokio::test]
async fn a_key_belongs_to_its_user() {
    let office = Office::open().await;
    let body = titled("Ours");
    let (_, mine) = office.create("/api/items", &body, Some(KEY)).await;
    let theirs = format!("/api/items?{AUTHOR_KEY}");
    let (status, theirs) = office.create_at(&theirs, &body, Some(KEY)).await;
    assert_eq!(status, StatusCode::OK, "{theirs}");
    assert_ne!(theirs["o:id"], mine["o:id"]);
}

#[tokio::test]
async fn a_repeat_does_not_bring_a_deleted_record_back() {
    let office = Office::open().await;
    let before = office.titles("/api/items").await.len();
    let body = titled("Gone");
    let (_, item) = office.create("/api/items", &body, Some(KEY)).await;
    let path = format!("/api/items/{}", item["o:id"]);
    let (status, _) = office.save("DELETE", &path, &json!({})).await;
    assert_eq!(status, StatusCode::OK);
    for body in [&body, &titled("Changed")] {
        let (status, answer) = office.create("/api/items", body, Some(KEY)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    }
    assert_eq!(office.titles("/api/items").await.len(), before);
}

#[tokio::test]
async fn a_create_that_failed_leaves_its_key_free() {
    let office = Office::open().await;
    let mut broken = titled("A map");
    broken["o:item_set"] = json!([{"o:id": 999_999}]);
    let (status, _) = office.create("/api/items", &broken, Some(KEY)).await;
    assert!(status.is_client_error(), "{status}");
    let (status, item) = office
        .create("/api/items", &titled("A map"), Some(KEY))
        .await;
    assert_eq!(status, StatusCode::OK, "{item}");
}

#[tokio::test]
async fn a_repeat_answers_the_first_item_with_all_its_files() {
    let office = Office::open().await;
    let mut body = titled("With two notes");
    let note = |text: &str| json!({"o:ingester": "html", "html": format!("<p>{text}</p>")});
    body["o:media"] = json!([note("One"), note("Two")]);
    let before = office.titles("/api/media").await.len();
    let (status, item) = office.create("/api/items", &body, Some(KEY)).await;
    assert_eq!(status, StatusCode::OK, "{item}");
    assert_eq!(item["o:media"].as_array().map(Vec::len), Some(2), "{item}");

    let (status, again) = office.create("/api/items", &body, Some(KEY)).await;
    assert_eq!((status, &again), (StatusCode::OK, &item));
    assert_eq!(office.titles("/api/media").await.len(), before + 2);
}

/// Each of them stores the file before it can see that the key is used.
#[tokio::test]
async fn creates_with_one_key_at_the_same_time_keep_one_file() {
    let mut office = Office::open().await;
    let folder = tempfile::tempdir().unwrap();
    let store = omeka_media::store::FileStore::new(folder.path(), omeka_server::FILES_URI);
    office.app = omeka_server::build_router_with_services(
        office.pool.clone(),
        &omeka_server::Config::default(),
        omeka_server::Services::new(std::sync::Arc::new(store)),
    );
    let mut body = titled("With a file");
    body["o:media"] = json!([{"o:ingester": "upload", "file_index": "0"}]);
    let runs = (0..6).map(|_| {
        let form = multipart_body("a.txt", b"text", &body.to_string());
        let request = axum::http::Request::builder()
            .method("POST")
            .uri(append_key("/api/items"))
            .header(
                "content-type",
                format!("multipart/form-data; boundary={MULTIPART_BOUNDARY}"),
            )
            .header("idempotency-key", KEY)
            .body(form.into())
            .unwrap();
        send(office.app.clone(), request)
    });
    let answers = futures_util::future::join_all(runs).await;
    for answer in &answers {
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.json());
        assert_eq!(answer.json()["o:id"], answers[0].json()["o:id"]);
    }
    let originals = std::fs::read_dir(folder.path().join("original")).unwrap();
    assert_eq!(originals.count(), 1);
}

#[tokio::test]
async fn an_unreadable_key_is_refused() {
    let office = Office::open().await;
    let before = office.titles("/api/items").await.len();
    for key in ["has space", &"k".repeat(65)] {
        let (status, _) = office
            .create("/api/items", &titled("A map"), Some(key))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{key}");
    }
    assert_eq!(office.titles("/api/items").await.len(), before);
}

/// The browser writes another boundary each time.
#[tokio::test]
async fn a_multipart_create_is_known_by_its_parts() {
    let office = Office::open().await;
    let send_with = async |boundary: &str| {
        let body = multipart_body("a.txt", b"text", &titled("With a file").to_string());
        let body = String::from_utf8(body)
            .unwrap()
            .replace(MULTIPART_BOUNDARY, boundary);
        let mut request = json_request("POST", &append_key("/api/items"), &body);
        let headers = request.headers_mut();
        let kind = format!("multipart/form-data; boundary={boundary}");
        headers.insert("content-type", kind.parse().unwrap());
        headers.insert("idempotency-key", KEY.parse().unwrap());
        send(office.app.clone(), request).await.json()
    };
    let first = send_with("one").await;
    assert!(first["o:id"].is_u64(), "{first}");
    assert_eq!(send_with("two").await["o:id"], first["o:id"]);
}

#[tokio::test]
async fn the_sweep_removes_a_key_after_a_day() {
    let office = Office::open().await;
    let body = titled("Yesterday");
    let (_, first) = office.create("/api/items", &body, Some(KEY)).await;
    let now = chrono::Utc::now().naive_utc();
    let sweep =
        |hours| omeka_api::request_key::sweep(&office.pool, now + chrono::Duration::hours(hours));
    assert_eq!(sweep(23).await.unwrap(), 0);
    assert_eq!(sweep(25).await.unwrap(), 1);
    let (_, second) = office.create("/api/items", &body, Some(KEY)).await;
    assert_ne!(second["o:id"], first["o:id"]);
}
