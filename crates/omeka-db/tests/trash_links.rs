//! The links between records that go to the trash and come back, as the turns of an undo put them
//! in place. Every test runs on SQLite and, with the `mysql` feature, on MySQL. What the job makes
//! of the turns is in `omeka-cli/tests/bulk_delete_links.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;
use crate::import_writes_db;

use std::collections::BTreeSet;

use import_db::on_both;
use import_writes_db::world;
use omeka_db::ids::{ItemId, PropertyId, ResourceId};
use omeka_db::repos::{BulkRepo, ItemRepo, Trashed, Untrashed, ValueRepo};
use omeka_db::rows::{
    AnnotationTree, BulkKind, BulkPhase, HistorySource, HistoryStamp, NewBulk, NewItem,
    NewResource, TrashKind, ValueContent, ValueTree,
};
use serde_json::json;

fn link(property: PropertyId, to: ItemId, note: Vec<ValueTree>) -> ValueTree {
    let annotation = (!note.is_empty()).then(|| AnnotationTree {
        resource: NewResource::default(),
        values: note,
    });
    ValueTree {
        content: ValueContent {
            r#type: "resource:item".to_string(),
            value_resource_id: Some(ResourceId(to.0)),
            value: None,
            ..ValueContent::literal(property, "")
        },
        annotation,
    }
}

macro_rules! items {
    ($pool:expr, $count:expr) => {{
        let mut items: Vec<ItemId> = Vec::new();
        for _ in 0..$count {
            let new = ItemRepo::<Db>::new($pool).create(&NewItem::default()).await;
            items.push(new.unwrap().id());
        }
        items
    }};
}

/// Each value of `$items` with its annotation's, whole.
macro_rules! values {
    ($pool:expr, $items:expr) => {{
        let repo = ValueRepo::<Db>::new($pool);
        let mut all = Vec::new();
        for item in $items {
            for value in repo.list_for_resource(item.as_resource()).await.unwrap() {
                let note = value.value_annotation_id;
                all.push(value);
                if let Some(note) = note {
                    all.extend(repo.list_for_resource(note.as_resource()).await.unwrap());
                }
            }
        }
        all
    }};
}

/// A finished delete of `$items`, taken in id order as the job takes them.
macro_rules! trashed {
    ($pool:expr, $items:expr) => {{
        let bulk = BulkRepo::<Db>::new($pool);
        let new = NewBulk {
            owner_id: None,
            kind: BulkKind::Delete,
            query: json!({}),
            change: json!({ "kind": "delete" }),
            items: $items.to_vec(),
        };
        let run = bulk.create(&new).await.unwrap().id;
        assert!(bulk.start(run, BulkPhase::Run).await.unwrap());
        let stamp = HistoryStamp {
            user: None,
            source: HistorySource::Bulk(run),
        };
        for item in bulk
            .open_targets(run, BulkPhase::Run, None, 100)
            .await
            .unwrap()
        {
            let gone = bulk
                .trash_target(run, TrashKind::Item, item, &stamp, |_| None)
                .await;
            assert!(matches!(gone.unwrap(), Trashed::Trashed(_)));
        }
        ended!($pool, "done");
        run
    }};
}

macro_rules! ended {
    ($pool:expr, $status:expr) => {
        sqlx::query("UPDATE romeka_bulk SET status = ? WHERE status IN ('running', 'undoing')")
            .bind($status)
            .execute($pool)
            .await
            .unwrap()
    };
}

