//! The media create that names a staged upload, on a store that is slow or stops in the middle:
//! the bytes are copied once, the create ends whatever the client does, and an upload that an
//! earlier version completed still works.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::watched_store;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Answer, append_key, get, json_request, seeded_engine_pool, send};
use omeka_media::store::{FileStore, sha256_hex};
use omeka_server::{Config, Services};
use serde_json::{Value, json};
use watched_store::WatchedStore;

const TIMEOUT: Duration = Duration::from_secs(1);
const PIECE: usize = 1000;
/// Three pieces, the last one short.
const LENGTH: usize = 2500;

struct Site {
    app: Router,
    files: tempfile::TempDir,
    item: Value,
    /// The bytes written to the store.
    written: Arc<AtomicU64>,
    /// How long the store takes for the original.
    slow: Arc<Mutex<Duration>>,
}

async fn site() -> Site {
    let (pool, seed) = seeded_engine_pool().await;
    let files = tempfile::tempdir().unwrap();
    let written = Arc::new(AtomicU64::new(0));
    let slow = Arc::new(Mutex::new(Duration::ZERO));
    let (count, wait) = (Arc::clone(&written), Arc::clone(&slow));
    let store = WatchedStore {
        on_delete: None,
        inner: FileStore::new(files.path(), omeka_server::FILES_URI),
        on_range: |_| {},
        on_read: |_: &str| {},
        on_write: Some(Box::new(move |path, bytes| {
            count.fetch_add(bytes, Ordering::SeqCst);
            if path.starts_with("original/") {
                let wait = *wait.lock().unwrap();
                std::thread::sleep(wait);
            }
        })),
    };
    let config = Config {
        request_timeout: TIMEOUT,
        ..Config::default()
    };
    Site {
        app: omeka_server::build_router_with_services(
            pool,
            &config,
            Services::new(Arc::new(store)),
        ),
        files,
        item: json!(seed.item.0),
        written,
        slow,
    }
}

fn text() -> Vec<u8> {
    (0..LENGTH).map(|at| b'a' + (at % 23) as u8).collect()
}

impl Site {
    fn slow(&self, wait: Duration) {
        *self.slow.lock().unwrap() = wait;
    }

    /// Send the whole text in pieces and answer the upload's id.
    async fn upload(&self) -> String {
        let request = Request::post(append_key("/api/romeka/uploads"))
            .header("tus-resumable", "1.0.0")
            .header("upload-length", LENGTH)
            .header("upload-metadata", "filename YS50eHQ=")
            .body(Body::empty())
            .unwrap();
        let made = send(self.app.clone(), request).await;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
        let location = made.headers["location"].to_str().unwrap().to_string();
        for (at, piece) in text().chunks(PIECE).enumerate() {
            let request = Request::patch(append_key(&location))
                .header("tus-resumable", "1.0.0")
                .header("content-type", "application/offset+octet-stream")
                .header("upload-offset", at * PIECE)
                .body(Body::from(piece.to_vec()))
                .unwrap();
            let sent = send(self.app.clone(), request).await;
            assert_eq!(sent.status, StatusCode::NO_CONTENT, "{}", sent.body);
        }
        location.rsplit('/').next().unwrap().to_string()
    }

