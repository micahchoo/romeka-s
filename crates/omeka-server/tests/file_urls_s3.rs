//! The file URLs the API and the public site render on an S3 store: an
//! original is always signed, a thumbnail is plain only when its media and its
//! item are public, and a private resource's URL reaches only a caller who may
//! see the resource.
//!
//! No request reaches the endpoint: every row says it has thumbnails, so the
//! documents never ask the store whether the files exist.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use omeka_api::jsonld::BaseUrl;
use omeka_db::ids::{ItemId, MediaId, UserId};
use omeka_db::repos::MediaRepo;
use omeka_db::rows::{NewMedia, NewResource};
use omeka_media::store::{S3Config, S3Store};
use omeka_site::blocks::romeka::plain_hash;
use serde_json::Value;

use common::{
    OWNER_KEY_CREDENTIAL, OWNER_KEY_IDENTITY, VISIBILITY_PASSWORD, get, get_cookie, get_keyed,
    login_cookie, send, visibility_pool,
};

const BUCKET_URL: &str = "http://127.0.0.1:9/romeka";

fn s3_store() -> Arc<S3Store> {
    Arc::new(
        S3Store::new(S3Config {
            endpoint: "http://127.0.0.1:9".parse().unwrap(),
            bucket: "romeka".to_string(),
            region: "us-east-1".to_string(),
            access_key: "AKIDEXAMPLE".to_string(),
            secret_key: "file-urls-secret".to_string(),
            public_base: None,
            url_ttl: Duration::from_secs(900),
        })
        .unwrap(),
    )
}

struct Scene {
    app: Router,
    pool: sqlx::SqlitePool,
    page: u64,
    owner: UserId,
    owner_email: &'static str,
    item: ItemId,
    private_item: ItemId,
    media_public: MediaId,
    media_private: MediaId,
    /// A public media on the private item.
    media_in_private_item: MediaId,
}

async fn scene() -> Scene {
    let (pool, vis) = visibility_pool().await;
    let media_in_private_item = add_media(&pool, vis.private_item, vis.owner, "dddddddd").await;
    let app = omeka_server::build_router_with_store(
        pool.clone(),
        BaseUrl::parse("http://localhost").unwrap(),
        s3_store(),
    );
    Scene {
        app,
        pool,
        page: vis.public_page,
        owner: vis.owner,
        owner_email: vis.owner_email,
        item: vis.item,
        private_item: vis.private_item,
        media_public: vis.media_public,
        media_private: vis.media_private,
        media_in_private_item,
    }
}

async fn add_media(pool: &sqlx::SqlitePool, item: ItemId, owner: UserId, storage: &str) -> MediaId {
    MediaRepo::new(pool)
        .create(&NewMedia {
            resource: NewResource {
                owner_id: Some(owner),
                title: Some("Public media of a private item".to_string()),
                is_public: true,
                ..NewResource::default()
            },
            item_id: item,
            ingester: "upload".to_string(),
            renderer: "file".to_string(),
            media_type: Some("image/jpeg".to_string()),
            storage_id: Some(storage.to_string()),
            extension: Some("jpg".to_string()),
            has_original: true,
            has_thumbnails: true,
            ..NewMedia::default()
        })
        .await
        .unwrap()
        .id()
}

fn is_signed(url: &str, path: &str) -> bool {
    url.starts_with(&format!("{BUCKET_URL}/{path}?")) && url.contains("X-Amz-Signature=")
}

fn is_plain(url: &str, path: &str) -> bool {
    url == format!("{BUCKET_URL}/{path}")
}

fn json(body: &str) -> Value {
    serde_json::from_str(body).unwrap()
}

