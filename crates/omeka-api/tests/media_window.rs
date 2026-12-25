//! The media list's SQL window answers what its in-memory path answers.
//!
//! `search_media` reads a page in id order straight from SQL (`read::window`) and keeps the
//! in-memory path for every other shape. A media list keeps a row by the visibility and owner of
//! the media and of its item. The seed crosses the two, so a rule that reads only one fails here.
//!
//! The in-memory path is forced with `id[]` naming every media: it excludes nothing, and an id
//! list is one of the shapes the window declines.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use omeka_api::auth::Actor;
use omeka_api::jsonld::BaseUrl;
use omeka_api::read::response::TOTAL_RESULTS_HEADER;
use omeka_api::read::{Api, Params};
use omeka_db::ids::{ItemId, SiteId, UserId};
use omeka_db::repos::{ItemRepo, ItemSiteRepo, MediaRepo, SiteRepo, UserRepo};
use omeka_db::rows::{ItemSiteRow, NewItem, NewMedia, NewResource, NewSite, NewUser};
use omeka_db::{DbPool, migrate, open_memory};
use serde_json::Value;
use sqlx::SqlitePool;

struct Seeded {
    id: u64,
    is_public: bool,
    owner: Option<UserId>,
    item_is_public: bool,
    item_owner: UserId,
}

struct Seed {
    admin: UserId,
    author: UserId,
    reader: UserId,
    items: Vec<ItemId>,
    site: SiteId,
    /// On each of a public item, a private item and the author's private item: a public and a
    /// private media of the admin, of the author and of nobody.
    media: Vec<Seeded>,
}

impl Seed {
    fn callers(&self) -> Vec<Actor> {
        vec![
            Actor::new(self.admin, "global_admin"),
            Actor::new(self.author, "author"),
            Actor::new(self.reader, "researcher"),
            Actor::anonymous(),
        ]
    }
}

async fn user(pool: &SqlitePool, email: &str, role: &str) -> UserId {
    UserRepo::new(pool)
        .create(&NewUser {
            email: email.to_string(),
            name: email.to_string(),
            password_hash: None,
            role: role.to_string(),
            is_active: true,
            created: None,
        })
        .await
        .unwrap()
        .id
}

async fn item(pool: &SqlitePool, owner: UserId, is_public: bool) -> ItemId {
    ItemRepo::new(pool)
        .create(&NewItem {
            resource: NewResource {
                owner_id: Some(owner),
                is_public,
                ..NewResource::default()
            },
            primary_media_id: None,
        })
        .await
        .unwrap()
        .id()
}

async fn open_seeded() -> (SqlitePool, Seed) {
    let pool = open_memory().await.unwrap();
    migrate(&pool).await.unwrap();
    let admin = user(&pool, "admin@example.com", "global_admin").await;
    let author = user(&pool, "author@example.com", "author").await;
    let reader = user(&pool, "reader@example.com", "researcher").await;
    let states = [(admin, true), (admin, false), (author, false)];
    let mut items = Vec::new();
    for (owner, is_public) in states {
        items.push(item(&pool, owner, is_public).await);
    }
    let mut media = Vec::new();
    for (index, (item, (item_owner, item_is_public))) in items.iter().zip(states).enumerate() {
        for owner in [Some(admin), Some(author), None] {
            for is_public in [true, false] {
                let number = media.len() as i64;
                let (renderer, media_type, extension) = if number % 4 < 2 {
                    ("file", "image/jpeg", "jpg")
                } else {
                    ("file", "application/pdf", "pdf")
                };
                let row = MediaRepo::new(&pool)
                    .create(&NewMedia {
                        resource: NewResource {
                            owner_id: owner,
                            is_public,
                            title: Some(format!("Media {number} of item {index}")),
                            ..NewResource::default()
                        },
                        item_id: *item,
                        ingester: "upload".to_string(),
                        renderer: renderer.to_string(),
                        media_type: Some(media_type.to_string()),
                        storage_id: Some(format!("stored-{number}")),
                        extension: Some(extension.to_string()),
                        has_original: true,
                        has_thumbnails: true,
                        // Against the id order, so an answer in position order is caught.
                        position: Some(100 - number),
                        ..NewMedia::default()
                    })
                    .await
                    .unwrap();
                media.push(Seeded {
                    id: row.resource.id.0,
                    is_public,
                    owner,
                    item_is_public,
                    item_owner,
                });
            }
        }
    }
    let site = SiteRepo::new(&pool)
        .create(&NewSite {
            slug: "site".to_string(),
            theme: "default".to_string(),
            title: "Site".to_string(),
            ..NewSite::default()
        })
        .await
        .unwrap()
        .id;
    ItemSiteRepo::new(&pool)
        .create(&ItemSiteRow {
            item_id: items[1],
            site_id: site,
        })
        .await
        .unwrap();
    let seed = Seed {
        admin,
        author,
        reader,
        items,
        site,
        media,
    };
    (pool, seed)
}

