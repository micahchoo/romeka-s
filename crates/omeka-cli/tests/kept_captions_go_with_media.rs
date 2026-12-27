//! The caption edition a replace keeps for its undo goes with the media: at a delete, and at the
//! purge of the trash. While the record is in the trash the edition stays, because the record can
//! come back and the replace can still be undone then.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::bulk_site;

use std::sync::atomic::Ordering;

use bulk_site::*;
use omeka_cli::commands::sweep::{self, MIN_AGE, SweepOptions, SweepReport};
use omeka_db::ids::ItemId;
use omeka_db::repos::MediaRepo;
use omeka_db::rows::{NewMedia, NewResource};
use omeka_media::store::Store;
use serde_json::json;

/// A recording of `item` whose English captions were replaced once: its media id.
async fn replaced(site: &Site, item: u64, storage_id: &str) -> u64 {
    let media = MediaRepo::new(&site.pool)
        .create(&NewMedia {
            resource: NewResource {
                is_public: true,
                ..NewResource::default()
            },
            item_id: ItemId(item),
            ingester: "upload".to_string(),
            renderer: "file".to_string(),
            media_type: Some("video/mp4".to_string()),
            storage_id: Some(storage_id.to_string()),
            extension: Some("mp4".to_string()),
            has_original: true,
            ..NewMedia::default()
        })
        .await
        .unwrap()
        .resource
        .id
        .0;
    let original = format!("original/{storage_id}.mp4");
    site.store.put(b"made up", &original, None).unwrap();
    for text in ["A red square.", "A blue square."] {
        let cues = format!("WEBVTT\n\n00:00:00.000 --> 00:00:00.400\n{text}\n");
        let path = format!("/annotations/media/{media}/tracks?lang=en");
        let reply = site
            .send_raw("POST", &path, "text/vtt", cues.as_bytes())
            .await;
        assert!(reply.status < 300, "{}: {}", reply.status, reply.body);
    }
    assert!(has_kept(site, media), "the replace keeps the edition");
    media
}

fn has_kept(site: &Site, media: u64) -> bool {
    let folder = site.files.join(format!("caption-undo/{media}"));
    folder.exists()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delete_takes_the_kept_edition_of_its_own_media() {
    let site = site().await;
    let first = item(&site, "first", &[]).await;
    let alone = replaced(&site, first, "alone").await;
    let beside = replaced(&site, first, "beside").await;
    let second = item(&site, "second", &[]).await;
    let other = replaced(&site, second, "other").await;

    let (status, _) = admin(&site, "DELETE", &format!("/api/media/{alone}"), None).await;
    assert_eq!(status, 200);
    assert!(!has_kept(&site, alone));
    assert!(has_kept(&site, beside) && has_kept(&site, other));

    let (status, _) = admin(&site, "DELETE", &format!("/api/items/{first}"), None).await;
    assert_eq!(status, 200);
    assert!(!has_kept(&site, beside));
    assert!(has_kept(&site, other));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_trash_keeps_the_edition_for_the_undo_and_a_purge_takes_it() {
    let site = site().await;
    let item = item(&site, "film", &[]).await;
    let media = replaced(&site, item, "film").await;
    let trash = async || {
        let change = json!({ "kind": "delete" });
        let id = preview(&site, json!({ "id": [item] }), change).await["id"]
            .as_u64()
            .unwrap();
        assert_eq!(run(&site, id).await["status"], "done");
        id
    };

    let id = trash().await;
    assert!(has_kept(&site, media), "the record can come back");
    assert_eq!(undo(&site, id, false).await["status"], "undone");
    let back = format!("/annotations/media/{media}/tracks/undo?lang=en");
    let (status, answer) = admin(&site, "POST", &back, None).await;
    assert_eq!(status, 200, "{answer}");
    let captions = format!("/annotations/media/{media}/captions.vtt?lang=en");
    let captions = site.send("GET", &captions, None).await.body;
    assert!(captions.contains("A red square."), "{captions}");

    let cues = b"WEBVTT\n\n00:00:00.000 --> 00:00:00.400\nA green square.\n";
    let path = format!("/annotations/media/{media}/tracks?lang=en");
    let reply = site.send_raw("POST", &path, "text/vtt", cues).await;
    assert!(reply.status < 300, "{}", reply.body);
    assert!(has_kept(&site, media));
    trash().await;
    site.store.keeps_folders.store(true, Ordering::SeqCst);
    let (status, _) = admin(&site, "POST", "/api/romeka/bulk/trash/purge", None).await;
    assert_eq!(status, 500, "the record waits for the next purge");
    site.store.keeps_folders.store(false, Ordering::SeqCst);
    let (status, _) = admin(&site, "POST", "/api/romeka/bulk/trash/purge", None).await;
    assert_eq!(status, 200);
    assert!(!has_kept(&site, media));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sweep_takes_the_editions_of_media_that_are_nowhere() {
    let site = site().await;
    let live = item(&site, "live", &[]).await;
    let live = replaced(&site, live, "live").await;
    let item = item(&site, "trashed", &[]).await;
    let trashed = replaced(&site, item, "trashed").await;
    let change = json!({ "kind": "delete" });
    let id = preview(&site, json!({ "id": [item] }), change).await["id"]
        .as_u64()
        .unwrap();
    assert_eq!(run(&site, id).await["status"], "done");
    let kept = [
        format!("caption-undo/{live}/en.json"),
        format!("caption-undo/{trashed}/en.json"),
        "caption-undo/notes/en.json".to_string(),
        "caption-undo/0900/en.json".to_string(),
    ];
    let lost = ["caption-undo/900/en.json", "caption-undo/900/_none.json"];
    for path in kept[2..].iter().map(String::as_str).chain(lost) {
        site.store.put(b"{}", path, None).unwrap();
    }
    let sweep = async |delete| {
        sweep::run(&SweepOptions {
            database: site.dir.path().join("romeka.db").into(),
            store: Some(site.files.clone()),
            delete,
            force: false,
            min_age: MIN_AGE,
        })
        .await
        .unwrap()
    };

    let dry = sweep(false).await;
    assert_eq!(dry.caption_folders, ["caption-undo/900"]);
    assert!(lost.iter().all(|path| site.store.exists(path).unwrap()));
    assert_eq!(sweep(true).await, dry);
    assert!(!has_kept(&site, 900));
    for path in kept {
        assert!(site.store.exists(&path).unwrap(), "{path}");
    }
    assert_eq!(sweep(true).await, SweepReport::default());
}
