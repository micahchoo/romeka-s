//! What the Image API reads from the store to answer: one read of the original
//! for all the tiles asked for together, and only the header for its size.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::iiif_fixture;
use crate::watched_store;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use axum::Router;
use axum::http::StatusCode;
use futures_util::future::join_all;
use iiif_fixture::{
    CURATOR_EMAIL, CURATOR_PASSWORD, IiifSeed, get, get_with_cookie, iiif_seed, image_size,
    send_bytes,
};
use omeka_media::iiif_image;
use omeka_media::store::Store;
use serde_json::json;
use watched_store::WatchedStore;

/// The seeded data behind a router that runs `on_original` before each read of
/// a whole original.
fn watched(seed: &IiifSeed, on_original: impl Fn() + Send + Sync + 'static) -> Router {
    common::router_with_any_store(
        seed.pool.clone(),
        Arc::new(WatchedStore {
            on_delete: None,
            inner: seed.store.clone(),
            on_range: |_| {},
            on_read: move |path: &str| {
                if path.starts_with("original/") {
                    on_original();
                }
            },
            on_write: None,
        }),
    )
}

/// The tiles of a screen are cut from one decode of the original, and a tile
/// asked for later is cut from a new one: no pixels are kept.
#[tokio::test]
async fn tiles_asked_for_together_read_the_original_once() {
    let seed = iiif_seed().await;
    let reads = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&reads);
    let app = watched(&seed, move || {
        count.fetch_add(1, Ordering::SeqCst);
        // Long enough for every request to arrive.
        std::thread::sleep(Duration::from_millis(500));
    });
    let tile = |x: u32, y: u32| {
        format!(
            "/iiif/image/3/{}/{x},{y},256,256/128,128/0/default.jpg",
            seed.media
        )
    };
    let answers = join_all((0..12).map(|n| {
        let uri = tile((n % 4) * 256, (n / 4) * 256);
        send_bytes(app.clone(), get(&uri))
    }))
    .await;
    for answer in &answers {
        assert_eq!(answer.status, StatusCode::OK);
        assert_eq!(image_size(&answer.body), (128, 128));
    }
    assert_eq!(reads.load(Ordering::SeqCst), 1);

    let later = send_bytes(app, get(&tile(64, 64))).await;
    assert_eq!(later.status, StatusCode::OK);
    assert_eq!(reads.load(Ordering::SeqCst), 2);
}

/// Who may see a picture is asked for each request, so a visitor gets no part
/// of the decode its owner has started.
#[tokio::test]
async fn a_visitor_gets_404_while_the_owner_decodes() {
    let seed = iiif_seed().await;
    let (started, mut decoding) = tokio::sync::mpsc::unbounded_channel();
    let (release, released) = mpsc::channel::<()>();
    let released = Mutex::new(released);
    let app = watched(&seed, move || {
        started.send(()).unwrap();
        released.lock().unwrap().recv().unwrap();
    });
    let cookie = common::login_cookie(app.clone(), CURATOR_EMAIL, CURATOR_PASSWORD).await;
    let uri = format!(
        "/iiif/image/3/{}/0,0,512,512/256,256/0/default.jpg",
        seed.private_media
    );
    let owner = tokio::spawn(send_bytes(app.clone(), get_with_cookie(&uri, &cookie)));
    decoding.recv().await.expect("the owner's decode runs");
    let visitor = send_bytes(app, get(&uri)).await;
    assert_eq!(visitor.status, StatusCode::NOT_FOUND);
    release.send(()).unwrap();
    assert_eq!(owner.await.unwrap().status, StatusCode::OK);
}

