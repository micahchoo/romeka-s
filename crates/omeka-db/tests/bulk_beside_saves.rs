//! A bulk change's turn on a record while another write holds what it needs.
//!
//! MySQL and MariaDB end one of two writes that wait for each other: the turn that ends must still
//! do its work. They also answer every plain read of a transaction as of its first one: a turn that
//! waited for a save must see what the save wrote. SQLite has one writer at a time, so nothing
//! like it happens there. Gated as `tests/mysql.rs` is.

#![cfg(feature = "mysql")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_writes_db;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use import_writes_db::world;
use omeka_db::ids::{BulkId, ItemId, PropertyId, ResourceId};
use omeka_db::repos::{BulkRepo, ItemHistoryRepo, ItemRepo, Trashed, Untrashed, ValueRepo};
use omeka_db::rows::{
    Applied, BeforeImage, BulkKind, BulkPhase, Described, FieldChange, HistorySource, HistoryStamp,
    NewBulk, NewItem, Restore, Reverted, TrashImage, TrashKind, ValueContent, ValueTree,
    ValueWrites, Verdict, Written,
};
use serde_json::json;
use sqlx::MySqlPool;

type Db = sqlx::MySql;

const SEARCH_ROW: &str =
    "SELECT id FROM fulltext_search WHERE id = ? AND resource = 'items' FOR UPDATE";
const RECORD: &str = "SELECT id FROM resource WHERE id = ? FOR UPDATE";

