//! An item as a list shows it: the card of a browse and of a browse preview,
//! and the hit of a search. A card reads the item's visible files, its custom
//! thumbnail, its values and, where a block asks, its item set.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use axum::Router;
use axum::http::StatusCode;
use common::{
    VISIBILITY_PASSWORD, VisibilitySeed, append_key, get, get_cookie, json_request, login_cookie,
    router, send, visibility_pool,
};
use omeka_db::ids::{ItemId, MediaId, ResourceId, SiteId, VocabularyId};
use omeka_db::repos::{AssetRepo, FulltextRepo, ItemRepo, ItemSetRepo, PropertyRepo, ValueRepo};
use omeka_db::rows::{
    FulltextSearchRow, NewAsset, NewItem, NewItemSet, NewProperty, NewResource, NewValue,
};
use serde_json::json;
use sqlx::SqlitePool;

/// The stored names `visibility_pool` gives the item's two files.
const PRIVATE_FILE: &str = "ffffffff";
const PUBLIC_FILE: &str = "eeeeeeee";

async fn run(pool: &SqlitePool, sql: &str, binds: &[u64]) {
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
    for bind in binds {
        query = query.bind(i64::try_from(*bind).unwrap());
    }
    query.execute(pool).await.unwrap();
}

async fn set_primary(pool: &SqlitePool, item: ItemId, media: MediaId) {
    let sql = "UPDATE item SET primary_media_id = ? WHERE id = ?";
    run(pool, sql, &[media.0, item.0]).await;
}

/// A second public item of the public site, with no file of its own.
async fn second_item(pool: &SqlitePool, vis: &VisibilitySeed, title: Option<&str>) -> ItemId {
    let item = ItemRepo::new(pool)
        .create(&NewItem {
            resource: NewResource {
                owner_id: Some(vis.owner),
                title: title.map(str::to_string),
                is_public: true,
                ..NewResource::default()
            },
            primary_media_id: None,
        })
        .await
        .unwrap()
        .id();
    ItemRepo::new(pool)
        .add_to_site(item, SiteId(vis.public_site))
        .await
        .unwrap();
    item
}

/// Add a Dublin Core property to the seeded ones and give a resource a public
/// literal value of it.
async fn describe(pool: &SqlitePool, resource: ResourceId, name: &str, text: &str) {
    let vocabulary: i64 = sqlx::query_scalar("SELECT id FROM vocabulary WHERE prefix = 'dcterms'")
        .fetch_one(pool)
        .await
        .unwrap();
    let property = PropertyRepo::new(pool)
        .create(&NewProperty {
            owner_id: None,
            vocabulary_id: VocabularyId(u64::try_from(vocabulary).unwrap()),
            local_name: name.to_string(),
            label: name.to_string(),
            comment: None,
        })
        .await
        .unwrap();
    ValueRepo::new(pool)
        .create(&NewValue {
            resource_id: resource,
            property_id: property.id,
            value_resource_id: None,
            value_annotation_id: None,
            r#type: "literal".to_string(),
            lang: None,
            value: Some(text.to_string()),
            uri: None,
            is_public: true,
        })
        .await
        .unwrap();
}

/// The page as a visitor and as the owner of the site and its items read it.
async fn both(app: &Router, uri: &str) -> [String; 2] {
    let visitor = send(app.clone(), get(uri, false)).await;
    let cookie = login_cookie(app.clone(), "vis-owner@example.com", VISIBILITY_PASSWORD).await;
    let owner = send(app.clone(), get_cookie(uri, &cookie)).await;
    [visitor, owner].map(|answer| {
        assert_eq!(answer.status, StatusCode::OK, "{uri}: {}", answer.body);
        answer.body
    })
}

/// The list entry of one item.
fn card(body: &str, item: ItemId) -> &str {
    let link = format!("/item/{}\"", item.0);
    body.split("<li")
        .skip(1)
        .find(|entry| entry.contains("resource-") && entry.contains(&link))
        .and_then(|entry| entry.split("</li>").next())
        .unwrap_or_else(|| panic!("no card for item {}: {body}", item.0))
}

const BROWSE: &str = "/s/vis-pub/item";

/// `ItemRepresentation::primaryMedia`: a primary media the caller cannot see
/// gives no media, and the item's other file does not stand in for it.
#[tokio::test]
async fn a_hidden_primary_media_leaves_the_card_without_a_picture() {
    let (pool, vis) = visibility_pool().await;
    set_primary(&pool, vis.item, vis.media_private).await;
    let [visitor, owner] = both(&router(pool), BROWSE).await;

    let seen = card(&visitor, vis.item);
    assert!(!seen.contains("<img"), "{seen}");
    assert!(!seen.contains(PRIVATE_FILE), "{seen}");
    assert!(!seen.contains(PUBLIC_FILE), "{seen}");
    let seen = card(&owner, vis.item);
    assert!(
        seen.contains(PRIVATE_FILE) && seen.contains("alt=\"\""),
        "{seen}"
    );
}