/// One request's documents and its `Omeka-S-Total-Results`.
async fn page(api: &Api<'_>, query: &str) -> (Vec<Value>, usize) {
    let response = api.search("media", &Params::parse(query)).await.unwrap();
    let total = response.headers[TOTAL_RESULTS_HEADER].to_str().unwrap();
    (
        serde_json::from_str(&response.body).unwrap(),
        total.parse().unwrap(),
    )
}

fn ids(documents: &[Value]) -> Vec<u64> {
    documents
        .iter()
        .map(|document| document["o:id"].as_u64().unwrap())
        .collect()
}

async fn same_page(api: &Api<'_>, seed: &Seed, query: &str) {
    let every: String = seed
        .media
        .iter()
        .map(|media| format!("&id[]={}", media.id))
        .collect();
    let window = page(api, query).await;
    let in_memory = page(api, &format!("{query}{every}")).await;
    assert_eq!(window, in_memory, "`{query}` as {:?}", api.actor());
}

#[tokio::test]
async fn the_window_and_the_in_memory_path_answer_the_same_media() {
    let (pool, seed) = open_seeded().await;
    let db = DbPool::from(pool.clone());
    let filters = [
        String::new(),
        "&is_public=1".to_string(),
        "&is_public=0".to_string(),
        "&romeka_item_is_public=1".to_string(),
        "&romeka_item_is_public=0&is_public=1".to_string(),
        format!("&owner_id={}", seed.author.0),
        format!("&item_id={}", seed.items[2].0),
        format!("&site_id={}", seed.site.0),
        "&media_type=application/pdf".to_string(),
        "&ingester=upload&renderer=file".to_string(),
        "&romeka_kind=pdf".to_string(),
        "&romeka_kind[]=pdf&romeka_kind[]=local-image&is_public=0".to_string(),
        "&romeka_kind=unheard-of".to_string(),
        "&resource_class_id=1".to_string(),
        "&resource_template_id=1".to_string(),
        // Item filters, which a media list ignores.
        "&item_set_id=1&has_media=0&in_sites=1".to_string(),
    ];
    let windows = [
        "per_page=100",
        "per_page=2",
        "per_page=2&page=2",
        "per_page=5&page=99",
        "page=&limit=3&offset=2",
        "page=&limit=3&offset=100",
        "page=&limit=0",
        "page=&limit=-1",
        "page=&limit=2&offset=-1",
        "page=",
    ];
    for actor in seed.callers() {
        let api = Api::load(&db, base(), actor).await.unwrap();
        for filter in &filters {
            for window in windows {
                for order in ["asc", "desc"] {
                    let query = format!("{window}{filter}&sort_by=id&sort_order={order}");
                    same_page(&api, &seed, &query).await;
                }
            }
        }
    }
    pool.close().await;
}

/// A caller lists the media that are public or their own, of the items that are public or their
/// own; `view-all` lists every media.
#[tokio::test]
async fn a_media_list_reads_the_visibility_of_the_media_and_its_item() {
    let (pool, seed) = open_seeded().await;
    let db = DbPool::from(pool.clone());
    for (actor, sees_all, caller, count) in [
        (Actor::new(seed.admin, "global_admin"), true, None, 18),
        (
            Actor::new(seed.author, "author"),
            false,
            Some(seed.author),
            8,
        ),
        (Actor::anonymous(), false, None, 3),
    ] {
        let api = Api::load(&db, base(), actor).await.unwrap();
        let mut expected: Vec<u64> = seed
            .media
            .iter()
            .filter(|media| {
                sees_all
                    || (media.is_public || (caller.is_some() && media.owner == caller))
                        && (media.item_is_public || caller == Some(media.item_owner))
            })
            .map(|media| media.id)
            .collect();
        assert_eq!(expected.len(), count);
        let (listed, total) = page(&api, "per_page=100").await;
        assert_eq!((ids(&listed), total), (expected.clone(), count));

        expected.reverse();
        let (listed, total) = page(&api, "per_page=2&page=2&sort_by=id&sort_order=desc").await;
        let second: Vec<u64> = expected.iter().copied().skip(2).take(2).collect();
        assert_eq!((ids(&listed), total), (second, count));
        let (past, total) = page(&api, "per_page=4&page=99&sort_order=desc").await;
        assert_eq!((past.len(), total), (0, count));
    }
    pool.close().await;
}

/// `limit` and `offset` apply when `page` is not numeric. A negative one is not sent to SQL,
/// where SQLite reads `LIMIT -1` as every row, and a page of no rows still counts the filter.
#[tokio::test]
async fn a_limit_of_zero_or_less_answers_no_media_and_the_total() {
    let (pool, seed) = open_seeded().await;
    let db = DbPool::from(pool.clone());
    let api = Api::load(&db, base(), Actor::anonymous()).await.unwrap();
    let seen = seed
        .media
        .iter()
        .filter(|media| media.is_public && media.item_is_public)
        .count();
    for order in ["asc", "desc"] {
        for limit in ["-1", "0"] {
            let query = format!("page=&limit={limit}&sort_order={order}");
            assert_eq!(page(&api, &query).await, (vec![], seen));
        }
    }
    pool.close().await;
}

fn base() -> BaseUrl {
    BaseUrl::parse("http://localhost").unwrap()
}