/// A file cut short is a 500 for every request that shares its decode, and the
/// next request reads the file again.
#[tokio::test]
async fn a_bad_file_answers_500_until_it_is_whole() {
    let seed = iiif_seed().await;
    let app = seed.app.clone();
    let uri = |size: u32| {
        format!(
            "/iiif/image/3/{}/0,0,600,600/{size},/0/default.jpg",
            seed.media
        )
    };
    let info = format!("/iiif/image/3/{}/info.json", seed.media);
    assert_eq!(
        send_bytes(app.clone(), get(&info)).await.status,
        StatusCode::OK
    );
    let original = seed.store.list("original").unwrap()[..]
        .iter()
        .map(|file| file.storage_path.clone())
        .collect::<Vec<_>>();
    let whole: Vec<_> = original
        .iter()
        .map(|path| (path, seed.store.read(path).unwrap()))
        .collect();
    for (path, bytes) in &whole {
        seed.store
            .put(&bytes[..bytes.len() / 2], path, None)
            .unwrap();
    }
    let (one, other) = (uri(300), uri(200));
    let answers = join_all([&one, &other].map(|uri| send_bytes(app.clone(), get(uri)))).await;
    for answer in answers {
        assert_eq!(answer.status, StatusCode::INTERNAL_SERVER_ERROR);
    }
    for (path, bytes) in &whole {
        seed.store.put(bytes, path, None).unwrap();
    }
    assert_eq!(send_bytes(app, get(&one)).await.status, StatusCode::OK);
}

/// A TIFF of one grey strip with its directory behind the pixels, as most
/// writers leave it.
fn tiff(width: u32, height: u32) -> Vec<u8> {
    let mut out = b"II*\0".to_vec();
    out.extend((8 + width * height).to_le_bytes());
    out.resize((8 + width * height) as usize, 90);
    let entries: [(u16, u32); 9] = [
        (256, width),
        (257, height),
        (258, 8),
        (259, 1),
        (262, 1),
        (273, 8),
        (277, 1),
        (278, height),
        (279, width * height),
    ];
    out.extend((entries.len() as u16).to_le_bytes());
    for (tag, value) in entries {
        out.extend(tag.to_le_bytes());
        out.extend(4_u16.to_le_bytes());
        out.extend(1_u32.to_le_bytes());
        out.extend(value.to_le_bytes());
    }
    out.extend([0; 4]);
    out
}

/// The size of a TIFF is read where its header points, not from the whole file,
/// and its tiles are cut from it.
#[tokio::test]
async fn the_size_of_a_tiff_does_not_read_the_file() {
    let seed = iiif_seed().await;
    let data = json!({
        "o:is_public": true,
        "o:media": [{"o:ingester": "upload", "file_index": 0, "o:is_public": true}],
    })
    .to_string();
    let created = common::send(
        seed.app.clone(),
        common::multipart_asset_request(
            &common::append_key("/api/items"),
            "map.tif",
            &tiff(1600, 1200),
            &data,
        ),
    )
    .await;
    assert!(created.status.is_success(), "{}", created.body);
    common::settle_derivatives(seed.pool.clone(), Arc::new(seed.store.clone())).await;
    let media = created.json()["o:media"][0]["o:id"].as_u64().unwrap();

    let reads = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&reads);
    let app = watched(&seed, move || {
        count.fetch_add(1, Ordering::SeqCst);
    });
    let info = send_bytes(
        app.clone(),
        get(&format!("/iiif/image/3/{media}/info.json")),
    )
    .await
    .json();
    assert_eq!(
        (&info["width"], &info["height"]),
        (&json!(1600), &json!(1200))
    );
    assert_eq!(reads.load(Ordering::SeqCst), 0);

    let tile = send_bytes(
        app,
        get(&format!(
            "/iiif/image/3/{media}/1024,1024,512,176/512,176/0/default.jpg"
        )),
    )
    .await;
    assert_eq!(tile.status, StatusCode::OK);
    assert_eq!(image_size(&tile.body), (512, 176));
    assert_eq!(reads.load(Ordering::SeqCst), 1);
}

