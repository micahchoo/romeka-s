//! The IIIF Image API routes at level 1 over a stored image: `info.json`, the
//! sizes and regions, the refusals, the answer cache, and visibility.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::iiif_fixture;

use axum::http::StatusCode;
use iiif_fixture::{HEIGHT, IiifSeed, WIDTH, get, iiif_seed, image_size, send_bytes};
use omeka_media::store::Store;
use serde_json::json;

/// `info.json` names a level 1 `ImageService3` at its own URL, the original's
/// size and the limits.
#[tokio::test]
async fn info_json_describes_the_original() {
    let seed = iiif_seed().await;
    let uri = format!("/iiif/image/3/{}/info.json", seed.media);
    let answer = send_bytes(seed.app, get(&uri)).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(
        answer.header("content-type"),
        Some("application/ld+json;profile=\"http://iiif.io/api/image/3/context.json\"")
    );
    assert_eq!(answer.header("access-control-allow-origin"), Some("*"));
    let info = answer.json();
    assert_eq!(info["@context"], "http://iiif.io/api/image/3/context.json");
    assert_eq!(
        info["id"],
        format!("http://localhost/iiif/image/3/{}", seed.media)
    );
    assert_eq!(info["type"], "ImageService3");
    assert_eq!(info["protocol"], "http://iiif.io/api/image");
    assert_eq!(info["profile"], "level1");
    assert_eq!(
        (info["width"].as_u64(), info["height"].as_u64()),
        (Some(u64::from(WIDTH)), Some(u64::from(HEIGHT)))
    );
}

/// A camera RAW file's sensor data does not decode here; its embedded preview
/// does. The access master is that preview at its own size and upright, so the
/// canvas and the Image API name the source's 1200x800 turned to 800x1200, not
/// the 533x800 the large derivative is capped at.
#[tokio::test]
async fn a_raw_file_serves_its_master_at_full_size() {
    let seed = iiif_seed().await;
    let bytes = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/media-kinds/image.nef"),
    )
    .expect("image.nef");
    let data = json!({
        "o:is_public": true,
        "o:media": [{"o:ingester": "upload", "file_index": 0, "o:is_public": true}],
    })
    .to_string();
    let created = common::send(
        seed.app.clone(),
        common::multipart_asset_request(
            &common::append_key("/api/items"),
            "image.nef",
            &bytes,
            &data,
        ),
    )
    .await;
    assert!(created.status.is_success(), "{}", created.body);
    // The create deferred the preview; the canvas and Image API read it, so
    // settle the queue as the worker would.
    common::settle_derivatives(seed.pool.clone(), std::sync::Arc::new(seed.store.clone())).await;
    let document = created.json();
    let item = document["o:id"].as_u64().expect("the item id");
    let media = document["o:media"][0]["o:id"]
        .as_u64()
        .expect("the media id");
    let media_doc = common::send(
        seed.app.clone(),
        common::get(&format!("/api/media/{media}"), true),
    )
    .await
    .json();
    assert_eq!(media_doc["o:media_type"], json!("image/x-nikon-nef"));

    let info = send_bytes(
        seed.app.clone(),
        get(&format!("/iiif/image/3/{media}/info.json")),
    )
    .await
    .json();
    assert_eq!(
        (info["width"].as_u64(), info["height"].as_u64()),
        (Some(800), Some(1200)),
        "the master is the preview turned upright, not the capped derivative"
    );
    let image = send_bytes(
        seed.app.clone(),
        get(&format!("/iiif/image/3/{media}/full/max/0/default.jpg")),
    )
    .await;
    assert_eq!(image_size(&image.body), (800, 1200));

    let manifest = send_bytes(seed.app, get(&format!("/iiif/3/item/{item}/manifest")))
        .await
        .json();
    let canvas = &manifest["items"][0];
    assert_eq!(
        (canvas["width"].as_u64(), canvas["height"].as_u64()),
        (Some(800), Some(1200))
    );
    assert_eq!(canvas["items"][0]["items"][0]["body"]["type"], "Image");
    assert_eq!(
        (
            canvas["items"][0]["items"][0]["body"]["width"].as_u64(),
            canvas["items"][0]["items"][0]["body"]["height"].as_u64()
        ),
        (Some(533), Some(800)),
        "the painted derivative is smaller than the canvas it sits in"
    );
}