/// Put `$first` back, then the rest as the job does, then the links that waited.
macro_rules! undone {
    ($pool:expr, $run:expr, $first:expr) => {{
        let bulk = BulkRepo::<Db>::new($pool);
        assert!(bulk.start($run, BulkPhase::Undo).await.unwrap());
        let stamp = HistoryStamp {
            user: None,
            source: HistorySource::BulkUndo($run),
        };
        let mut order: Vec<ItemId> = $first.to_vec();
        order.extend(bulk.open_trash($run, None, 100).await.unwrap());
        for item in order {
            let back = bulk
                .untrash_target($run, item, &BTreeSet::new(), &stamp)
                .await
                .unwrap();
            assert!(
                matches!(back, Untrashed::Restored { .. } | Untrashed::Settled),
                "{back:?}"
            );
        }
        for waiting in bulk.waiting_for_links().await.unwrap() {
            bulk.put_links_back($run, waiting, &stamp).await.unwrap();
        }
        assert!(bulk.failures($run, 10).await.unwrap().is_empty());
        ended!($pool, "undone");
    }};
}

on_both!(
    links_come_back_with_their_annotations_in_any_order,
    |pool| {
        let field = world!(pool).relation;
        let items = items!(pool, 4);
        let &[a, b, c, d] = &items[..] else {
            unreachable!()
        };
        let values = ValueRepo::<Db>::new(pool);
        for (on, to) in [(a, b), (b, c), (c, a), (d, a)] {
            let note = vec![link(field, on, vec![]), link(field, to, vec![])];
            let trees = [
                link(field, to, vec![]),
                link(field, on, vec![]),
                link(field, to, note),
            ];
            values.replace_all(on.as_resource(), &trees).await.unwrap();
        }
        let before = values!(pool, &items);
        assert_eq!(before.len(), 20);
        for first in [&[][..], &[a, b, c], &[a, b], &[b, a], &[c], &[a, d]] {
            let run = trashed!(pool, &items[..3]);
            assert_eq!(values!(pool, &items).len(), 1);
            let first: Vec<_> = first.iter().copied().filter(|item| *item != d).collect();
            undone!(pool, run, first);
            assert_eq!(values!(pool, &items), before, "{first:?} came back first");
        }
        let waiting = BulkRepo::<Db>::new(pool).waiting_for_links().await;
        assert!(waiting.unwrap().is_empty());
    }
);

on_both!(two_deletes_undone_in_either_order_keep_a_link, |pool| {
    let field = world!(pool).relation;
    let items = items!(pool, 2);
    let link = link(field, items[1], vec![link(field, items[1], vec![])]);
    ValueRepo::<Db>::new(pool)
        .replace_all(items[0].as_resource(), &[link])
        .await
        .unwrap();
    let before = values!(pool, &items);
    for order in [[0, 1], [1, 0]] {
        for undo_order in [[0, 1], [1, 0]] {
            let mut runs = Vec::new();
            for at in order {
                runs.push(trashed!(pool, &items[at..=at]));
            }
            let run = runs[undo_order[0]];
            let bulk = BulkRepo::<Db>::new(pool);
            assert!(bulk.start(run, BulkPhase::Undo).await.unwrap());
            let stamp = HistoryStamp {
                user: None,
                source: HistorySource::BulkUndo(run),
            };
            let item = items[order[undo_order[0]]];
            let back = bulk
                .untrash_target(run, item, &BTreeSet::new(), &stamp)
                .await;
            assert!(matches!(back.unwrap(), Untrashed::Restored { .. }));
            ended!(pool, "undone");
            undone!(pool, runs[undo_order[1]], []);
            assert_eq!(values!(pool, &items), before, "{order:?}, {undo_order:?}");
        }
    }
});

on_both!(the_links_of_a_record_many_name_come_back, |pool| {
    let field = world!(pool).relation;
    let items = items!(pool, 60);
    let values = ValueRepo::<Db>::new(pool);
    for item in &items[1..] {
        let link = [link(field, items[0], vec![])];
        values.replace_all(item.as_resource(), &link).await.unwrap();
    }
    let before = values!(pool, &items);
    let run = trashed!(pool, &items[..1]);
    assert!(values!(pool, &items).is_empty());
    undone!(pool, run, []);
    assert_eq!(values!(pool, &items), before);
    let entries: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM romeka_item_history")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(entries, 59 * 2 + 1, "one entry for each change of an item");
});