#[tokio::test]
async fn the_api_signs_originals_and_private_thumbnails_and_leaves_public_thumbnails_plain() {
    let scene = scene().await;

    let answer = send(
        scene.app.clone(),
        get(&format!("/api/media/{}", scene.media_public.0), false),
    )
    .await;
    assert_eq!(answer.status, 200, "{}", answer.body);
    let media = json(&answer.body);
    let original = media["o:original_url"].as_str().unwrap();
    assert!(is_signed(original, "original/eeeeeeee.jpg"), "{original}");
    assert!(original.contains("X-Amz-Expires=900"), "{original}");
    assert!(
        original.contains("response-content-type=image%2Fjpeg"),
        "the bucket answers with the stored type: {original}"
    );
    assert!(
        original.contains("response-content-disposition=inline%3B%20filename%3D%22eeeeeeee.jpg%22"),
        "and with the source's name: {original}"
    );
    for kind in ["large", "medium", "square"] {
        let path = format!("{kind}/eeeeeeee.jpg");
        let url = media["o:thumbnail_urls"][kind].as_str().unwrap();
        assert!(is_plain(url, &path), "{url}");
        let display = media["thumbnail_display_urls"][kind].as_str().unwrap();
        assert!(is_plain(display, &path), "{display}");
    }
    assert!(!answer.body.contains("file-urls-secret"));

    let hidden = send(
        scene.app.clone(),
        get(&format!("/api/media/{}", scene.media_private.0), false),
    )
    .await;
    assert_eq!(hidden.status, 404);
    assert!(!hidden.body.contains("ffffffff"), "{}", hidden.body);

    let owned = send(
        scene.app.clone(),
        get_keyed(
            &format!("/api/media/{}", scene.media_private.0),
            OWNER_KEY_IDENTITY,
            OWNER_KEY_CREDENTIAL,
        ),
    )
    .await;
    assert_eq!(owned.status, 200, "{}", owned.body);
    let square = json(&owned.body)["o:thumbnail_urls"]["square"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(is_signed(&square, "square/ffffffff.jpg"), "{square}");

    let in_private_item = send(
        scene.app.clone(),
        get_keyed(
            &format!("/api/media/{}", scene.media_in_private_item.0),
            OWNER_KEY_IDENTITY,
            OWNER_KEY_CREDENTIAL,
        ),
    )
    .await;
    assert_eq!(in_private_item.status, 200, "{}", in_private_item.body);
    let square = json(&in_private_item.body)["o:thumbnail_urls"]["square"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        is_signed(&square, "square/dddddddd.jpg"),
        "a public media of a private item is private: {square}"
    );

    let item = send(
        scene.app.clone(),
        get(&format!("/api/items/{}", scene.item.0), false),
    )
    .await;
    assert_eq!(item.status, 200, "{}", item.body);
    let square = json(&item.body)["thumbnail_display_urls"]["square"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(is_plain(&square, "square/eeeeeeee.jpg"), "{square}");
    assert!(!item.body.contains("ffffffff"), "{}", item.body);
}

#[tokio::test]
async fn the_site_renders_signed_urls_only_to_a_viewer_who_may_see_the_resource() {
    let scene = scene().await;

    // The item page shows its first visible file whole: the public media's large
    // thumbnail is a plain URL, the private media's does not reach the page, and
    // the file itself opens its media page rather than the signed original.
    let page = send(
        scene.app.clone(),
        get(&format!("/s/vis-pub/item/{}", scene.item.0), false),
    )
    .await;
    assert_eq!(page.status, 200);
    assert!(
        page.body
            .contains(&format!("src=\"{BUCKET_URL}/large/eeeeeeee.jpg\"")),
        "a public thumbnail is plain"
    );
    assert!(
        page.body
            .contains(&format!("/s/vis-pub/media/{}", scene.media_public.0)),
        "the file opens its media page"
    );
    assert!(!page.body.contains("ffffffff"), "a private media stays out");

    // The media page links the original, which is always signed.
    let media_page = send(
        scene.app.clone(),
        get(&format!("/s/vis-pub/media/{}", scene.media_public.0), false),
    )
    .await;
    assert_eq!(media_page.status, 200);
    assert!(
        media_page
            .body
            .contains(&format!("{BUCKET_URL}/original/eeeeeeee.jpg?X-Amz-")),
        "a public original is signed"
    );

    let path = format!("/s/vis-pub/item/{}", scene.private_item.0);
    let anonymous = send(scene.app.clone(), get(&path, false)).await;
    assert_eq!(anonymous.status, 404);
    assert!(!anonymous.body.contains("dddddddd"));

    let cookie = login_cookie(scene.app.clone(), scene.owner_email, VISIBILITY_PASSWORD).await;
    let owned = send(scene.app.clone(), get_cookie(&path, &cookie)).await;
    assert_eq!(owned.status, 200, "{}", owned.body);
    assert!(
        owned
            .body
            .contains(&format!("{BUCKET_URL}/large/dddddddd.jpg?X-Amz-")),
        "a private item's thumbnail is signed for its owner"
    );
    assert!(
        !owned
            .body
            .contains(&format!("{BUCKET_URL}/large/dddddddd.jpg\"")),
        "and never plain"
    );
}

/// `ResourceVisibilityFilter` hides an attachment whose item or file the reader may not see. A file
/// is as private as its own item, whichever item the attachment names.
#[tokio::test]
async fn a_page_block_signs_the_files_of_private_records_for_who_may_see_them() {
    let scene = scene().await;
    let (item, hidden) = (scene.item.0, scene.private_item.0);
    let (open, private) = (scene.media_public.0, scene.media_private.0);
    let inside = scene.media_in_private_item.0;
    let elsewhere = add_media(&scene.pool, scene.private_item, scene.owner, "cccccccc").await;
    let sql = format!(
        "INSERT INTO site_page_block (id, page_id, layout, data, position) \
         VALUES (701, {page}, 'media', '{{}}', 1), (702, {page}, 'media', '{{}}', 2); \
         INSERT INTO site_block_attachment (block_id, item_id, media_id, caption, position) \
         VALUES (701, {item}, {open}, '', 1), (701, {item}, {private}, '', 2), \
         (701, {hidden}, {inside}, '', 3), (702, {item}, {elsewhere}, '', 1)",
        page = scene.page,
        elsewhere = elsewhere.0
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(&scene.pool)
        .await
        .unwrap();
    let path = "/s/vis-pub/page/vis-pub-public";
    let thumbnail = |storage: &str, end: &str| format!("{BUCKET_URL}/square/{storage}.jpg{end}");

    let visitor = send(scene.app.clone(), get(path, false)).await;
    assert_eq!(visitor.status, 200, "{}", visitor.body);
    assert!(visitor.body.contains(&thumbnail("eeeeeeee", "\"")));
    for storage in ["ffffffff", "dddddddd", "cccccccc"] {
        assert!(!visitor.body.contains(storage), "{}", visitor.body);
    }

    let cookie = login_cookie(scene.app.clone(), scene.owner_email, VISIBILITY_PASSWORD).await;
    let owner = send(scene.app, get_cookie(path, &cookie)).await;
    assert_eq!(owner.status, 200, "{}", owner.body);
    assert!(owner.body.contains(&thumbnail("eeeeeeee", "\"")));
    for storage in ["ffffffff", "dddddddd", "cccccccc"] {
        assert!(owner.body.contains(&thumbnail(storage, "?X-Amz-")));
        assert!(!owner.body.contains(&thumbnail(storage, "\"")));
    }
}

/// A gallery signs a picture unless the file and its item are both public, also when the item is
/// not one the gallery names.
#[tokio::test]
async fn a_gallery_signs_the_pictures_of_private_records_for_who_may_see_them() {
    let scene = scene().await;
    let elsewhere = add_media(&scene.pool, scene.private_item, scene.owner, "cccccccc").await;
    let pictures = [
        (scene.item, scene.media_public),
        (scene.item, scene.media_private),
        (scene.item, elsewhere),
        (scene.private_item, scene.media_in_private_item),
    ]
    .map(|(item, media)| serde_json::json!({"item": item.0, "media": media.0}));
    let carrier = |media: &[Value]| {
        serde_json::json!({"romeka": {"block": "gallery", "v": 2, "plain_hash": plain_hash(""),
            "settings": {"source": "media", "media": media}}})
        .to_string()
    };
    // The second gallery names a public item with a file of the private one.
    for (id, media) in [
        (701, &pictures[..2]),
        (702, &pictures[2..3]),
        (703, &pictures[3..]),
    ] {
        sqlx::query(
            "INSERT INTO site_page_block (id, page_id, layout, data, layout_data, position) \
             VALUES (?, ?, 'html', '{\"html\": \"\"}', ?, ?)",
        )
        .bind(id)
        .bind(i64::try_from(scene.page).unwrap())
        .bind(carrier(media))
        .bind(id)
        .execute(&scene.pool)
        .await
        .unwrap();
    }
    let path = "/s/vis-pub/page/vis-pub-public";
    let picture = |storage: &str, end: &str| format!("{BUCKET_URL}/large/{storage}.jpg{end}");

    let visitor = send(scene.app.clone(), get(path, false)).await;
    assert_eq!(visitor.status, 200, "{}", visitor.body);
    assert!(
        visitor.body.contains(&picture("eeeeeeee", "\"")),
        "{}",
        visitor.body
    );
    for storage in ["ffffffff", "dddddddd", "cccccccc"] {
        assert!(!visitor.body.contains(storage), "{}", visitor.body);
    }

    let cookie = login_cookie(scene.app.clone(), scene.owner_email, VISIBILITY_PASSWORD).await;
    let owner = send(scene.app, get_cookie(path, &cookie)).await;
    assert_eq!(owner.status, 200, "{}", owner.body);
    assert!(owner.body.contains(&picture("eeeeeeee", "\"")));
    for storage in ["ffffffff", "dddddddd", "cccccccc"] {
        assert!(
            owner.body.contains(&picture(storage, "?X-Amz-")),
            "{storage}: {}",
            owner.body
        );
        assert!(!owner.body.contains(&picture(storage, "\"")), "{storage}");
    }
}