/// Upstream data can name a primary media that belongs to another item.
#[tokio::test]
async fn a_primary_media_of_another_item_gives_the_card_its_picture() {
    let (pool, vis) = visibility_pool().await;
    let other = second_item(&pool, &vis, Some("Vis borrower")).await;
    set_primary(&pool, other, vis.media_public).await;
    let [visitor, _] = both(&router(pool), BROWSE).await;
    let seen = card(&visitor, other);
    assert!(seen.contains(PUBLIC_FILE), "{seen}");
}

#[tokio::test]
async fn a_card_counts_only_the_files_the_reader_can_see() {
    let (pool, vis) = visibility_pool().await;
    let [visitor, owner] = both(&router(pool.clone()), BROWSE).await;
    assert!(
        !card(&visitor, vis.item).contains("resource-meta-files"),
        "one visible file is not counted out"
    );
    let seen = card(&owner, vis.item);
    assert!(seen.contains("2 files"), "{seen}");
}

/// A custom thumbnail wins over the files, on a card and on a search hit.
#[tokio::test]
async fn a_custom_thumbnail_wins_over_the_files() {
    let (pool, vis) = visibility_pool().await;
    let asset = AssetRepo::new(&pool)
        .create(&NewAsset {
            owner_id: None,
            name: "cover.png".to_string(),
            media_type: "image/png".to_string(),
            storage_id: "cover0001".to_string(),
            extension: Some("png".to_string()),
            alt_text: Some("A cover".to_string()),
        })
        .await
        .unwrap();
    let sql = "UPDATE resource SET thumbnail_id = ? WHERE id = ?";
    run(&pool, sql, &[asset.id.0, vis.item.0]).await;
    FulltextRepo::new(&pool)
        .save(&FulltextSearchRow {
            id: vis.item.as_resource(),
            resource: "items".to_string(),
            owner_id: None,
            is_public: true,
            title: Some("Vis item".to_string()),
            text: Some("Vis item".to_string()),
        })
        .await
        .unwrap();
    let app = router(pool);

    let [visitor, _] = both(&app, BROWSE).await;
    let seen = card(&visitor, vis.item);
    assert!(seen.contains("cover0001.png"), "{seen}");
    assert!(!seen.contains(PUBLIC_FILE), "{seen}");

    let [hits, _] = both(&app, "/s/vis-pub/search?fulltext_search=vis").await;
    assert!(hits.contains("cover0001.png"), "{hits}");
    assert!(!hits.contains(PUBLIC_FILE), "{hits}");
}

#[tokio::test]
async fn an_untitled_item_is_named_by_its_identifier() {
    let (pool, vis) = visibility_pool().await;
    let item = second_item(&pool, &vis, None).await;
    describe(&pool, item.as_resource(), "identifier", "ACC.1894.7").await;
    let [visitor, _] = both(&router(pool), BROWSE).await;
    let seen = card(&visitor, item);
    assert!(seen.contains("ACC.1894.7"), "{seen}");
}

/// A preview and a timeline of one page run the same stored query. The preview
/// can name each item's item set, and the timeline reads its date.
#[tokio::test]
async fn a_preview_and_a_timeline_of_one_query_each_show_their_part() {
    let (pool, vis) = visibility_pool().await;
    describe(&pool, vis.item.as_resource(), "date", "1894-06").await;
    // The hidden set comes first, so the visitor's card names the next one.
    for (title, is_public) in [("Hidden shelf", false), ("Open shelf", true)] {
        let set = ItemSetRepo::new(&pool)
            .create(&NewItemSet {
                resource: NewResource {
                    owner_id: Some(vis.owner),
                    title: Some(title.to_string()),
                    is_public,
                    ..NewResource::default()
                },
                is_open: true,
            })
            .await
            .unwrap();
        let sql = "INSERT INTO item_item_set (item_id, item_set_id) VALUES (?, ?)";
        run(&pool, sql, &[vis.item.0, set.id().0]).await;
    }
    let app = router(pool);
    // The write stores each block's plain rendering, which the page needs.
    let page = json!({
        "o:site": { "o:id": vis.public_site },
        "o:title": "Lists",
        "o:slug": "lists",
        "o:is_public": true,
        "o:block": [
            {
                "o:layout": "browsePreview",
                "o:data": { "resource_type": "items", "query": "is_public=1" },
                "o:layout_data": { "romeka": {
                    "block": "browsePreview", "v": 2,
                    "settings": { "details": ["item_set"] },
                } },
            },
            {
                "o:layout": "html",
                "o:data": {},
                "o:layout_data": { "romeka": {
                    "block": "timeline", "v": 2,
                    "settings": { "source": "query", "query": "is_public=1" },
                } },
            },
        ],
    });
    let created = send(
        app.clone(),
        json_request("POST", &append_key("/api/site_pages"), &page.to_string()),
    )
    .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);

    let [visitor, owner] = both(&app, "/s/vis-pub/page/lists").await;
    let shelf = |name: &str| format!("<span class=\"resource-meta-item-set\">{name}</span>");
    assert!(visitor.contains(&shelf("Open shelf")), "{visitor}");
    assert!(!visitor.contains("Hidden shelf"), "{visitor}");
    assert!(owner.contains(&shelf("Hidden shelf")), "{owner}");
    for body in [&visitor, &owner] {
        assert!(
            body.contains("<p class=\"romeka-timeline-date\">1894-06</p>"),
            "{body}"
        );
    }
}
