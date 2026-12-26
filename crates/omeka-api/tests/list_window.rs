//! The list window read from SQL answers what the in-memory window answers.
//!
//! `search_items` reads the page and the total from one query when the request's
//! filter is one `read::window` renders, and keeps the in-memory window
//! (`params::sorted_page`) otherwise. These tests run both paths over the same
//! seeded database and assert they answer the same page and the same
//! `Omeka-S-Total-Results`, so a divergence in the SQL the fast path copies from
//! `omeka_db::repos` fails here.
//!
//! The fallback is forced with a property row that every item passes: each one
//! has a public value, and the fast path declines a property row.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use omeka_api::auth::Actor;
use omeka_api::jsonld::BaseUrl;
use omeka_api::read::response::TOTAL_RESULTS_HEADER;
use omeka_api::read::{Api, Params};
use omeka_db::ids::{ClassId, ItemId, ItemSetId, PropertyId, SiteId, TemplateId, UserId};
use omeka_db::repos::{
    ClassRepo, ItemRepo, ItemSetRepo, PropertyRepo, SiteRepo, TemplateRepo, UserRepo, ValueRepo,
    VocabularyRepo,
};
use omeka_db::rows::{
    NewClass, NewItem, NewItemSet, NewProperty, NewResource, NewSite, NewTemplate, NewUser,
    NewValue, NewVocabulary,
};
use omeka_db::{migrate, open_memory};
use serde_json::Value;
use sqlx::SqlitePool;

/// "Has any value", which excludes nothing here.
const ANY_VALUE: &str = "property[0][property]=&property[0][type]=ex";

struct Seed {
    admin: UserId,
    author: UserId,
    set_a: ItemSetId,
    set_b: ItemSetId,
    class: ClassId,
    template: TemplateId,
    /// Eight items in set A: six public, two private and owned by the author.
    in_a: Vec<ItemId>,
    /// One public item in set B.
    in_b: ItemId,
    /// It holds every second item of set A.
    site: SiteId,
}

