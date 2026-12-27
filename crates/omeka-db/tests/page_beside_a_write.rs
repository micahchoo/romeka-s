//! A write of a site page or a whole site that the server ends because of another write. MySQL and
//! MariaDB end one of two writes that wait for each other: the one that ends runs again, and then
//! it is a write that came later. SQLite has one writer at a time, so nothing like it happens
//! there. Gated as `tests/mysql.rs` is.

#![cfg(feature = "mysql")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::time::Duration;

use omeka_db::DbError;
use omeka_db::ids::{ItemId, ItemSetId, PageId, UserId};
use omeka_db::repos::{ItemRepo, ItemSetRepo, PageVersionRepo, SiteRepo, UserRepo};
use omeka_db::rows::{
    BlockChange, NewFirstPage, NewItem, NewItemSet, NewPageAttachment, NewPageBlock, NewSite,
    NewSitePage, NewUser, NewWholeSite, PageCreate, PageImage, PageSave, PageSaveOutcome,
    SitePageRow, SiteRow,
};
use serde_json::{Value, json};
use sqlx::{MySqlPool, Transaction};

type Db = sqlx::MySql;

const ITEM: &str = "SELECT id FROM item WHERE id = ? FOR UPDATE";
const SET: &str = "SELECT id FROM resource WHERE id = ? FOR UPDATE";
const PAGE: &str = "SELECT id FROM site_page WHERE id = ? FOR UPDATE";
const SITE: &str = "SELECT id FROM site WHERE id = ? FOR UPDATE";
const USER: &str = "SELECT id FROM user WHERE id = ? FOR UPDATE";
const BLOCKS: &str = "SELECT id FROM site_page_block WHERE page_id = ? FOR UPDATE";

/// The title and the block texts of a page.
fn summary(image: &PageImage) -> Result<Value, DbError> {
    let blocks = image.blocks.iter();
    let texts: Vec<_> = blocks.map(|one| one.block.data["html"].clone()).collect();
    Ok(json!([image.page.title, texts]))
}

/// A block that shows `item`.
fn block(text: &str, item: ItemId) -> NewPageBlock {
    NewPageBlock {
        layout: "media".to_string(),
        data: json!({ "html": text }),
        layout_data: None,
        attachments: vec![NewPageAttachment {
            item_id: Some(item),
            media_id: None,
            caption: String::new(),
        }],
    }
}

struct World {
    user: UserId,
    site: SiteRow,
    /// Has one block, `old`, that shows `item`, and version 1.
    page: SitePageRow,
    item: ItemId,
    set: ItemSetId,
}

async fn world(pool: &MySqlPool) -> World {
    let user = NewUser {
        email: "ana@example.com".to_string(),
        name: "Ana".to_string(),
        password_hash: None,
        role: "editor".to_string(),
        is_active: true,
        created: None,
    };
    let user = UserRepo::<Db>::new(pool).create(&user).await.unwrap().id;
    let new = NewSite {
        slug: "museum".to_string(),
        ..NewSite::default()
    };
    let site = SiteRepo::<Db>::new(pool).create(&new).await.unwrap();
    let items = ItemRepo::<Db>::new(pool);
    let item = items.create(&NewItem::default()).await.unwrap().id();
    let sets = ItemSetRepo::<Db>::new(pool);
    let set = sets.create(&NewItemSet::default()).await.unwrap().id();
    let page = new_page(pool, &site, "intro", "old", item).await.unwrap();
    World {
        user,
        site,
        page,
        item,
        set,
    }
}

async fn new_page(
    pool: &MySqlPool,
    site: &SiteRow,
    slug: &str,
    text: &str,
    item: ItemId,
) -> Result<SitePageRow, DbError> {
    let page = NewSitePage {
        site_id: site.id,
        slug: slug.to_string(),
        title: slug.to_string(),
        ..NewSitePage::default()
    };
    let create = PageCreate {
        page: &page,
        blocks: &[block(text, item)],
        user: None,
    };
    let pages = PageVersionRepo::<Db>::new(pool);
    pages.create(&create, &summary).await
}