/// Run `turn` while another write holds the row `holds` names, and asks for the record `wants`
/// as soon as the turn has locked it.
async fn beaten<T: Send + 'static>(
    pool: &MySqlPool,
    holds: (&str, ItemId),
    wants: ItemId,
    turn: impl Future<Output = T> + Send + 'static,
) -> T {
    let mut other = pool.begin().await.unwrap();
    // The server ends the write that has changed the fewest rows.
    for row in 0..300 {
        sqlx::query("INSERT INTO session (id, modified, data) VALUES (?, 0, '')")
            .bind(format!("{} {row}", holds.0.len()))
            .execute(&mut *other)
            .await
            .unwrap();
    }
    let held = sqlx::query(sqlx::AssertSqlSafe(holds.0))
        .bind(holds.1.0)
        .fetch_all(&mut *other);
    assert_eq!(held.await.unwrap().len(), 1);
    let turn = tokio::spawn(turn);
    let deadline = Instant::now() + Duration::from_secs(30);
    let free = format!("{RECORD} NOWAIT");
    while sqlx::query(sqlx::AssertSqlSafe(free.as_str()))
        .bind(wants.0)
        .fetch_all(pool)
        .await
        .is_ok()
    {
        assert!(!turn.is_finished(), "the turn did not wait");
        assert!(Instant::now() < deadline, "the turn never took the record");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    sqlx::query(RECORD)
        .bind(wants.0)
        .execute(&mut *other)
        .await
        .expect("the turn is the one that ends");
    other.rollback().await.unwrap();
    turn.await.unwrap()
}

/// A started run over one item that has a search row.
async fn run_of(pool: &MySqlPool, kind: BulkKind, item: ItemId) -> (BulkId, HistoryStamp) {
    sqlx::query(
        "INSERT INTO fulltext_search (id, resource, is_public, title, text)
         VALUES (?, 'items', 1, 'Letter', 'Letter')",
    )
    .bind(item.0)
    .execute(pool)
    .await
    .unwrap();
    let bulk = BulkRepo::<Db>::new(pool);
    let new = NewBulk {
        owner_id: None,
        kind,
        query: json!({}),
        change: json!({ "kind": "delete" }),
        items: vec![item],
    };
    let run = bulk.create(&new).await.unwrap().id;
    assert!(bulk.start(run, BulkPhase::Run).await.unwrap());
    let source = HistorySource::Bulk(run);
    (run, HistoryStamp { user: None, source })
}

async fn undo(pool: &MySqlPool, run: BulkId) {
    sqlx::query("UPDATE romeka_bulk SET status = 'done'")
        .execute(pool)
        .await
        .unwrap();
    let bulk = BulkRepo::<Db>::new(pool);
    assert!(bulk.start(run, BulkPhase::Undo).await.unwrap());
}

async fn new_item(pool: &MySqlPool) -> ItemId {
    let items = ItemRepo::<Db>::new(pool);
    items.create(&NewItem::default()).await.unwrap().id()
}

fn link_to(item: ItemId, property: PropertyId) -> ValueTree {
    ValueTree {
        content: ValueContent {
            r#type: "resource:item".to_string(),
            value_resource_id: Some(ResourceId(item.0)),
            value: None,
            ..ValueContent::literal(property, "")
        },
        annotation: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_and_its_undo_are_written() {
    let Some(db) = common::mysql().await else {
        return;
    };
    let item = new_item(&db.pool).await;
    let public = async || {
        let row = ItemRepo::<Db>::new(&db.pool).get(item).await.unwrap();
        row.unwrap().resource.is_public
    };
    let was = public().await;
    let (run, stamp) = run_of(&db.pool, BulkKind::Edit, item).await;

    let pool = db.pool.clone();
    let changed = beaten(&db.pool, (SEARCH_ROW, item), item, async move {
        let turn_over = |image: &BeforeImage| {
            let mut fields = Described::of_image(image).unwrap();
            fields.is_public = !fields.is_public;
            let values = ValueWrites::default();
            Verdict::Write(Written { fields, values })
        };
        let bulk = BulkRepo::<Db>::new(&pool);
        bulk.apply_target(run, item, &stamp, turn_over).await
    });
    assert_eq!(changed.await.unwrap(), Applied::Written);
    assert_eq!(public().await, !was);

    undo(&db.pool, run).await;
    let pool = db.pool.clone();
    let back = beaten(&db.pool, (SEARCH_ROW, item), item, async move {
        let bulk = BulkRepo::<Db>::new(&pool);
        let image = |_: &BeforeImage, kept| Restore::Image(kept);
        bulk.revert_target(run, item, true, &stamp, image).await
    });
    assert_eq!(back.await.unwrap(), Reverted::Restored);
    assert_eq!(public().await, was);
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delete_and_its_undo_are_written() {
    let Some(db) = common::mysql().await else {
        return;
    };
    let w = world!(&db.pool);
    let gone = new_item(&db.pool).await;
    let links = [new_item(&db.pool).await, new_item(&db.pool).await];
    let link = link_to(gone, w.title);
    let values = ValueRepo::<Db>::new(&db.pool);
    for item in links {
        let link = std::slice::from_ref(&link);
        values.replace_all(item.as_resource(), link).await.unwrap();
    }
    let linked = async || {
        let sql = "SELECT COUNT(*) FROM value WHERE value_resource_id = ?";
        let count = sqlx::query_scalar::<Db, i64>(sql).bind(gone.0);
        count.fetch_one(&db.pool).await.unwrap()
    };
    let (run, stamp) = run_of(&db.pool, BulkKind::Delete, gone).await;

    let pool = db.pool.clone();
    let deleted = beaten(&db.pool, (SEARCH_ROW, gone), gone, async move {
        let bulk = BulkRepo::<Db>::new(&pool);
        bulk.trash_target(run, TrashKind::Item, gone, &stamp, |_| None)
            .await
    });
    assert!(matches!(deleted.await.unwrap(), Trashed::Trashed(_)));
    assert_eq!(linked().await, 0);

    undo(&db.pool, run).await;
    let pool = db.pool.clone();
    let back = beaten(&db.pool, (RECORD, links[1]), links[0], async move {
        let bulk = BulkRepo::<Db>::new(&pool);
        bulk.untrash_target(run, gone, &BTreeSet::new(), &stamp)
            .await
    });
    let back = back.await.unwrap();
    assert!(
        matches!(&back, Untrashed::Restored { links_left, .. } if links_left.is_empty()),
        "{back:?}"
    );
    assert_eq!(linked().await, 2);
    db.cleanup().await;
}

/// Run `turn` while a save holds `record`; the save gives it a value and ends when the turn waits.
async fn after_a_save<T: Send + 'static>(
    pool: &MySqlPool,
    record: ItemId,
    property: PropertyId,
    turn: impl Future<Output = T> + Send + 'static,
) -> T {
    let mut save = pool.begin().await.unwrap();
    sqlx::query("UPDATE resource SET modified = '2001-01-01 00:00:00' WHERE id = ?")
        .bind(record.0)
        .execute(&mut *save)
        .await
        .unwrap();
    let turn = tokio::spawn(turn);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!turn.is_finished(), "the turn did not wait");
    sqlx::query(
        "INSERT INTO `value` (resource_id, property_id, type, value, is_public)
         VALUES (?, ?, 'literal', 'saved', 1)",
    )
    .bind(record.0)
    .bind(property.0)
    .execute(&mut *save)
    .await
    .unwrap();
    save.commit().await.unwrap();
    turn.await.unwrap()
}

async fn texts(pool: &MySqlPool, item: ItemId) -> Vec<String> {
    let values = ValueRepo::<Db>::new(pool);
    let values = values.list_for_resource(item.as_resource()).await.unwrap();
    values.into_iter().filter_map(|row| row.value).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_undo_that_waited_for_a_save_replaces_what_it_saved() {
    let Some(db) = common::mysql().await else {
        return;
    };
    let w = world!(&db.pool);
    let item = new_item(&db.pool).await;
    let (run, stamp) = run_of(&db.pool, BulkKind::Edit, item).await;
    let bulk = BulkRepo::<Db>::new(&db.pool);
    let same = |image: &BeforeImage| {
        Verdict::Write(Written {
            fields: Described::of_image(image).unwrap(),
            values: ValueWrites::default(),
        })
    };
    let changed = bulk.apply_target(run, item, &stamp, same).await;
    assert_eq!(changed.unwrap(), Applied::Written);

    undo(&db.pool, run).await;
    let pool = db.pool.clone();
    let back = after_a_save(&db.pool, item, w.title, async move {
        let bulk = BulkRepo::<Db>::new(&pool);
        let image = |_: &BeforeImage, kept| Restore::Image(kept);
        bulk.revert_target(run, item, true, &stamp, image).await
    });
    assert_eq!(back.await.unwrap(), Reverted::Restored);
    assert_eq!(texts(&db.pool, item).await, [""; 0]);
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delete_that_waited_for_a_save_keeps_what_it_saved() {
    let Some(db) = common::mysql().await else {
        return;
    };
    let w = world!(&db.pool);
    let item = new_item(&db.pool).await;
    let (run, stamp) = run_of(&db.pool, BulkKind::Delete, item).await;
    let pool = db.pool.clone();
    let deleted = after_a_save(&db.pool, item, w.title, async move {
        let bulk = BulkRepo::<Db>::new(&pool);
        let no = |_: &TrashImage| None;
        bulk.trash_target(run, TrashKind::Item, item, &stamp, no)
            .await
    });
    assert!(matches!(deleted.await.unwrap(), Trashed::Trashed(_)));

    undo(&db.pool, run).await;
    let bulk = BulkRepo::<Db>::new(&db.pool);
    let back = bulk
        .untrash_target(run, item, &BTreeSet::new(), &stamp)
        .await;
    assert!(matches!(back.unwrap(), Untrashed::Restored { .. }));
    assert_eq!(texts(&db.pool, item).await, ["saved"]);
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_undone_delete_that_waited_for_a_save_leaves_the_saved_record_alone() {
    let Some(db) = common::mysql().await else {
        return;
    };
    let w = world!(&db.pool);
    let (gone, links) = (new_item(&db.pool).await, new_item(&db.pool).await);
    let values = ValueRepo::<Db>::new(&db.pool);
    let link = [link_to(gone, w.title)];
    values
        .replace_all(links.as_resource(), &link)
        .await
        .unwrap();
    let (run, stamp) = run_of(&db.pool, BulkKind::Delete, gone).await;
    let bulk = BulkRepo::<Db>::new(&db.pool);
    let deleted = bulk
        .trash_target(run, TrashKind::Item, gone, &stamp, |_| None)
        .await;
    assert!(matches!(deleted.unwrap(), Trashed::Trashed(_)));

    undo(&db.pool, run).await;
    let pool = db.pool.clone();
    let back = after_a_save(&db.pool, links, w.title, async move {
        let bulk = BulkRepo::<Db>::new(&pool);
        bulk.untrash_target(run, gone, &BTreeSet::new(), &stamp)
            .await
    });
    let back = back.await.unwrap();
    assert!(
        matches!(&back, Untrashed::Restored { links_left, .. } if links_left == &[links.0]),
        "{back:?}"
    );
    let stored = values.list_for_resource(links.as_resource()).await.unwrap();
    assert_eq!(stored.len(), 1, "{stored:?}");
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_delete_records_what_a_save_added_to_a_record_that_links_to_it() {
    let Some(db) = common::mysql().await else {
        return;
    };
    let w = world!(&db.pool);
    let (gone, links) = (new_item(&db.pool).await, new_item(&db.pool).await);
    let values = ValueRepo::<Db>::new(&db.pool);
    let link = [link_to(gone, w.title)];
    let linked = values.replace_all(links.as_resource(), &link).await;
    linked.unwrap();
    let (run, stamp) = run_of(&db.pool, BulkKind::Delete, gone).await;
    let pool = db.pool.clone();
    let deleted = after_a_save(&db.pool, links, w.title, async move {
        let bulk = BulkRepo::<Db>::new(&pool);
        bulk.trash_target(run, TrashKind::Item, gone, &stamp, |_| None)
            .await
    });
    assert!(matches!(deleted.await.unwrap(), Trashed::Trashed(_)));

    let history = ItemHistoryRepo::<Db>::new(&db.pool);
    let entries = history.list(links).await.unwrap();
    let [FieldChange::Values { before, after, .. }] = &entries[0].changes[..] else {
        panic!("{entries:?}");
    };
    assert_eq!((before.len(), after.len()), (2, 1), "{entries:?}");
    assert_eq!(after[0].content.value.as_deref(), Some("saved"));
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_undone_delete_of_a_set_brings_back_the_item_a_save_put_in_it() {
    let Some(db) = common::mysql().await else {
        return;
    };
    let w = world!(&db.pool);
    let (set, item) = (w.sets[0], new_item(&db.pool).await);
    let target = ItemId(set.0);
    let (run, stamp) = run_of(&db.pool, BulkKind::Delete, target).await;
    let mut save = db.pool.begin().await.unwrap();
    let join = "INSERT INTO item_item_set (item_id, item_set_id) VALUES (?, ?)";
    let join = sqlx::query(join).bind(item.0).bind(set.0);
    join.execute(&mut *save).await.unwrap();
    let pool = db.pool.clone();
    let delete = tokio::spawn(async move {
        let bulk = BulkRepo::<Db>::new(&pool);
        bulk.trash_target(run, TrashKind::ItemSet, target, &stamp, |_| None)
            .await
    });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!delete.is_finished(), "the delete did not wait");
    save.commit().await.unwrap();
    assert!(matches!(
        delete.await.unwrap().unwrap(),
        Trashed::Trashed(_)
    ));
    let history = ItemHistoryRepo::<Db>::new(&db.pool);
    assert_eq!(history.list(item).await.unwrap().len(), 1);

    undo(&db.pool, run).await;
    let bulk = BulkRepo::<Db>::new(&db.pool);
    let back = bulk
        .untrash_target(run, target, &BTreeSet::new(), &stamp)
        .await;
    assert!(matches!(back.unwrap(), Untrashed::Restored { .. }));
    let members = "SELECT item_id FROM item_item_set WHERE item_set_id = ?";
    let members = sqlx::query_scalar::<Db, i64>(members).bind(set.0);
    let members = members.fetch_all(&db.pool).await.unwrap();
    assert_eq!(members, [item.0 as i64]);
    db.cleanup().await;
}

/// What the target of `item` says of it.
async fn note(pool: &MySqlPool, item: ItemId) -> Option<String> {
    let sql = "SELECT error FROM romeka_bulk_target WHERE item_id = ?";
    let note = sqlx::query_scalar::<Db, Option<String>>(sql).bind(item.0);
    note.fetch_one(pool).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_undone_delete_that_waited_for_the_delete_of_a_linked_record_leaves_the_link_out() {
    let Some(db) = common::mysql().await else {
        return;
    };
    let w = world!(&db.pool);
    let (item, linked) = (new_item(&db.pool).await, new_item(&db.pool).await);
    let values = ValueRepo::<Db>::new(&db.pool);
    let link = [link_to(linked, w.title)];
    let stored = values.replace_all(item.as_resource(), &link).await;
    stored.unwrap();
    let (run, stamp) = run_of(&db.pool, BulkKind::Delete, item).await;
    let bulk = BulkRepo::<Db>::new(&db.pool);
    let deleted = bulk
        .trash_target(run, TrashKind::Item, item, &stamp, |_| None)
        .await;
    assert!(matches!(deleted.unwrap(), Trashed::Trashed(_)));

    undo(&db.pool, run).await;
    let mut other = db.pool.begin().await.unwrap();
    let delete = sqlx::query("DELETE FROM resource WHERE id = ?").bind(linked.0);
    delete.execute(&mut *other).await.unwrap();
    let pool = db.pool.clone();
    let back = tokio::spawn(async move {
        let bulk = BulkRepo::<Db>::new(&pool);
        bulk.untrash_target(run, item, &BTreeSet::new(), &stamp)
            .await
    });
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!back.is_finished(), "the undo did not wait");
    other.commit().await.unwrap();
    let back = back.await.unwrap();
    assert!(matches!(back, Ok(Untrashed::Restored { .. })), "{back:?}");
    let stored = values.list_for_resource(item.as_resource()).await.unwrap();
    assert!(stored.is_empty(), "{stored:?}");
    assert_eq!(note(&db.pool, item).await.as_deref(), Some("linksAway"));
    db.cleanup().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_waited_stays_out_when_a_save_of_its_record_ends_first() {
    let Some(db) = common::mysql().await else {
        return;
    };
    let w = world!(&db.pool);
    let (gone, links) = (new_item(&db.pool).await, new_item(&db.pool).await);
    let values = ValueRepo::<Db>::new(&db.pool);
    let link = [link_to(gone, w.title)];
    let stored = values.replace_all(links.as_resource(), &link).await;
    stored.unwrap();
    let bulk = BulkRepo::<Db>::new(&db.pool);
    let mut runs = Vec::new();
    for item in [links, gone] {
        let (run, stamp) = run_of(&db.pool, BulkKind::Delete, item).await;
        let deleted = bulk
            .trash_target(run, TrashKind::Item, item, &stamp, |_| None)
            .await;
        assert!(matches!(deleted.unwrap(), Trashed::Trashed(_)));
        undo(&db.pool, run).await;
        runs.push((run, stamp));
    }
    let [(first, _), (second, stamp)] = runs[..] else {
        unreachable!()
    };
    sqlx::query("UPDATE romeka_bulk SET status = 'undoing'")
        .execute(&db.pool)
        .await
        .unwrap();
    for (run, item) in [(first, links), (second, gone)] {
        let back = bulk
            .untrash_target(run, item, &BTreeSet::new(), &stamp)
            .await;
        assert!(matches!(back.unwrap(), Untrashed::Restored { .. }));
    }
    assert_eq!(note(&db.pool, links).await.as_deref(), Some("linksAway"));

    let pool = db.pool.clone();
    let put = after_a_save(&db.pool, links, w.title, async move {
        let bulk = BulkRepo::<Db>::new(&pool);
        bulk.put_links_back(second, (first, links), &stamp).await
    });
    put.await.unwrap();
    assert_eq!(texts(&db.pool, links).await, ["saved"]);
    let stored = values.list_for_resource(links.as_resource()).await.unwrap();
    assert_eq!(stored.len(), 1, "{stored:?}");
    assert_eq!(note(&db.pool, links).await.as_deref(), Some("linksEdited"));
    db.cleanup().await;
}
