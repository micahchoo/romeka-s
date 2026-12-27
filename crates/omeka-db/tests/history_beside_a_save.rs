//! The history a promotion of tags to a term list and the delete of an item set write beside a save
//! of one of their records. MySQL and MariaDB answer every plain read of a transaction as of its
//! first one, and end one of two writes that wait for each other. SQLite has one writer at a time.
//! Gated as `tests/mysql.rs` is.

#![cfg(feature = "mysql")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_writes_db;

use std::time::Duration;

use import_writes_db::{World, world};
use omeka_db::DbError;
use omeka_db::ids::{ItemId, ResourceId, ValueId};
use omeka_db::repos::{ItemHistoryRepo, ItemRepo, ItemSetRepo, ValueRepo, ValueRewriteRepo};
use omeka_db::rows::{
    FieldChange, HistorySource, HistoryStamp, ImageValue, NewCustomVocab, NewItem, PromoteList,
    PromoteWrite, ValueContent,
};
use serde_json::json;
use sqlx::MySqlPool;

type Db = sqlx::MySql;

const EDIT: HistoryStamp = HistoryStamp {
    user: None,
    source: HistorySource::Edit,
};

/// Run `write` while a save holds the second of `items`. The save adds a subject to it and ends
/// when the write waits. With `asks` it first asks for the first of `items`, which the write holds:
/// the server then ends the write.
async fn beside_a_save<T: Send + 'static>(
    pool: &MySqlPool,
    w: &World,
    items: [ItemId; 2],
    asks: bool,
    write: impl Future<Output = Result<T, DbError>> + Send + 'static,
) -> T {
    let mut save = pool.begin().await.unwrap();
    // The server ends the write that has changed the fewest rows.
    for row in 0..300 {
        sqlx::query("INSERT INTO session (id, modified, data) VALUES (?, 0, '')")
            .bind(row.to_string())
            .execute(&mut *save)
            .await
            .unwrap();
    }
    let edit = "UPDATE resource SET modified = '2001-01-01 00:00:00' WHERE id = ?";
    let edit = sqlx::query(edit).bind(items[1].0);
    edit.execute(&mut *save).await.unwrap();
    let write = tokio::spawn(write);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!write.is_finished(), "the write did not wait");
    if asks {
        let ask = sqlx::query("SELECT id FROM resource WHERE id = ? FOR UPDATE").bind(items[0].0);
        ask.execute(&mut *save).await.unwrap();
    }
    sqlx::query(
        "INSERT INTO `value` (resource_id, property_id, type, value, is_public)
         VALUES (?, ?, 'literal', 'saved', 1)",
    )
    .bind(items[1].0)
    .bind(w.subject.0)
    .execute(&mut *save)
    .await
    .unwrap();
    save.commit().await.unwrap();
    write.await.unwrap().unwrap()
}

/// Two items that hold `content`, and the ids of those values.
async fn two_items(pool: &MySqlPool, content: ValueContent) -> ([ItemId; 2], Vec<ValueId>) {
    let (mut items, mut values) = ([ItemId(0); 2], Vec::new());
    for item in &mut items {
        let new = NewItem::default();
        *item = ItemRepo::<Db>::new(pool).create(&new).await.unwrap().id();
        let value = content.clone().on(item.as_resource());
        values.push(ValueRepo::<Db>::new(pool).create(&value).await.unwrap().id);
    }
    (items, values)
}

/// The values before and after in the newest entry of `item`.
async fn newest_values(pool: &MySqlPool, item: ItemId) -> [Vec<String>; 2] {
    let entries = ItemHistoryRepo::<Db>::new(pool).list(item).await.unwrap();
    let changes = entries.into_iter().next().expect("an entry").changes;
    let texts = |side: Vec<ImageValue>| {
        side.into_iter()
            .map(|value| value.content.value.unwrap_or("link".to_string()))
            .collect()
    };
    changes
        .into_iter()
        .find_map(|change| match change {
            FieldChange::Values { before, after, .. } => Some([texts(before), texts(after)]),
            _ => None,
        })
        .expect("a change of values")
}