/// A 16-bit TIFF has no decoder here, so its master comes from `vips`, at the
/// source's own 1200x800. The canvas is that size and the large derivative that
/// paints it is the capped 800x533.
#[tokio::test]
async fn a_16_bit_tiff_paints_its_master() {
    if omeka_media::tool::Tools::on_path().vips().is_none() {
        eprintln!("skipping: no vips on PATH");
        return;
    }
    let seed = iiif_seed().await;
    let bytes = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/media-kinds/image-deep.tif"),
    )
    .expect("image-deep.tif");
    let data = json!({
        "o:is_public": true,
        "o:media": [{"o:ingester": "upload", "file_index": 0, "o:is_public": true}],
    })
    .to_string();
    let created = common::send(
        seed.app.clone(),
        common::multipart_asset_request(
            &common::append_key("/api/items"),
            "image-deep.tif",
            &bytes,
            &data,
        ),
    )
    .await;
    assert!(created.status.is_success(), "{}", created.body);
    common::settle_derivatives(seed.pool.clone(), std::sync::Arc::new(seed.store.clone())).await;
    let document = created.json();
    let item = document["o:id"].as_u64().expect("the item id");
    let media = document["o:media"][0]["o:id"]
        .as_u64()
        .expect("the media id");

    let info = send_bytes(
        seed.app.clone(),
        get(&format!("/iiif/image/3/{media}/info.json")),
    )
    .await
    .json();
    assert_eq!(
        (info["width"].as_u64(), info["height"].as_u64()),
        (Some(1200), Some(800))
    );
    let image = send_bytes(
        seed.app.clone(),
        get(&format!("/iiif/image/3/{media}/full/max/0/default.jpg")),
    )
    .await;
    assert_eq!(image_size(&image.body), (1200, 800));

    let manifest = send_bytes(seed.app, get(&format!("/iiif/3/item/{item}/manifest")))
        .await
        .json();
    let canvas = &manifest["items"][0];
    assert_eq!(
        (canvas["width"].as_u64(), canvas["height"].as_u64()),
        (Some(1200), Some(800))
    );
}

/// Each region and size form answers an image of the size the specification
/// gives, in the requested format.
#[tokio::test]
async fn image_requests_answer_the_requested_size() {
    let seed = iiif_seed().await;
    for (path, media_type, size) in [
        ("full/max/0/default.jpg", "image/jpeg", (1200, 900)),
        ("full/600,/0/default.jpg", "image/jpeg", (600, 450)),
        ("full/,300/0/default.jpg", "image/jpeg", (400, 300)),
        ("full/300,100/0/default.jpg", "image/jpeg", (300, 100)),
        ("full/!300,300/0/default.jpg", "image/jpeg", (300, 225)),
        ("full/pct:25/0/default.jpg", "image/jpeg", (300, 225)),
        ("square/200,/0/default.jpg", "image/jpeg", (200, 200)),
        ("0,0,600,450/300,/0/default.png", "image/png", (300, 225)),
        (
            "1000,800,512,512/max/0/default.jpg",
            "image/jpeg",
            (200, 100),
        ),
    ] {
        let uri = format!("/iiif/image/3/{}/{path}", seed.media);
        let answer = send_bytes(seed.app.clone(), get(&uri)).await;
        assert_eq!(answer.status, StatusCode::OK, "{path}");
        assert_eq!(answer.header("content-type"), Some(media_type), "{path}");
        assert_eq!(image_size(&answer.body), size, "{path}");
    }
}

/// A request outside level 1, past the image or larger than the region is a
/// 400, and a media the caller may not see, or that is not a stored image, is
/// a 404.
#[tokio::test]
async fn image_requests_outside_the_service_are_refused() {
    let seed = iiif_seed().await;
    for path in [
        "full/1201,/0/default.jpg",
        "full/max/90/default.jpg",
        "full/max/0/gray.jpg",
        "full/max/0/default.gif",
        "1200,0,10,10/max/0/default.jpg",
        "pct:10,10,10,10/max/0/default.jpg",
    ] {
        let uri = format!("/iiif/image/3/{}/{path}", seed.media);
        assert_eq!(
            send_bytes(seed.app.clone(), get(&uri)).await.status,
            StatusCode::BAD_REQUEST,
            "{path}"
        );
    }
    for uri in [
        format!("/iiif/image/3/{}/info.json", seed.private_media),
        format!(
            "/iiif/image/3/{}/full/max/0/default.jpg",
            seed.private_media
        ),
        "/iiif/image/3/9999/info.json".to_string(),
    ] {
        assert_eq!(
            send_bytes(seed.app.clone(), get(&uri)).await.status,
            StatusCode::NOT_FOUND,
            "{uri}"
        );
    }
}

/// A tile is kept in the store under its request path, below the cache's
/// version segment, and a second request is served from there: with the
/// original gone, it still answers the same bytes.
#[tokio::test]
async fn a_second_request_is_served_from_the_cache() {
    let seed = iiif_seed().await;
    let tile = "512,0,512,512/512,512/0/default.jpg";
    let uri = format!("/iiif/image/3/{}/{tile}", seed.media);
    let first = send_bytes(seed.app.clone(), get(&uri)).await;
    assert_eq!(first.status, StatusCode::OK);
    let filename = original_name(&seed).await;
    let storage_id = filename.trim_end_matches(".png");
    assert_eq!(stored(&seed), [format!("{storage_id}/{tile}")]);
    seed.store.delete(&format!("original/{filename}")).unwrap();
    let second = send_bytes(seed.app, get(&uri)).await;
    assert_eq!(second.status, StatusCode::OK);
    assert_eq!(second.body, first.body);
}

