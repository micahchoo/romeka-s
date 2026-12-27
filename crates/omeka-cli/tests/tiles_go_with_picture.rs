//! The tiles made for the zoom viewer go with their picture: at a delete, at the move to the
//! trash, at a purge, and when the picture gets its full-size copy. Here the tiles are asked for
//! over the server's own route, and each picture is a few made-up pixels.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::bulk_site;
use crate::import_site;

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use bulk_site::*;
use import_site::PNG;
use omeka_db::ids::ItemId;
use omeka_db::repos::MediaRepo;
use omeka_db::rows::{NewMedia, NewResource};
use omeka_media::store::Store;
use serde_json::json;
use tokio::io::AsyncWriteExt;

const TILE: &str = "full/max/0/default.jpg";
const WAIT: Duration = Duration::from_secs(20);

fn picture(item: u64, storage_id: &str, media_type: &str, extension: &str) -> NewMedia {
    NewMedia {
        resource: NewResource {
            is_public: true,
            ..NewResource::default()
        },
        item_id: ItemId(item),
        ingester: "upload".to_string(),
        renderer: "file".to_string(),
        media_type: Some(media_type.to_string()),
        storage_id: Some(storage_id.to_string()),
        extension: Some(extension.to_string()),
        size: Some(PNG.len() as i64),
        has_original: true,
        has_thumbnails: true,
        ..NewMedia::default()
    }
}

/// A stored picture of `item`, as its media id.
async fn add(site: &Site, item: u64, storage_id: &str) -> u64 {
    site.store
        .put(PNG, &format!("original/{storage_id}.png"), None)
        .unwrap();
    for kind in ["large", "medium", "square"] {
        site.store
            .put(PNG, &format!("{kind}/{storage_id}.jpg"), None)
            .unwrap();
    }
    MediaRepo::new(&site.pool)
        .create(&picture(item, storage_id, "image/png", "png"))
        .await
        .unwrap()
        .resource
        .id
        .0
}

/// Ask for one tile of a media, as a visitor's viewer does.
async fn view(site: &Site, media: u64) -> u16 {
    site.send("GET", &format!("/iiif/image/3/{media}/{TILE}"), None)
        .await
        .status
}

/// An item with one picture somebody looked at: the item and the media.
async fn viewed(site: &Site, storage_id: &str) -> (u64, u64) {
    let item = item(site, storage_id, &[]).await;
    let media = add(site, item, storage_id).await;
    assert_eq!(view(site, media).await, 200);
    assert!(has_tiles(site, storage_id), "the tile is kept");
    // Earlier versions stored every answer, also at sizes `info.json` does not offer.
    let other = format!("iiif/v2/{storage_id}/square/!7,7/0/default.png");
    site.store.put(PNG, &other, None).unwrap();
    (item, media)
}

fn has_tiles(site: &Site, storage_id: &str) -> bool {
    site.files.join("iiif/v2").join(storage_id).exists()
}