    fn create(&self, upload: &str) -> impl Future<Output = Answer> + Send + 'static {
        let body = json!({
            "o:ingester": "upload",
            "o:item": { "o:id": self.item },
            "o-module-romeka:upload": upload,
        });
        let post = json_request("POST", &append_key("/api/media"), &body.to_string());
        send(self.app.clone(), post)
    }

    async fn uploads(&self) -> usize {
        let list = get(&append_key("/api/romeka/uploads"), false);
        let list = send(self.app.clone(), list).await.json();
        list["uploads"].as_array().unwrap().len()
    }

    /// The media made from the text.
    async fn media(&self) -> Vec<Value> {
        let list = get(&append_key("/api/media"), false);
        let list = send(self.app.clone(), list).await.json();
        let list = list.as_array().unwrap().iter();
        list.filter(|media| media["o:source"] == "a.txt")
            .cloned()
            .collect()
    }

    /// The files under `folder` of the store.
    fn stored(&self, folder: &str) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(self.files.path().join(folder)) else {
            return Vec::new();
        };
        let mut paths: Vec<_> = entries.map(|entry| entry.unwrap().path()).collect();
        paths.sort();
        paths
    }

    /// The folders `files` and `parts` of the one user who uploads here.
    fn staged(&self) -> PathBuf {
        self.stored("uploads").remove(0)
    }

    /// The files of the upload that are in the store.
    fn left(&self, folder: &str) -> usize {
        let left = self.staged().join(folder);
        std::fs::read_dir(left).map_or(0, Iterator::count)
    }

    /// One media holds the text, and nothing of the upload is left.
    async fn is_stored_once(&self) {
        let media = self.media().await;
        assert_eq!(media.len(), 1, "one media");
        assert_eq!(media[0]["o:size"], LENGTH);
        assert_eq!(media[0]["o:sha256"], sha256_hex(&text()));
        let originals = self.stored("original");
        assert_eq!(originals.len(), 1, "one original");
        assert_eq!(std::fs::read(&originals[0]).unwrap(), text());
        assert_eq!(self.uploads().await, 0, "the upload is gone");
        for folder in ["files", "parts"] {
            assert_eq!(self.left(folder), 0, "{folder} of the upload");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_bytes_are_copied_once_after_the_last_of_them_arrived() {
    let site = site().await;
    let upload = site.upload().await;
    assert_eq!(site.written.load(Ordering::SeqCst), LENGTH as u64);
    let made = site.create(&upload).await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.body);
    assert_eq!(site.written.load(Ordering::SeqCst), 2 * LENGTH as u64);
    site.is_stored_once().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_copy_that_takes_longer_than_the_request_timeout_is_stored() {
    let site = site().await;
    let upload = site.upload().await;
    site.slow(TIMEOUT * 2);
    let made = site.create(&upload).await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.body);
    site.is_stored_once().await;
}

/// The browser closes, or a proxy gives up, while the store writes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_create_whose_client_goes_away_leaves_a_media_and_no_claim() {
    let site = site().await;
    let upload = site.upload().await;
    site.slow(TIMEOUT / 2);
    let create = tokio::spawn(site.create(&upload));
    while site.stored("original").is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    create.abort();
    assert!(create.await.is_err(), "the client left before the answer");
    let again = site.create(&upload).await;
    assert_eq!(again.status, StatusCode::CONFLICT, "{}", again.body);

    for _ in 0..200 {
        // The row of the upload goes first and its files after it.
        if site.uploads().await == 0 && site.left("files") + site.left("parts") == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    site.is_stored_once().await;
    let again = site.create(&upload).await;
    assert_eq!(again.status, StatusCode::NOT_FOUND, "{}", again.body);
}

/// An earlier version joined the parts of a complete upload. A stop could leave some of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_upload_that_an_earlier_version_joined_is_stored() {
    for parts_left in [0, 2] {
        let site = site().await;
        let upload = site.upload().await;
        let staged = site.staged();
        std::fs::create_dir_all(staged.join("files")).unwrap();
        std::fs::write(staged.join("files").join(&upload), text()).unwrap();
        let mut parts: Vec<_> = std::fs::read_dir(staged.join("parts"))
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap().path())
            .collect();
        parts.sort();
        for part in parts.iter().rev().skip(parts_left) {
            std::fs::remove_file(part).unwrap();
        }
        let made = site.create(&upload).await;
        assert_eq!(made.status, StatusCode::OK, "{}", made.body);
        site.is_stored_once().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_upload_that_lost_a_part_is_refused_and_not_claimed() {
    let site = site().await;
    let upload = site.upload().await;
    let parts = std::fs::read_dir(site.staged().join("parts")).unwrap();
    let mut parts: Vec<_> = parts.map(|entry| entry.unwrap().path()).collect();
    parts.sort();
    std::fs::remove_file(&parts[1]).unwrap();
    for _ in 0..2 {
        let refused = site.create(&upload).await;
        assert_eq!(
            refused.status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{}",
            refused.body
        );
    }
    assert!(site.media().await.is_empty());
    assert!(site.stored("original").is_empty());
}
