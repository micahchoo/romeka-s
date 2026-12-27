//! A `DELETE` of an item or a media takes all its rows at once and its files after them, whatever
//! the store or the client does. SQLite, or MySQL and MariaDB with `ROMEKA_MYSQL_URL`
//! (`common/engine.rs`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::iiif_fixture;
use crate::watched_store;

use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use axum::Router;
use axum::http::{Request, StatusCode};
use common::{MULTIPART_BOUNDARY, append_key, get, json_request, request, send};
use omeka_media::store::FileStore;
use serde_json::{Value, json};
use watched_store::{OnDelete, WatchedStore};

const FILES: usize = 6;
const LONG: Duration = Duration::from_secs(30);

struct Site {
    app: Router,
    files: tempfile::TempDir,
    item: Value,
    media: Vec<Value>,
}

/// An item with [`FILES`] text files. The words "word0", "word1" and so on are their titles.
async fn site(on_delete: OnDelete) -> Site {
    let (pool, _) = common::seeded_engine_pool().await;
    let files = tempfile::tempdir().unwrap();
    let store = WatchedStore {
        inner: FileStore::new(files.path(), omeka_server::FILES_URI),
        on_read: |_: &str| {},
        on_range: |_| {},
        on_write: None,
        on_delete: Some(on_delete),
    };
    let app = common::router_with_any_store(pool, Arc::new(store));
    let post = json_request("POST", &append_key("/api/items"), "{}");
    let item = send(app.clone(), post).await.json()["o:id"].clone();
    let mut site = Site {
        app,
        files,
        item,
        media: Vec::new(),
    };
    for at in 0..FILES {
        let made = send(site.app.clone(), site.file(at)).await;
        assert_eq!(made.status, StatusCode::OK, "{}", made.body);
        site.media.push(made.json()["o:id"].clone());
    }
    site
}

impl Site {
    /// The create of one more file of the item.
    fn file(&self, at: usize) -> Request<axum::body::Body> {
        let data = json!({
            "o:ingester": "upload",
            "file_index": 0,
            "o:item": { "o:id": self.item },
            "dcterms:title": [
                { "type": "literal", "property_id": "auto", "@value": format!("word{at}") },
            ],
        });
        let body = format!(
            "--{MULTIPART_BOUNDARY}\r\nContent-Disposition: form-data; name=\"data\"\r\n\r\n{data}\r\n\
             --{MULTIPART_BOUNDARY}\r\nContent-Disposition: form-data; name=\"file[0]\"; \
             filename=\"{at}.txt\"\r\nContent-Type: text/plain\r\n\r\nmade up {at}\r\n\
             --{MULTIPART_BOUNDARY}--\r\n"
        );
        Request::post(append_key("/api/media"))
            .header(
                "content-type",
                format!("multipart/form-data; boundary={MULTIPART_BOUNDARY}"),
            )
            .body(body.into())
            .unwrap()
    }

    async fn delete(&self, kind: &str, id: &Value) -> StatusCode {
        let delete = request("DELETE", &append_key(&format!("/api/{kind}/{id}")));
        send(self.app.clone(), delete).await.status
    }

    async fn read(&self, kind: &str, id: &Value) -> StatusCode {
        let read = get(&append_key(&format!("/api/{kind}/{id}")), false);
        send(self.app.clone(), read).await.status
    }

    /// The ids `query` finds.
    async fn found(&self, query: &str) -> Vec<Value> {
        let list = get(&append_key(query), false);
        let list = send(self.app.clone(), list).await.json();
        let list = list.as_array().unwrap();
        list.iter().map(|record| record["o:id"].clone()).collect()
    }

    async fn media_of_item(&self) -> usize {
        let query = format!("/api/media?item_id={}", self.item);
        self.found(&query).await.len()
    }

    fn originals(&self) -> usize {
        std::fs::read_dir(self.files.path().join("original"))
            .unwrap()
            .count()
    }
}