async fn to_the_trash(site: &Site, item: u64) -> u64 {
    preview(site, json!({ "id": [item] }), json!({ "kind": "delete" })).await["id"]
        .as_u64()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delete_takes_the_tiles_of_its_own_pictures() {
    let site = site().await;
    let (_, media) = viewed(&site, "abc").await;
    viewed(&site, "abcd").await;
    let (item, _) = viewed(&site, "one").await;
    let second = add(&site, item, "two").await;
    assert_eq!(view(&site, second).await, 200);

    let (status, _) = admin(&site, "DELETE", &format!("/api/media/{media}"), None).await;
    assert_eq!(status, 200);
    assert!(!has_tiles(&site, "abc"));
    assert!(has_tiles(&site, "abcd") && has_tiles(&site, "one"));

    let (status, _) = admin(&site, "DELETE", &format!("/api/items/{item}"), None).await;
    assert_eq!(status, 200);
    assert!(!has_tiles(&site, "one") && !has_tiles(&site, "two"));
    assert!(has_tiles(&site, "abcd"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_store_that_keeps_the_tiles_does_not_stop_a_delete() {
    let site = site().await;
    let (item, media) = viewed(&site, "kept").await;
    let (trashed, _) = viewed(&site, "trashed").await;
    site.store.keeps_folders.store(true, Ordering::SeqCst);

    let (status, _) = admin(&site, "DELETE", &format!("/api/media/{media}"), None).await;
    assert_eq!(status, 200);
    let (gone, _) = admin(&site, "GET", &format!("/api/media/{media}"), None).await;
    assert_eq!(gone, 404);
    let (still, _) = admin(&site, "GET", &format!("/api/items/{item}"), None).await;
    assert_eq!(still, 200);
    let id = to_the_trash(&site, trashed).await;
    assert_eq!(run(&site, id).await["status"], "done");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tile_stored_after_its_picture_went_goes_too() {
    let site = site().await;
    for (storage_id, trash) in [("deleted", false), ("trashed", true)] {
        let item = item(&site, storage_id, &[]).await;
        let media = add(&site, item, storage_id).await;
        let held = site.store.hold_tile();
        // A browser that gives up on the tile before it is stored.
        let mut browser = tokio::net::TcpStream::connect(site.addr).await.unwrap();
        browser
            .write_all(
                format!("GET /iiif/image/3/{media}/{TILE} HTTP/1.1\r\nHost: localhost\r\n\r\n")
                    .as_bytes(),
            )
            .await
            .unwrap();
        held.reached.recv_timeout(WAIT).expect("the tile is made");
        drop(browser);

        if trash {
            let id = to_the_trash(&site, item).await;
            assert_eq!(run(&site, id).await["status"], "done");
        } else {
            let (status, _) = admin(&site, "DELETE", &format!("/api/items/{item}"), None).await;
            assert_eq!(status, 200);
        }
        drop(held.release);
        held.stored.recv_timeout(WAIT).expect("the tile is stored");
        let deadline = Instant::now() + WAIT;
        while has_tiles(&site, storage_id) {
            assert!(Instant::now() < deadline, "{storage_id} left its tile");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_trash_keeps_no_tiles_and_an_undo_lets_them_be_made_again() {
    let site = site().await;
    let (item, media) = viewed(&site, "back").await;
    let id = to_the_trash(&site, item).await;
    assert_eq!(run(&site, id).await["status"], "done");
    assert!(!has_tiles(&site, "back"));
    assert!(!site.files.join("trash/iiif").exists());

    assert_eq!(undo(&site, id, false).await["status"], "undone");
    assert_eq!(site.store.read("original/back.png").unwrap(), PNG);
    assert!(!has_tiles(&site, "back"));
    assert_eq!(view(&site, media).await, 200);
    assert!(has_tiles(&site, "back"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_purge_takes_the_tiles_a_delete_that_stopped_left_unless_a_picture_has_the_id() {
    let site = site().await;
    for (storage_id, taken) in [("left", false), ("taken", true)] {
        let (item, _) = viewed(&site, storage_id).await;
        // The folder of the trash cannot be made, so the run ends between the rows and the files.
        let trash = site.files.join("trash");
        let _ = std::fs::remove_dir_all(&trash);
        std::fs::write(&trash, b"in the way").unwrap();
        let id = to_the_trash(&site, item).await;
        assert_eq!(run(&site, id).await["status"], "failed");
        std::fs::remove_file(&trash).unwrap();
        assert!(!has_tiles(&site, storage_id), "they go before the files");
        // As a process that died before that leaves it.
        let tile = format!("iiif/v2/{storage_id}/{TILE}");
        site.store.put(PNG, &tile, None).unwrap();
        if taken {
            let other = bulk_site::item(&site, "other", &[]).await;
            add(&site, other, storage_id).await;
        }
        let (status, _) = admin(&site, "POST", "/api/romeka/bulk/trash/purge", None).await;
        assert_eq!(status, 200);
        assert_eq!(has_tiles(&site, storage_id), taken);
    }
}

/// Until its full-size copy exists, a camera file is shown from its large thumbnail. A tile cut
/// from that, and stored after the copy arrived, would stay in place of the sharp one.
#[tokio::test(flavor = "multi_thread")]
async fn a_tile_cut_before_the_full_size_copy_does_not_outlive_its_arrival() {
    let site = site().await;
    let item = item(&site, "camera", &[]).await;
    site.store.put(PNG, "large/camera.jpg", None).unwrap();
    let media = MediaRepo::new(&site.pool)
        .create(&picture(item, "camera", "image/x-nikon-nef", "nef"))
        .await
        .unwrap()
        .resource
        .id
        .0;
    let held = site.store.hold_tile();
    let store = site.store.clone();
    let copy = tokio::task::spawn_blocking(move || {
        held.reached.recv_timeout(WAIT).expect("the tile is made");
        store.put(PNG, "access/camera.jpg", None).unwrap();
        drop(held.release);
    });
    assert_eq!(view(&site, media).await, 200);
    copy.await.unwrap();
    assert!(!has_tiles(&site, "camera"));
    assert_eq!(view(&site, media).await, 200);
    assert!(has_tiles(&site, "camera"), "cut from the copy, so it stays");
}
