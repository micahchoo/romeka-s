//! A write that takes a value away takes its note with it. A damaged row can name an item as the
//! note of a value: that item and its values stay. Every write that removes notes is here, on both
//! engines.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;
use crate::import_writes_db;

use std::collections::BTreeSet;

use import_db::on_both;
use import_writes_db::world;
use omeka_db::ids::{AnnotationId, ItemId, PropertyId};
use omeka_db::repos::{BulkRepo, ImportWrites, ItemRepo, MediaRepo, ValueRepo};
use omeka_db::rows::{
    AnnotationTree, BulkKind, BulkPhase, HistorySource, HistoryStamp, ImportAction, ImportFields,
    ImportResource, ItemSlots, NewBulk, NewItem, NewMedia, NewResource, TrashKind, ValueContent,
    ValueTree,
};
use serde_json::json;

const EDIT: HistoryStamp = HistoryStamp {
    user: None,
    source: HistorySource::Edit,
};

fn text(property: PropertyId, text: &str) -> ValueTree {
    ValueTree {
        content: ValueContent::literal(property, text),
        annotation: None,
    }
}

fn noted(property: PropertyId) -> ValueTree {
    ValueTree {
        annotation: Some(AnnotationTree {
            resource: NewResource::default(),
            values: vec![text(property, "a real note")],
        }),
        ..text(property, "with a note")
    }
}

/// An item with two values: one with a real note, one that names another item as its note. Answers
/// both items.
macro_rules! damaged {
    ($pool:expr, $title:expr) => {{
        let items = ItemRepo::<Db>::new($pool);
        let values = ValueRepo::<Db>::new($pool);
        let named = items.create(&NewItem::default()).await.unwrap().id();
        let kept = [text($title, "kept"), noted($title)];
        values
            .replace_all(named.as_resource(), &kept)
            .await
            .unwrap();
        sqlx::query("INSERT INTO value_annotation (id) VALUES (?)")
            .bind(named.0 as i64)
            .execute($pool)
            .await
            .unwrap();
        let record = items.create(&NewItem::default()).await.unwrap().id();
        let own = [text($title, "names an item"), noted($title)];
        values
            .replace_all(record.as_resource(), &own)
            .await
            .unwrap();
        let mut first = values
            .list_for_resource(record.as_resource())
            .await
            .unwrap()
            .remove(0);
        first.value_annotation_id = Some(AnnotationId(named.0));
        assert!(values.update(&first).await.unwrap());
        (record, named)
    }};
}

/// The named item has its two values and note, and `left` real notes are left in all.
macro_rules! assert_kept {
    ($pool:expr, $named:expr, $left:expr, $write:expr) => {{
        let item = ItemRepo::<Db>::new($pool).get($named).await.unwrap();
        assert!(item.is_some(), "{}: the item is gone", $write);
        let values = ValueRepo::<Db>::new($pool)
            .list_for_resource($named.as_resource())
            .await
            .unwrap();
        assert_eq!(values.len(), 2, "{}", $write);
        assert_eq!(values[0].value.as_deref(), Some("kept"), "{}", $write);
        assert!(values[1].value_annotation_id.is_some(), "{}", $write);
        let notes: i64 =
            sqlx::query_scalar::<Db, i64>("SELECT COUNT(*) FROM value WHERE value = 'a real note'")
                .fetch_one($pool)
                .await
                .unwrap();
        assert_eq!(notes, $left, "{}: real notes", $write);
    }};
}

on_both!(a_save_leaves_the_item_a_value_names_as_its_note, |pool| {
    let title = world!(pool).title;
    let values = ValueRepo::<Db>::new(pool);

    let (record, named) = damaged!(pool, title);
    values
        .replace_all(record.as_resource(), &[text(title, "new")])
        .await
        .unwrap();
    assert_kept!(pool, named, 1, "a save");

    let (record, named) = damaged!(pool, title);
    let stored = values.list_for_resource(record.as_resource()).await;
    let ids: Vec<_> = stored.unwrap().into_iter().map(|row| row.id).collect();
    values
        .rewrite(ImportResource::Item(record), &ids, &[], &EDIT)
        .await
        .unwrap();
    assert_kept!(pool, named, 2, "a bulk change");

    let (record, named) = damaged!(pool, title);
    let saved = ItemRepo::<Db>::new(pool)
        .save_values(record, &EDIT, |_| Vec::new())
        .await;
    assert!(saved.unwrap());
    assert_kept!(pool, named, 3, "a value put back");
});