/// Refuse the first original it is asked for, each time.
fn refuse_one() -> OnDelete {
    let kept = Mutex::new(None);
    Box::new(move |path| {
        if !path.starts_with("original/") {
            return true;
        }
        let mut kept = kept.lock().unwrap();
        kept.get_or_insert_with(|| path.to_string()) != path
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_the_store_keeps_leaves_no_part_of_the_item() {
    let site = site(refuse_one()).await;

    assert_eq!(site.delete("items", &site.item).await, StatusCode::OK);

    assert_eq!(site.read("items", &site.item).await, StatusCode::NOT_FOUND);
    assert_eq!(site.media_of_item().await, 0);
    assert_eq!(site.originals(), 1, "the others are gone");
    assert_eq!(
        site.delete("items", &site.item).await,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_the_store_keeps_leaves_no_media_and_no_word_of_it() {
    let site = site(refuse_one()).await;
    let word = |at: usize| append_key(&format!("/api/items?fulltext_search=word{at}"));
    assert_eq!(site.found(&word(2)).await, std::slice::from_ref(&site.item));

    assert_eq!(site.delete("media", &site.media[2]).await, StatusCode::OK);

    assert_eq!(
        site.read("media", &site.media[2]).await,
        StatusCode::NOT_FOUND
    );
    assert!(site.found(&word(2)).await.is_empty());
    assert_eq!(site.found(&word(3)).await, std::slice::from_ref(&site.item));
    assert_eq!(site.media_of_item().await, FILES - 1);
}

/// Who may open a file is asked of its row, so a file that the store keeps opens for nobody, not for
/// an administrator either.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_the_store_keeps_is_served_to_nobody() {
    let seed = iiif_fixture::iiif_seed().await;
    let store = WatchedStore {
        inner: seed.store.clone(),
        on_read: |_: &str| {},
        on_range: |_| {},
        on_write: None,
        on_delete: Some(Box::new(|_| false)),
    };
    let app = common::router_with_any_store(seed.pool.clone(), Arc::new(store));
    let media = get(&append_key(&format!("/api/media/{}", seed.media)), false);
    let name = send(app.clone(), media).await.json()["o:filename"].clone();
    let name = name.as_str().unwrap();
    let (id, _) = name.split_once('.').unwrap();
    let files = [
        format!("/files/original/{name}"),
        format!("/files/large/{id}.jpg"),
        format!("/files/medium/{id}.jpg"),
        format!("/files/square/{id}.jpg"),
    ];
    let image = format!("/iiif/image/3/{}", seed.media);
    let routes = [
        format!("{image}/info.json"),
        format!("{image}/full/max/0/default.jpg"),
        format!("{image}/0,0,512,512/512,512/0/default.jpg"),
        format!("/iiif/3/media/{}/manifest", seed.media),
        format!("/iiif/3/item/{}/manifest", seed.item),
    ];
    let cookie = common::login_cookie(
        app.clone(),
        iiif_fixture::CURATOR_EMAIL,
        iiif_fixture::CURATOR_PASSWORD,
    )
    .await;
    // What a visitor gets for each, and then what an administrator gets.
    let answers = async || {
        let mut answers = Vec::new();
        for cookie in ["", cookie.as_str()] {
            for file in &files {
                let allow = iiif_fixture::get_with_cookie("/api/romeka/files/allow", cookie);
                let (mut head, body) = allow.into_parts();
                head.headers
                    .insert("x-forwarded-uri", file.parse().unwrap());
                let allow = Request::from_parts(head, body);
                answers.push(iiif_fixture::send_bytes(app.clone(), allow).await.status);
            }
            for route in &routes {
                let read = iiif_fixture::get_with_cookie(route, cookie);
                answers.push(iiif_fixture::send_bytes(app.clone(), read).await.status);
            }
        }
        answers
    };
    let [allowed, read] = [StatusCode::NO_CONTENT, StatusCode::OK];
    let before = [vec![allowed; files.len()], vec![read; routes.len()]].concat();
    assert_eq!(answers().await, before.repeat(2));

    let delete = request("DELETE", &append_key(&format!("/api/items/{}", seed.item)));
    assert_eq!(send(app.clone(), delete).await.status, StatusCode::OK);

    for file in &files {
        let kept = seed.dir.path().join(file.trim_start_matches("/files/"));
        assert!(kept.exists(), "{file}");
    }
    let gone = vec![StatusCode::NOT_FOUND; 2 * before.len()];
    assert_eq!(answers().await, gone);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_leaves_in_the_middle_does_not_stop_a_delete() {
    let (reached, at_gate) = mpsc::channel();
    let (release, wait) = mpsc::channel::<()>();
    let (reached, wait) = (Mutex::new(Some(reached)), Mutex::new(wait));
    let site = site(Box::new(move |path| {
        if path.starts_with("original/")
            && let Some(reached) = reached.lock().unwrap().take()
        {
            reached.send(()).unwrap();
            let _ = wait.lock().unwrap().recv_timeout(LONG);
        }
        true
    }))
    .await;
    let delete = request("DELETE", &append_key(&format!("/api/items/{}", site.item)));
    let asked = tokio::spawn(send(site.app.clone(), delete));
    tokio::task::spawn_blocking(move || at_gate.recv_timeout(LONG).unwrap())
        .await
        .unwrap();

    asked.abort();
    release.send(()).unwrap();

    let ended = async {
        while site.originals() > 0 || site.media_of_item().await > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    assert!(
        tokio::time::timeout(LONG, ended).await.is_ok(),
        "{} files and {} media are left",
        site.originals(),
        site.media_of_item().await
    );
    assert_eq!(site.read("items", &site.item).await, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_deletes_and_a_new_file_at_once_leave_nothing_or_a_whole_answer() {
    for round in 0..8 {
        let site = site(Box::new(|_| true)).await;
        let late = tokio::spawn({
            let new = send(site.app.clone(), site.file(FILES));
            async move {
                tokio::time::sleep(Duration::from_millis(round * 3)).await;
                new.await.status
            }
        });
        let (one, two) = tokio::join!(
            site.delete("items", &site.item),
            site.delete("items", &site.item)
        );
        late.await.unwrap();

        let mut answers = [one, two];
        answers.sort();
        assert_eq!(answers, [StatusCode::OK, StatusCode::NOT_FOUND]);
        assert_eq!(site.media_of_item().await, 0, "round {round}");
        assert_eq!(site.originals(), 0, "round {round}");
    }
}