/// Run `write` beside another write that holds the row `holds` names. When `write` waits for that
/// row, the other one asks for the row `wants` names, which `write` holds: the server then ends
/// `write`. The other one does `then` and commits.
async fn beaten<T: Send + 'static>(
    pool: &MySqlPool,
    holds: (&str, u64),
    wants: (&str, u64),
    then: impl AsyncFnOnce(&mut Transaction<'_, Db>),
    write: impl Future<Output = Result<T, DbError>> + Send + 'static,
) -> Result<T, DbError> {
    let mut other = pool.begin().await.unwrap();
    // The server ends the write that has changed the fewest rows.
    for row in 0..300 {
        sqlx::query("INSERT INTO session (id, modified, data) VALUES (?, 0, '')")
            .bind(row.to_string())
            .execute(&mut *other)
            .await
            .unwrap();
    }
    lock(&mut other, holds).await;
    let write = tokio::spawn(write);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!write.is_finished(), "the write did not wait");
    lock(&mut other, wants).await;
    then(&mut other).await;
    other.commit().await.unwrap();
    write.await.unwrap()
}

async fn lock(tx: &mut Transaction<'_, Db>, (sql, id): (&str, u64)) {
    let query = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(id);
    query.execute(&mut **tx).await.unwrap();
}

/// Save the page of `w` with one block, `new`, as a person who loaded `w.page`.
fn save(
    pool: &MySqlPool,
    w: &World,
) -> impl Future<Output = Result<PageSaveOutcome, DbError>> + Send + 'static {
    let (pool, item) = (pool.clone(), w.item);
    let page = SitePageRow {
        title: "Mine".to_string(),
        ..w.page.clone()
    };
    async move {
        let save = PageSave {
            read: None,
            page: &page,
            blocks: BlockChange::Replace(&[block("new", item)]),
            user: None,
            expected_modified: page.modified,
            replaces: None,
        };
        let pages = PageVersionRepo::<Db>::new(&pool);
        pages.save(&save, &summary).await
    }
}

/// The snapshot of each version of the page, newest first.
async fn versions(pool: &MySqlPool, page: PageId) -> Vec<Value> {
    let versions = PageVersionRepo::<Db>::new(pool).list(page).await.unwrap();
    versions.into_iter().map(|row| row.snapshot).collect()
}