on_both!(
    an_import_leaves_the_item_a_value_names_as_its_note,
    |pool| {
        let title = world!(pool).title;
        let (record, named) = damaged!(pool, title);
        let fields = ImportFields {
            values: vec![ValueContent::literal(title, "imported")],
            ..ImportFields::default()
        };
        let mut tx = pool.begin().await.unwrap();
        let mut writes = ImportWrites::<Db>::new(&mut tx);
        let target = ImportResource::Item(record);
        let before = writes.before_image(target).await.unwrap().unwrap();
        writes
            .apply_item(
                record,
                ImportAction::Replace,
                &fields,
                &ItemSlots::default(),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_kept!(pool, named, 1, "an import");

        // The undo writes the damaged note as a note of its own, a copy.
        let mut tx = pool.begin().await.unwrap();
        let mut writes = ImportWrites::<Db>::new(&mut tx);
        assert!(writes.restore(target, &before).await.unwrap());
        tx.commit().await.unwrap();
        let item = ItemRepo::<Db>::new(pool).get(named).await.unwrap();
        assert!(item.is_some(), "the undo of an import");
    }
);

on_both!(
    the_trash_leaves_the_item_a_value_names_as_its_note,
    |pool| {
        let title = world!(pool).title;
        let (record, named) = damaged!(pool, title);
        let bulk = BulkRepo::<Db>::new(pool);
        let run = bulk
            .create(&NewBulk {
                owner_id: None,
                kind: BulkKind::Delete,
                query: json!({}),
                change: json!({ "kind": "delete" }),
                items: vec![record],
            })
            .await
            .unwrap()
            .id;
        let stamp = HistoryStamp {
            user: None,
            source: HistorySource::Bulk(run),
        };
        assert!(bulk.start(run, BulkPhase::Run).await.unwrap());
        bulk.trash_target(run, TrashKind::Item, record, &stamp, |_| None)
            .await
            .unwrap();
        let gone: Option<_> = ItemRepo::<Db>::new(pool).get(record).await.unwrap();
        assert!(gone.is_none());
        assert_kept!(pool, named, 1, "a delete into the trash");

        sqlx::query("UPDATE romeka_bulk SET status = 'undoing'")
            .execute(pool)
            .await
            .unwrap();
        bulk.untrash_target(run, record, &BTreeSet::new(), &stamp)
            .await
            .unwrap();
        let back = ValueRepo::<Db>::new(pool)
            .list_for_resource(record.as_resource())
            .await
            .unwrap();
        assert_eq!(back.len(), 2);
        assert_kept!(pool, named, 2, "the undo of a delete");
    }
);

on_both!(a_thumbnail_mark_changes_nothing_else_of_a_media, |pool| {
    let media = MediaRepo::<Db>::new(pool);
    let item: ItemId = ItemRepo::<Db>::new(pool)
        .create(&NewItem::default())
        .await
        .unwrap()
        .id();
    let row = media
        .create(&NewMedia {
            item_id: item,
            ingester: "upload".to_string(),
            renderer: "file".to_string(),
            alt_text: Some("A cat".to_string()),
            ..NewMedia::default()
        })
        .await
        .unwrap();
    assert!(!row.has_thumbnails);
    let stored = media.get(row.id()).await.unwrap().unwrap();
    for _ in 0..2 {
        assert!(media.mark_thumbnails(row.id()).await.unwrap());
        let mut marked = media.get(row.id()).await.unwrap().unwrap();
        assert!(marked.has_thumbnails);
        marked.has_thumbnails = false;
        assert_eq!(marked, stored);
    }
    media.delete(row.id()).await.unwrap();
    assert!(!media.mark_thumbnails(row.id()).await.unwrap());
});