/// Promote the tag `Cork` of two items beside a save of one.
async fn promoted(pool: &MySqlPool, asks: bool) -> [ItemId; 2] {
    let w = world!(pool);
    let (items, values) = two_items(pool, ValueContent::literal(w.subject, "Cork")).await;
    let write = PromoteWrite {
        list: PromoteList::Create(NewCustomVocab {
            item_set_id: None,
            owner_id: None,
            label: "Places".to_string(),
            lang: None,
            terms: Some(json!(["Cork"])),
            uris: None,
        }),
        values,
        from_type: "literal".to_string(),
        property: w.subject,
        templates: Vec::new(),
        unrestricted: Vec::new(),
        resources: items.iter().map(|item| item.as_resource()).collect(),
        terms_read: None,
    };
    let own = pool.clone();
    beside_a_save(pool, &w, items, asks, async move {
        let rewrites = ValueRewriteRepo::<Db>::new(&own);
        rewrites.promote(&write, &EDIT).await
    })
    .await;
    items
}

/// Delete an item set that two items name as their subject beside a save of one.
async fn set_deleted(pool: &MySqlPool, asks: bool) -> [ItemId; 2] {
    let w = world!(pool);
    let set = w.sets[0];
    let link = ValueContent {
        r#type: "resource:itemset".to_string(),
        value_resource_id: Some(ResourceId(set.0)),
        value: None,
        ..ValueContent::literal(w.subject, "")
    };
    let (items, _) = two_items(pool, link).await;
    let own = pool.clone();
    let gone = beside_a_save(pool, &w, items, asks, async move {
        ItemSetRepo::<Db>::new(&own).delete(set, &EDIT).await
    });
    assert!(gone.await);
    items
}

#[tokio::test(flavor = "multi_thread")]
async fn a_promotion_records_the_tag_the_save_added() {
    let Some(db) = common::mysql().await else {
        return;
    };
    let [_, saved] = promoted(&db.pool, false).await;
    let both = || vec!["Cork".to_string(), "saved".to_string()];
    assert_eq!(newest_values(&db.pool, saved).await, [both(), both()]);
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_promotion_that_the_server_ended_for_a_save_runs_again() {
    let Some(db) = common::mysql().await else {
        return;
    };
    let [other, saved] = promoted(&db.pool, true).await;
    for (item, texts) in [(other, &["Cork"][..]), (saved, &["Cork", "saved"])] {
        assert_eq!(newest_values(&db.pool, item).await, [texts, texts]);
    }
    let lists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM custom_vocab")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(lists, 1);
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_delete_of_a_set_records_the_subject_the_save_added() {
    let Some(db) = common::mysql().await else {
        return;
    };
    let [_, saved] = set_deleted(&db.pool, false).await;
    let [before, after] = newest_values(&db.pool, saved).await;
    assert_eq!(before, ["link", "saved"]);
    assert_eq!(after, ["saved"]);
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_delete_of_a_set_that_the_server_ended_for_a_save_runs_again() {
    let Some(db) = common::mysql().await else {
        return;
    };
    let [other, saved] = set_deleted(&db.pool, true).await;
    for (item, left) in [(other, &[][..]), (saved, &["saved"])] {
        assert_eq!(newest_values(&db.pool, item).await[1], left);
    }
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_delete_of_a_set_records_the_item_a_save_put_in_it() {
    let Some(db) = common::mysql().await else {
        return;
    };
    let w = world!(&db.pool);
    let set = w.sets[0];
    let new = NewItem::default();
    let item = ItemRepo::<Db>::new(&db.pool).create(&new).await.unwrap();
    let item = item.id();
    let mut save = db.pool.begin().await.unwrap();
    sqlx::query("INSERT INTO item_item_set (item_id, item_set_id) VALUES (?, ?)")
        .bind(item.0)
        .bind(set.0)
        .execute(&mut *save)
        .await
        .unwrap();
    let pool = db.pool.clone();
    let delete =
        tokio::spawn(async move { ItemSetRepo::<Db>::new(&pool).delete(set, &EDIT).await });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!delete.is_finished(), "the delete did not wait");
    save.commit().await.unwrap();
    assert!(delete.await.unwrap().unwrap());
    let history = ItemHistoryRepo::<Db>::new(&db.pool);
    let entries = history.list(item).await.unwrap();
    let changes: Vec<_> = entries
        .into_iter()
        .flat_map(|entry| entry.changes)
        .collect();
    let left = FieldChange::ItemSets {
        before: vec![set],
        after: Vec::new(),
    };
    assert_eq!(changes, [left]);
    db.cleanup().await;
}
