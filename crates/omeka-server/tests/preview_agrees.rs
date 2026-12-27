//! A media read while the worker stores its pictures says one thing: the preview is ready and here
//! are its URLs, or it is still being made. A page that reads "ready" does not ask again.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::io::Read;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use common::{
    append_key, get, multipart_asset_request, router_with_any_store, seeded_pool, send, site_pool,
};
use omeka_db::ids::MediaId;
use omeka_db::repos::MediaDerivativeRepo;
use omeka_media::ThumbnailType;
use omeka_media::store::{Access, FileStore, ListedFile, Store, StoreError};
use omeka_media::thumbnailer::thumbnail_path;
use serde_json::{Value, json};
use sqlx::SqlitePool;

/// A store whose pictures arrive between two looks: the first `unseen` looks find none.
#[derive(Debug)]
struct Arriving {
    inner: FileStore,
    unseen: AtomicUsize,
}

impl Store for Arriving {
    fn put(&self, bytes: &[u8], path: &str, media_type: Option<&str>) -> Result<(), StoreError> {
        self.inner.put(bytes, path, media_type)
    }

    fn put_stream(
        &self,
        reader: &mut dyn Read,
        size_hint: Option<u64>,
        path: &str,
        media_type: Option<&str>,
    ) -> Result<u64, StoreError> {
        self.inner.put_stream(reader, size_hint, path, media_type)
    }

    fn read(&self, path: &str) -> Result<Vec<u8>, StoreError> {
        self.inner.read(path)
    }

    fn read_range(&self, path: &str, range: Range<u64>) -> Result<Vec<u8>, StoreError> {
        self.inner.read_range(path, range)
    }

    fn delete(&self, path: &str) -> Result<bool, StoreError> {
        self.inner.delete(path)
    }

    fn exists(&self, path: &str) -> Result<bool, StoreError> {
        Ok(self.size(path)?.is_some())
    }

    fn size(&self, path: &str) -> Result<Option<u64>, StoreError> {
        let left = self.unseen.load(Ordering::SeqCst);
        self.unseen.store(left.saturating_sub(1), Ordering::SeqCst);
        if left > 0 {
            return Ok(None);
        }
        self.inner.size(path)
    }

    fn list(&self, prefix: &str) -> Result<Vec<ListedFile>, StoreError> {
        self.inner.list(prefix)
    }

    fn list_folders(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        self.inner.list_folders(prefix)
    }

    fn delete_folder(&self, folder: &str) -> Result<(), StoreError> {
        self.inner.delete_folder(folder)
    }

    fn url(&self, path: &str, access: Access) -> String {
        self.inner.url(path, access)
    }
}

#[tokio::test]
async fn a_media_read_while_its_pictures_arrive_is_ready_only_with_their_urls() {
    let (pool, _seed) = seeded_pool().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Arriving {
        inner: FileStore::new(dir.path(), "/files"),
        unseen: AtomicUsize::new(0),
    });
    let app = router_with_any_store(pool, store.clone());
    let data = json!({"o:media": [{"o:ingester": "upload", "file_index": 0}]}).to_string();
    let upload = multipart_asset_request(
        &append_key("/api/items"),
        "a.png",
        b"\x89PNG\r\n\x1a\n",
        &data,
    );
    let created = send(app.clone(), upload).await;
    assert!(created.status.is_success(), "{}", created.body);
    let id = created.json()["o:media"][0]["o:id"].as_u64().unwrap();
    let uri = format!("/api/media/{id}");
    let media = send(app.clone(), get(&uri, true)).await.json();
    assert_eq!(media["o-module-romeka:preview"]["state"], "pending");
    let filename = media["o:filename"].as_str().unwrap();
    let storage_id = filename.strip_suffix(".png").unwrap();
    for kind in ThumbnailType::ALL {
        let path = thumbnail_path(storage_id, kind);
        store.put(b"jpeg", &path, None).unwrap();
    }

    let mut states = Vec::new();
    for unseen in 0..12 {
        store.unseen.store(unseen, Ordering::SeqCst);
        let media = send(app.clone(), get(&uri, true)).await.json();
        let state = media["o-module-romeka:preview"]["state"].as_str().unwrap();
        let large = media["o:thumbnail_urls"]["large"].is_string();
        let shown = media["thumbnail_display_urls"].to_string();
        assert_eq!(state == "ready", large, "after {unseen} looks: {media}");
        assert_eq!(
            large,
            !shown.contains("/application/"),
            "after {unseen} looks: {shown}"
        );
        states.push(state.to_string());
    }
    assert_eq!(states[0], "ready");
    assert!(states.contains(&"pending".to_string()), "{states:?}");
}

