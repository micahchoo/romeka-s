//! The search rows of a record that goes to the trash and comes back. They are written with the
//! record: a job that is killed after one turn passes that record when it goes on, so nothing
//! would write them later. Every test runs on SQLite and, with the `mysql` feature, on MySQL.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;

use std::collections::BTreeSet;

use import_db::on_both;
use omeka_db::ids::ItemId;
use omeka_db::repos::{
    BulkRepo, FulltextRepo, ItemRepo, MediaRepo, PropertyRepo, Trashed, Untrashed, ValueRepo,
    VocabularyRepo,
};
use omeka_db::rows::{
    BulkKind, BulkPhase, HistorySource, HistoryStamp, ImportResource, NewBulk, NewItem, NewMedia,
    NewProperty, NewVocabulary, TrashKind, ValueContent,
};
use serde_json::json;

on_both!(a_turn_writes_the_search_rows_with_the_record, |pool| {
    let bulk = BulkRepo::<Db>::new(pool);
    let vocabulary = VocabularyRepo::<Db>::new(pool)
        .create(&NewVocabulary {
            owner_id: None,
            namespace_uri: "http://example.org/".to_string(),
            prefix: "ex".to_string(),
            label: "Example".to_string(),
            comment: None,
        })
        .await
        .unwrap()
        .id;
    let property = PropertyRepo::<Db>::new(pool)
        .create(&NewProperty {
            owner_id: None,
            vocabulary_id: vocabulary,
            local_name: "note".to_string(),
            label: "Note".to_string(),
            comment: None,
        })
        .await
        .unwrap()
        .id;
    let item = ItemRepo::<Db>::new(pool)
        .create(&NewItem::default())
        .await
        .unwrap()
        .id();
    let media = MediaRepo::<Db>::new(pool)
        .create(&NewMedia {
            item_id: item,
            ingester: "upload".to_string(),
            renderer: "file".to_string(),
            storage_id: Some("scan".to_string()),
            ..NewMedia::default()
        })
        .await
        .unwrap()
        .id();
    for (record, word) in [
        (item.as_resource(), "harbour"),
        (media.as_resource(), "lighthouse"),
    ] {
        ValueRepo::<Db>::new(pool)
            .create(&ValueContent::literal(property, word).on(record))
            .await
            .unwrap();
    }
    let index = FulltextRepo::<Db>::new(pool);
    index.index(ImportResource::Media(media)).await.unwrap();
    index.index(ImportResource::Item(item)).await.unwrap();
    let before = index.list().await.unwrap();
    assert_eq!(before.len(), 2);

    for (kind, target) in [(TrashKind::Item, item), (TrashKind::Media, ItemId(media.0))] {
        let run = bulk
            .create(&NewBulk {
                owner_id: None,
                kind: BulkKind::Delete,
                query: json!({}),
                change: json!({ "kind": "delete" }),
                items: vec![target],
            })
            .await
            .unwrap()
            .id;
        let stamp = HistoryStamp {
            user: None,
            source: HistorySource::Bulk(run),
        };
        assert!(bulk.start(run, BulkPhase::Run).await.unwrap());
        let gone = bulk.trash_target(run, kind, target, &stamp, |_| None);
        assert!(matches!(gone.await.unwrap(), Trashed::Trashed(_)));
        let left = index.list().await.unwrap();
        let texts: Vec<_> = left.into_iter().filter_map(|row| row.text).collect();
        match kind {
            TrashKind::Item => assert!(texts.is_empty(), "{texts:?}"),
            _ => assert_eq!(
                texts,
                ["harbour"],
                "the item no longer has the file's words"
            ),
        }

        sqlx::query("UPDATE romeka_bulk SET status = 'done' WHERE status = 'running'")
            .execute(pool)
            .await
            .unwrap();
        assert!(bulk.start(run, BulkPhase::Undo).await.unwrap());
        let sites = BTreeSet::new();
        let back = bulk.untrash_target(run, target, &sites, &stamp);
        assert!(matches!(back.await.unwrap(), Untrashed::Restored { .. }));
        assert_eq!(index.list().await.unwrap(), before, "{kind:?}");
        sqlx::query("UPDATE romeka_bulk SET status = 'undone' WHERE status = 'undoing'")
            .execute(pool)
            .await
            .unwrap();
    }
});