/// The title and the block texts the page has now.
async fn stored(pool: &MySqlPool, page: PageId) -> Option<Value> {
    let sites = SiteRepo::<Db>::new(pool);
    let page = sites.get_page(page).await.unwrap()?;
    let blocks = sites.list_blocks(page.id).await.unwrap();
    let texts: Vec<_> = blocks.iter().map(|one| one.data["html"].clone()).collect();
    Some(json!([page.title, texts]))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_save_is_stored_once() {
    let Some(db) = common::mysql().await else {
        return;
    };
    let w = world(&db.pool).await;
    let (item, page) = ((ITEM, w.item.0), (PAGE, w.page.id.0));
    let saved = beaten(&db.pool, item, page, async |_| {}, save(&db.pool, &w)).await;
    let saved = saved.unwrap();
    assert!(
        matches!(saved, PageSaveOutcome::Saved { version: 2, .. }),
        "{saved:?}"
    );
    let mine = json!(["Mine", ["new"]]);
    assert_eq!(stored(&db.pool, w.page.id).await, Some(mine.clone()));
    let kept = versions(&db.pool, w.page.id).await;
    assert_eq!(kept, [mine, json!(["intro", ["old"]])]);
    db.cleanup().await;
}

/// The other write is a save of the same page, so what this person loaded is old when their save
/// runs again.
#[tokio::test(flavor = "multi_thread")]
async fn a_save_does_not_overwrite_the_save_it_lost_to() {
    let Some(db) = common::mysql().await else {
        return;
    };
    let w = world(&db.pool).await;
    let (item, page) = ((ITEM, w.item.0), (PAGE, w.page.id.0));
    let theirs = async |other: &mut Transaction<'_, Db>| {
        sqlx::query(
            "UPDATE site_page SET title = 'Theirs', modified = '2037-01-01 00:00:00' WHERE id = ?",
        )
        .bind(w.page.id.0)
        .execute(&mut **other)
        .await
        .unwrap();
    };
    let refused = beaten(&db.pool, item, page, theirs, save(&db.pool, &w)).await;
    let PageSaveOutcome::Stale { modified, .. } = refused.unwrap() else {
        panic!("the save was not refused");
    };
    assert_eq!(modified.unwrap().to_string(), "2037-01-01 00:00:00");
    let theirs = json!(["Theirs", ["old"]]);
    assert_eq!(stored(&db.pool, w.page.id).await, Some(theirs));
    let kept = versions(&db.pool, w.page.id).await;
    assert_eq!(kept, [json!(["intro", ["old"]])]);
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_page_is_stored_once() {
    let Some(db) = common::mysql().await else {
        return;
    };
    let w = world(&db.pool).await;
    let (pool, site, item) = (db.pool.clone(), w.site.clone(), w.item);
    let create = async move { new_page(&pool, &site, "second", "new", item).await };
    let (item, site) = ((ITEM, w.item.0), (SITE, w.site.id.0));
    let made = beaten(&db.pool, item, site, async |_| {}, create).await;
    let made = made.unwrap();
    let second = json!(["second", ["new"]]);
    assert_eq!(stored(&db.pool, made.id).await, Some(second.clone()));
    assert_eq!(versions(&db.pool, made.id).await, [second]);
    let sites = SiteRepo::<Db>::new(&db.pool);
    assert_eq!(sites.list_pages(w.site.id).await.unwrap().len(), 2);
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_is_deleted_beside_a_save_of_it() {
    let Some(db) = common::mysql().await else {
        return;
    };
    let w = world(&db.pool).await;
    let (pool, id) = (db.pool.clone(), w.page.id);
    let delete = async move { SiteRepo::<Db>::new(&pool).delete_page(id).await };
    let (page, blocks) = ((PAGE, id.0), (BLOCKS, id.0));
    let deleted = beaten(&db.pool, page, blocks, async |_| {}, delete).await;
    assert!(deleted.unwrap());
    assert_eq!(stored(&db.pool, id).await, None);
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_site_is_deleted_beside_a_save_of_its_page() {
    let Some(db) = common::mysql().await else {
        return;
    };
    let w = world(&db.pool).await;
    let (pool, id) = (db.pool.clone(), w.site.id);
    let delete = async move { SiteRepo::<Db>::new(&pool).delete(id).await };
    let (page, blocks) = ((PAGE, w.page.id.0), (BLOCKS, w.page.id.0));
    let deleted = beaten(&db.pool, page, blocks, async |_| {}, delete).await;
    assert!(deleted.unwrap());
    let sites = SiteRepo::<Db>::new(&db.pool);
    assert!(sites.get(id).await.unwrap().is_none());
    assert_eq!(stored(&db.pool, w.page.id).await, None);
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_site_is_stored_once() {
    let Some(db) = common::mysql().await else {
        return;
    };
    let w = world(&db.pool).await;
    let new = NewWholeSite {
        site: NewSite {
            owner_id: Some(w.user),
            slug: "second".to_string(),
            ..NewSite::default()
        },
        first_page: NewFirstPage {
            slug: "welcome".to_string(),
            title: "Welcome".to_string(),
            is_public: true,
            blocks: Vec::new(),
        },
        creator: Some(w.user),
        navigation_linking_first_page: None,
        permissions: Vec::new(),
        item_sets: vec![w.set],
        settings: Vec::new(),
    };
    let pool = db.pool.clone();
    let create = async move {
        let sites = SiteRepo::<Db>::new(&pool);
        sites.create_whole(&new, &summary).await
    };
    let (set, user) = ((SET, w.set.0), (USER, w.user.0));
    let made = beaten(&db.pool, set, user, async |_| {}, create).await;
    let made = made.unwrap();
    let sites = SiteRepo::<Db>::new(&db.pool);
    assert_eq!(sites.list_pages(made.id).await.unwrap().len(), 1);
    let shown = sites.list_item_sets(made.id).await.unwrap();
    assert_eq!(shown.len(), 1);
    let all: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM site")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(all, 2);
    db.cleanup().await;
}