fn base() -> BaseUrl {
    BaseUrl::parse("http://localhost").unwrap()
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

async fn item_set(pool: &SqlitePool, owner: UserId, title: &str) -> ItemSetId {
    ItemSetRepo::new(pool)
        .create(&NewItemSet {
            resource: NewResource {
                owner_id: Some(owner),
                title: Some(title.to_string()),
                ..NewResource::default()
            },
            is_open: false,
        })
        .await
        .unwrap()
        .id()
}

#[allow(clippy::too_many_arguments)]
async fn item(
    pool: &SqlitePool,
    owner: UserId,
    set: ItemSetId,
    class: ClassId,
    template: TemplateId,
    property: PropertyId,
    title: &str,
    is_public: bool,
) -> ItemId {
    let id = ItemRepo::new(pool)
        .create(&NewItem {
            resource: NewResource {
                owner_id: Some(owner),
                resource_class_id: Some(class),
                resource_template_id: Some(template),
                title: Some(title.to_string()),
                is_public,
                ..NewResource::default()
            },
            primary_media_id: None,
        })
        .await
        .unwrap()
        .id();
    ItemRepo::new(pool).add_to_item_set(id, set).await.unwrap();
    ValueRepo::new(pool)
        .create(&NewValue {
            resource_id: id.as_resource(),
            property_id: property,
            value_resource_id: None,
            value_annotation_id: None,
            r#type: "literal".to_string(),
            lang: None,
            value: Some(format!("value for {title}")),
            uri: None,
            is_public: true,
        })
        .await
        .unwrap();
    id
}

async fn seed(pool: &SqlitePool) -> Seed {
    let admin = user(pool, "admin@example.com", "global_admin").await;
    let author = user(pool, "author@example.com", "author").await;
    let vocabulary = VocabularyRepo::new(pool)
        .create(&NewVocabulary {
            owner_id: None,
            namespace_uri: "http://purl.org/dc/terms/".to_string(),
            prefix: "dcterms".to_string(),
            label: "Dublin Core".to_string(),
            comment: None,
        })
        .await
        .unwrap();
    let property = PropertyRepo::new(pool)
        .create(&NewProperty {
            owner_id: None,
            vocabulary_id: vocabulary.id,
            local_name: "title".to_string(),
            label: "Title".to_string(),
            comment: None,
        })
        .await
        .unwrap()
        .id;
    let class: ClassId = ClassRepo::new(pool)
        .create(&NewClass {
            owner_id: None,
            vocabulary_id: vocabulary.id,
            local_name: "Thing".to_string(),
            label: "Thing".to_string(),
            comment: None,
        })
        .await
        .unwrap()
        .id;
    let template = TemplateRepo::new(pool)
        .create(&NewTemplate {
            owner_id: Some(admin),
            resource_class_id: Some(class),
            title_property_id: Some(property),
            description_property_id: None,
            label: "Thing template".to_string(),
        })
        .await
        .unwrap()
        .id;
    let set_a = item_set(pool, admin, "Set A").await;
    let set_b = item_set(pool, admin, "Set B").await;
    let mut in_a = Vec::new();
    for index in 1..=6 {
        in_a.push(
            item(
                pool,
                admin,
                set_a,
                class,
                template,
                property,
                &format!("Public A{index}"),
                true,
            )
            .await,
        );
    }
    for index in 1..=2 {
        in_a.push(
            item(
                pool,
                author,
                set_a,
                class,
                template,
                property,
                &format!("Private A{index}"),
                false,
            )
            .await,
        );
    }
    let in_b = item(
        pool,
        admin,
        set_b,
        class,
        template,
        property,
        "Public B1",
        true,
    )
    .await;
    let site = SiteRepo::new(pool)
        .create(&NewSite {
            slug: "museum".to_string(),
            title: "Museum".to_string(),
            theme: "default".to_string(),
            is_public: true,
            ..NewSite::default()
        })
        .await
        .unwrap()
        .id;
    for item in in_a.iter().step_by(2) {
        ItemRepo::new(pool).add_to_site(*item, site).await.unwrap();
    }
    // Two items share each time, and every third was never changed, so the id breaks the ties.
    sqlx::query(
        "UPDATE resource SET \
         created = '2026-01-0' || (1 + (id / 2) % 3) || ' 00:00:00', \
         modified = CASE WHEN id % 3 = 0 THEN NULL \
                    ELSE '2026-02-0' || (1 + (id / 2) % 2) || ' 00:00:00' END",
    )
    .execute(pool)
    .await
    .unwrap();
    Seed {
        admin,
        author,
        set_a,
        set_b,
        class,
        template,
        in_a,
        in_b,
        site,
    }
}

/// The oldest first, then the id, and both turned round: the ties of `created` and the items with
/// no `modified` keep one place whatever the page size.
#[tokio::test]
async fn a_date_order_breaks_its_ties_by_the_id_in_the_same_direction() {
    let (pool, seed) = open_seeded().await;
    let db = omeka_db::DbPool::from(pool.clone());
    let api = Api::load(&db, base(), Actor::new(seed.admin, "global_admin"))
        .await
        .unwrap();
    for column in ["created", "modified"] {
        let mut expected: Vec<(Option<String>, u64)> =
            sqlx::query_as::<_, (Option<String>, i64)>(sqlx::AssertSqlSafe(format!(
                "SELECT {column}, id FROM resource WHERE id IN (SELECT id FROM item)"
            )))
            .fetch_all(&pool)
            .await
            .unwrap()
            .into_iter()
            .map(|(at, id)| (at, u64::try_from(id).unwrap()))
            .collect();
        expected.sort();
        let mut expected: Vec<u64> = expected.into_iter().map(|(_, id)| id).collect();
        for order in ["asc", "desc"] {
            let mut walked = Vec::new();
            for number in 1..=5 {
                let query = format!("sort_by={column}&sort_order={order}&per_page=2&page={number}");
                let (documents, total) = page(&api, &query).await;
                assert_eq!(total, 9);
                walked.extend(ids(&documents));
            }
            assert_eq!(walked, expected, "{column} {order}");
            expected.reverse();
        }
    }
    pool.close().await;
}

async fn open_seeded() -> (SqlitePool, Seed) {
    let pool = open_memory().await.unwrap();
    migrate(&pool).await.unwrap();
    let seed = seed(&pool).await;
    (pool, seed)
}

fn documents(body: &str) -> Vec<Value> {
    match serde_json::from_str(body).unwrap() {
        Value::Array(documents) => documents,
        other => panic!("a list body is an array, got {other}"),
    }
}

fn ids(documents: &[Value]) -> Vec<u64> {
    documents
        .iter()
        .map(|document| document["o:id"].as_u64().unwrap())
        .collect()
}

/// One request's documents and its `Omeka-S-Total-Results`.
async fn page(api: &Api<'_>, query: &str) -> (Vec<Value>, u64) {
    let response = api.search("items", &Params::parse(query)).await.unwrap();
    let total = response
        .headers
        .get(TOTAL_RESULTS_HEADER)
        .unwrap()
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    (documents(&response.body), total)
}

/// The fast path's answer equals the in-memory fallback's for the same filter.
async fn same_page(api: &Api<'_>, fast: &str) {
    let fallback = format!("{fast}&{ANY_VALUE}");
    let (fast_documents, fast_total) = page(api, fast).await;
    let (slow_documents, slow_total) = page(api, &fallback).await;
    assert_eq!(
        ids(&fast_documents),
        ids(&slow_documents),
        "the page differs for `{fast}` against `{fallback}`"
    );
    assert_eq!(
        fast_total, slow_total,
        "the total differs for `{fast}` against `{fallback}`"
    );
}

/// Every filter shape the fast path accepts, for one page of each.
fn window_queries(seed: &Seed) -> Vec<String> {
    vec![
        format!("item_set_id={}&per_page=2", seed.set_a.0),
        format!("item_set_id={}&per_page=2&page=2", seed.set_a.0),
        format!("item_set_id={}&per_page=2&page=5", seed.set_a.0),
        format!("item_set_id={}&per_page=100", seed.set_a.0),
        format!("item_set_id={}&per_page=3", seed.set_b.0),
        "per_page=4".to_string(),
        "per_page=4&page=3".to_string(),
        format!("is_public=1&per_page=3&item_set_id={}", seed.set_a.0),
        "is_public=0&per_page=3".to_string(),
        format!("owner_id={}&per_page=3", seed.author.0),
        format!("resource_class_id={}&per_page=3", seed.class.0),
        format!("resource_template_id={}&per_page=3", seed.template.0),
        format!("item_set_id={}&per_page=0", seed.set_a.0),
        format!("not_item_set_id={}&per_page=3", seed.set_b.0),
        format!("site_id={}&per_page=3", seed.site.0),
        format!("site_id={}&site_attachments_only=1", seed.site.0),
        "in_sites=1&per_page=3".to_string(),
        "in_sites=0&per_page=3".to_string(),
        "has_media=1&per_page=3".to_string(),
        "has_media=0&per_page=3".to_string(),
        "has_media_kind=pdf&per_page=3".to_string(),
        "romeka_no_item_set=1".to_string(),
        format!("id[]={}&id[]={}&per_page=1", seed.in_a[0].0, seed.in_a[7].0),
    ]
}

#[tokio::test]
async fn the_window_and_the_in_memory_fallback_answer_the_same_page() {
    let (pool, seed) = open_seeded().await;
    let db = omeka_db::DbPool::from(pool.clone());
    for actor in [
        Actor::new(seed.admin, "global_admin"),
        Actor::new(seed.author, "author"),
        Actor::anonymous(),
    ] {
        let api = Api::load(&db, base(), actor).await.unwrap();
        for query in window_queries(&seed) {
            same_page(&api, &query).await;
            for sort in ["id", "created", "modified"] {
                for order in ["asc", "desc"] {
                    let sorted = format!("{query}&sort_by={sort}&sort_order={order}");
                    same_page(&api, &sorted).await;
                }
            }
        }
    }
    pool.close().await;
}

/// `limit` and `offset` apply when `page` is not numeric. SQL reads `LIMIT -1`
/// as "every row" on SQLite and as an error on MySQL, so a negative bound must
/// not reach the window.
#[tokio::test]
async fn a_limit_and_offset_out_of_range_answer_the_in_memory_page() {
    let (pool, seed) = open_seeded().await;
    let db = omeka_db::DbPool::from(pool.clone());
    let api = Api::load(&db, base(), Actor::new(seed.admin, "global_admin"))
        .await
        .unwrap();
    for order in ["asc", "desc"] {
        for bounds in [
            "limit=-1",
            "limit=-1&offset=2",
            "limit=2&offset=-1",
            "limit=-3&offset=-3",
            "limit=0",
            "limit=0&offset=2",
            "limit=2&offset=1",
            "limit=2&offset=100",
        ] {
            same_page(&api, &format!("page=&{bounds}&sort_order={order}")).await;
        }
        let (documents, total) = page(&api, &format!("page=&limit=-1&sort_order={order}")).await;
        assert_eq!((documents.len(), total), (0, 9));
    }
    pool.close().await;
}

/// The page is the filter's window in `resource.id` order, and the total is the
/// whole filter, not the page.
#[tokio::test]
async fn a_window_reads_the_requested_page_and_counts_the_whole_filter() {
    let (pool, seed) = open_seeded().await;
    let db = omeka_db::DbPool::from(pool.clone());
    let api = Api::load(&db, base(), Actor::new(seed.admin, "global_admin"))
        .await
        .unwrap();

    let (first, total) = page(&api, &format!("item_set_id={}&per_page=2", seed.set_a.0)).await;
    assert_eq!(total, 8);
    assert_eq!(ids(&first), vec![seed.in_a[0].0, seed.in_a[1].0]);

    let (second, total) = page(
        &api,
        &format!("item_set_id={}&per_page=2&page=2", seed.set_a.0),
    )
    .await;
    assert_eq!(total, 8);
    assert_eq!(ids(&second), vec![seed.in_a[2].0, seed.in_a[3].0]);

    let (past, total) = page(
        &api,
        &format!("item_set_id={}&per_page=2&page=9", seed.set_a.0),
    )
    .await;
    assert_eq!(
        total, 8,
        "an offset past the last row still counts the filter"
    );
    assert!(past.is_empty());

    let (only_b, total) = page(&api, &format!("item_set_id={}&per_page=25", seed.set_b.0)).await;
    assert_eq!(total, 1);
    assert_eq!(ids(&only_b), vec![seed.in_b.0]);
    pool.close().await;
}

/// The admin's default order: the newest ids first, and the total of the whole
/// filter on a page and past the last one.
#[tokio::test]
async fn a_descending_window_reads_from_the_last_id() {
    let (pool, seed) = open_seeded().await;
    let db = omeka_db::DbPool::from(pool.clone());
    let api = Api::load(&db, base(), Actor::new(seed.admin, "global_admin"))
        .await
        .unwrap();
    let set = seed.set_a.0;
    for (number, expected) in [
        (1, vec![seed.in_a[7].0, seed.in_a[6].0]),
        (2, vec![seed.in_a[5].0, seed.in_a[4].0]),
        (9, vec![]),
    ] {
        let (documents, total) = page(
            &api,
            &format!("item_set_id={set}&per_page=2&page={number}&sort_by=id&sort_order=desc"),
        )
        .await;
        assert_eq!((ids(&documents), total), (expected, 8), "page {number}");
    }
    pool.close().await;
}

/// A signed-in caller who is not the owner sees the public rows only, and the
/// total counts those rows.
#[tokio::test]
async fn a_reader_counts_only_the_rows_it_may_see() {
    let (pool, seed) = open_seeded().await;
    let db = omeka_db::DbPool::from(pool.clone());
    let api = Api::load(&db, base(), Actor::new(seed.admin, "editor"))
        .await
        .unwrap();
    let (visible, total) = page(&api, &format!("item_set_id={}&per_page=100", seed.set_a.0)).await;
    assert_eq!(total, 8, "an editor holds view-all");

    let api = Api::load(&db, base(), Actor::anonymous()).await.unwrap();
    let (public, total) = page(&api, &format!("item_set_id={}&per_page=100", seed.set_a.0)).await;
    assert_eq!(total, 6, "anonymous sees the public rows of the set");
    assert_eq!(ids(&public), ids(&visible)[..6].to_vec());
    assert!(
        public
            .iter()
            .all(|document| document["o:is_public"] == true)
    );

    let api = Api::load(&db, base(), Actor::new(seed.author, "author"))
        .await
        .unwrap();
    let (own, total) = page(&api, &format!("item_set_id={}&per_page=100", seed.set_a.0)).await;
    assert_eq!(total, 8, "the author sees the public rows and their own");
    assert_eq!(ids(&own).len(), 8);
    pool.close().await;
}

/// A sort the window does not render keeps the in-memory page, which orders by
/// the requested field.
#[tokio::test]
async fn a_sort_the_window_does_not_render_keeps_the_in_memory_page() {
    let (pool, seed) = open_seeded().await;
    let db = omeka_db::DbPool::from(pool.clone());
    let api = Api::load(&db, base(), Actor::new(seed.admin, "global_admin"))
        .await
        .unwrap();

    let (by_title, total) = page(
        &api,
        &format!("item_set_id={}&per_page=3&sort_by=title", seed.set_a.0),
    )
    .await;
    assert_eq!(total, 8);
    let titles: Vec<&str> = by_title
        .iter()
        .map(|document| document["o:title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, vec!["Private A1", "Private A2", "Public A1"]);

    let (by_id, _) = page(
        &api,
        &format!(
            "item_set_id={}&per_page=3&sort_by=id&sort_order=desc",
            seed.set_a.0
        ),
    )
    .await;
    assert_eq!(
        ids(&by_id),
        vec![seed.in_a[7].0, seed.in_a[6].0, seed.in_a[5].0]
    );
    pool.close().await;
}