/// The file name of the public media's original.
async fn original_name(seed: &IiifSeed) -> String {
    let media = common::send(
        seed.app.clone(),
        common::get(&format!("/api/media/{}", seed.media), true),
    )
    .await
    .json();
    media["o:filename"]
        .as_str()
        .expect("a stored file")
        .to_string()
}

/// The paths of the stored answers below the version segment, sorted.
fn stored(seed: &IiifSeed) -> Vec<String> {
    let root = seed.dir.path().join("iiif/v2");
    let mut folders = vec![root.clone()];
    let mut files = Vec::new();
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).into_iter().flatten() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                files.push(path.strip_prefix(&root).unwrap().display().to_string());
            }
        }
    }
    files.sort();
    files
}

/// Only the tiles `info.json` offers are stored, each once however it is
/// spelled. Every other region, size and format is answered the same way as
/// ever, and leaves no file.
#[tokio::test]
async fn only_the_offered_tiles_are_stored() {
    let seed = iiif_seed().await;
    let ask = async |path: &str, size: (u32, u32)| {
        let uri = format!("/iiif/image/3/{}/{path}", seed.media);
        let answer = send_bytes(seed.app.clone(), get(&uri)).await;
        assert_eq!(answer.status, StatusCode::OK, "{path}");
        assert_eq!(image_size(&answer.body), size, "{path}");
        answer.body
    };
    for (path, size) in [
        ("full/max/0/default.jpg", (1200, 900)),
        ("full/!1000,1000/0/default.jpg", (1000, 750)),
        ("full/200,/0/default.jpg", (200, 150)),
        ("square/300,/0/default.jpg", (300, 300)),
        ("10,10,512,512/512,512/0/default.jpg", (512, 512)),
        ("0,0,512,512/500,/0/default.jpg", (500, 500)),
        ("0,0,512,512/512,512/0/default.png", (512, 512)),
    ] {
        ask(path, size).await;
        assert_eq!(stored(&seed), [""; 0], "{path}");
    }
    let tile = ask("1024,512,176,388/176,388/0/default.jpg", (176, 388)).await;
    let spelled = ask("1024,512,512,512/max/0/default.jpg", (176, 388)).await;
    assert_eq!(tile, spelled);
    ask("0,0,1200,900/pct:25/0/default.jpg", (300, 225)).await;
    let id = original_name(&seed).await.replace(".png", "");
    assert_eq!(
        stored(&seed),
        [
            format!("{id}/1024,512,176,388/176,388/0/default.jpg"),
            format!("{id}/full/300,225/0/default.jpg"),
        ]
    );
}

/// A tile made before the worker stored a camera file's master was cut from the
/// 800 pixel derivative. The worker drops it, so the next answer is the master's.
#[tokio::test]
async fn the_worker_drops_the_tiles_made_before_the_master() {
    let seed = iiif_seed().await;
    let bytes = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/media-kinds/image.nef"),
    )
    .expect("image.nef");
    let data = json!({
        "o:is_public": true,
        "o:media": [{"o:ingester": "upload", "file_index": 0, "o:is_public": true}],
    })
    .to_string();
    let created = common::send(
        seed.app.clone(),
        common::multipart_asset_request(
            &common::append_key("/api/items"),
            "image.nef",
            &bytes,
            &data,
        ),
    )
    .await;
    assert!(created.status.is_success(), "{}", created.body);
    let media = created.json()["o:media"][0]["o:id"].as_u64().expect("id");
    let store = std::sync::Arc::new(seed.store.clone());
    common::settle_derivatives(seed.pool.clone(), store.clone()).await;
    let master = seed.store.list("access").unwrap().remove(0).storage_path;
    let storage_id = master
        .trim_start_matches("access/")
        .trim_end_matches(".jpg")
        .to_string();
    let uri = format!("/iiif/image/3/{media}/0,0,512,512/512,512/0/default.jpg");

    // As it was before the worker came to the copy: thumbnails and no master.
    seed.store.delete(&master).unwrap();
    omeka_db::with_db!(&seed.pool, |db| sqlx::query(
        "UPDATE romeka_media_derivative SET state = 'pending' WHERE kind = 'access_copy'"
    )
    .execute(db)
    .await
    .map(drop))
    .unwrap();
    let early = send_bytes(seed.app.clone(), get(&uri)).await;
    assert_eq!(early.status, StatusCode::OK);
    let overview = format!("/iiif/image/3/{media}/full/267,400/0/default.jpg");
    let overview = send_bytes(seed.app.clone(), get(&overview)).await;
    assert_eq!(overview.status, StatusCode::OK);
    assert_eq!(stored(&seed).len(), 2);
    let folder = || seed.store.list_folders("iiif/v2").unwrap();
    assert_eq!(folder(), [storage_id]);

    common::settle_derivatives(seed.pool.clone(), store).await;
    assert!(seed.store.exists(&master).unwrap(), "the master is back");
    assert!(folder().is_empty(), "the early tile is gone");
    let sharp = send_bytes(seed.app.clone(), get(&uri)).await;
    assert_eq!(sharp.status, StatusCode::OK);
    assert_ne!(sharp.body, early.body);
}