/// A small size of the whole picture is made from the large derivative. A part
/// of the picture, or a size the derivative does not cover, is made from the
/// original, and so is every size when the derivative does not decode.
#[tokio::test]
async fn a_small_whole_picture_is_made_from_the_large_derivative() {
    let seed = iiif_seed().await;
    let reads = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&reads);
    let app = watched(&seed, move || {
        count.fetch_add(1, Ordering::SeqCst);
    });
    let ask = async |path: &str, size: (u32, u32), reads_after: usize| {
        let uri = format!("/iiif/image/3/{}/{path}/0/default.jpg", seed.media);
        let answer = send_bytes(app.clone(), get(&uri)).await;
        assert_eq!(answer.status, StatusCode::OK, "{path}");
        assert_eq!(image_size(&answer.body), size, "{path}");
        assert_eq!(reads.load(Ordering::SeqCst), reads_after, "{path}");
    };
    ask("full/300,225", (300, 225), 0).await;
    ask("full/!800,800", (800, 600), 0).await;
    ask("full/801,", (801, 601), 1).await;
    ask("0,0,600,450/300,", (300, 225), 2).await;
    for file in seed.store.list("large").unwrap() {
        seed.store
            .put(b"not a picture", &file.storage_path, None)
            .unwrap();
    }
    ask("full/200,", (200, 150), 3).await;
}

/// [`tiff`] with the lower half at `below`.
fn halves(width: u32, height: u32, below: u8) -> Vec<u8> {
    let mut picture = tiff(width, height);
    let pixels = &mut picture[8..(8 + width * height) as usize];
    pixels[(width * height / 2) as usize..].fill(below);
    picture
}

/// The brightness of an answer near its lower edge.
fn below(answer: &[u8]) -> u8 {
    let picture = iiif_image::decode(answer).unwrap().to_luma8();
    picture
        .get_pixel(picture.width() / 2, picture.height() - 8)
        .0[0]
}

/// The worker stores the full-size copy first and the large derivative of it
/// after. A tile asked for between the two is cut from the copy, because it is
/// stored. An answer that is not stored may come from the earlier derivative.
#[tokio::test]
async fn a_stored_overview_is_not_made_from_an_earlier_derivative() {
    let seed = iiif_seed().await;
    for file in seed.store.list("large").unwrap() {
        let copy = file.storage_path.replace("large/", "access/");
        seed.store
            .put(&halves(1200, 900, 250), &copy, None)
            .unwrap();
        seed.store
            .put(&halves(800, 600, 0), &file.storage_path, None)
            .unwrap();
    }
    // Only a file like this one gets a full-size copy.
    omeka_db::with_db!(&seed.pool, |db| sqlx::query(
        "UPDATE media SET media_type = 'image/x-nikon-nef', extension = 'nef'"
    )
    .execute(db)
    .await
    .map(drop))
    .unwrap();
    let ask = async |size: &str| {
        let uri = format!("/iiif/image/3/{}/full/{size}/0/default.jpg", seed.media);
        let answer = send_bytes(seed.app.clone(), get(&uri)).await;
        assert_eq!(answer.status, StatusCode::OK, "{size}");
        below(&answer.body)
    };
    assert!(ask("300,225").await > 200, "the overview shows the copy");
    assert!(
        ask("200,150").await < 50,
        "a passing answer is the derivative's"
    );
}

/// A large derivative that is made again at another size is used whole.
#[tokio::test]
async fn a_large_derivative_made_again_is_used_whole() {
    let seed = iiif_seed().await;
    let ask = async || {
        let uri = format!("/iiif/image/3/{}/full/200,150/0/default.jpg", seed.media);
        let answer = send_bytes(seed.app.clone(), get(&uri)).await;
        assert_eq!(answer.status, StatusCode::OK);
        assert_eq!(image_size(&answer.body), (200, 150));
        below(&answer.body)
    };
    ask().await;
    for file in seed.store.list("large").unwrap() {
        seed.store
            .put(&halves(1600, 1300, 250), &file.storage_path, None)
            .unwrap();
    }
    assert!(ask().await > 200, "the lower half is there");
}