/// An item with one video on the site `museum`, whose three pictures the worker has stored while it
/// still holds the row. Answers the item and the media.
async fn video_in_the_making(app: &Router, pool: &SqlitePool, store: &FileStore) -> (u64, u64) {
    let site: i64 = sqlx::query_scalar("SELECT id FROM site WHERE slug = 'museum'")
        .fetch_one(pool)
        .await
        .unwrap();
    let data = json!({
        "o:site": [{"o:id": site}],
        "o:media": [{"o:ingester": "upload", "file_index": 0}],
    })
    .to_string();
    let clip = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/media-kinds/video.mp4"
    );
    let upload = multipart_asset_request(
        &append_key("/api/items"),
        "a.mp4",
        &std::fs::read(clip).unwrap(),
        &data,
    );
    let created = send(app.clone(), upload).await;
    assert!(created.status.is_success(), "{}", created.body);
    let item = created.json();
    let id = item["o:media"][0]["o:id"].as_u64().unwrap();
    let claimed = MediaDerivativeRepo::new(pool)
        .claim_next(&["ffmpeg"])
        .await
        .unwrap()
        .expect("the queued poster");
    assert_eq!(claimed.media_id, MediaId(id));
    let media = send(app.clone(), get(&format!("/api/media/{id}"), true)).await;
    let filename = media.json()["o:filename"].as_str().unwrap().to_string();
    let storage_id = filename.strip_suffix(".mp4").unwrap();
    for kind in ThumbnailType::ALL {
        let path = thumbnail_path(storage_id, kind);
        store.put(b"jpeg", &path, None).unwrap();
    }
    (item["o:id"].as_u64().unwrap(), id)
}

/// Each reader of the media's picture, with whether it shows the picture now.
async fn who_shows_it(app: &Router, item: u64, media: u64) -> Vec<(&'static str, bool)> {
    let read = async |uri: String| send(app.clone(), get(&uri, true)).await;
    let stored = |document: &Value| {
        let shown = document["thumbnail_display_urls"].to_string();
        shown.contains("/files/square/")
    };
    let document = read(format!("/api/media/{media}")).await.json();
    let item_document = read(format!("/api/items/{item}")).await.json();
    let media_list = read(format!("/api/media?id={media}")).await.json();
    let item_list = read(format!("/api/items?id={item}")).await.json();
    let resource = read(format!("/api/resources/{item}")).await.json();
    let page = read(format!("/s/museum/item/{item}")).await.body;
    assert!(page.contains("<video"), "{page}");
    vec![
        (
            "preview",
            document["o-module-romeka:preview"]["state"] == "ready",
        ),
        ("media", document["o:thumbnail_urls"]["large"].is_string()),
        ("media list", stored(&media_list[0])),
        ("item", stored(&item_document)),
        ("item list", stored(&item_list[0])),
        ("resource", stored(&resource)),
        ("public page", page.contains("poster=")),
    ]
}

/// The files come before the row, so a reader that goes by the files and one that goes by the row
/// would differ in between.
#[tokio::test]
async fn every_reader_shows_a_new_picture_from_the_same_moment() {
    let (pool, _seed) = site_pool().await;
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::new(dir.path(), "/files");
    let app = router_with_any_store(pool.clone(), Arc::new(store.clone()));
    let (item, media) = video_in_the_making(&app, &pool, &store).await;

    let making = who_shows_it(&app, item, media).await;
    let early: Vec<_> = making.iter().filter(|(_, shows)| *shows).collect();
    assert!(early.is_empty(), "before the worker is done: {early:?}");

    let rows = MediaDerivativeRepo::new(&pool);
    let poster = rows
        .for_media(MediaId(media))
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.kind.is_preview())
        .unwrap();
    assert!(
        rows.finish_with_thumbnails(poster.media_id, poster.kind, None)
            .await
            .unwrap()
    );
    let done = who_shows_it(&app, item, media).await;
    let late: Vec<_> = done.iter().filter(|(_, shows)| !*shows).collect();
    assert!(late.is_empty(), "after the worker is done: {late:?}");
}
