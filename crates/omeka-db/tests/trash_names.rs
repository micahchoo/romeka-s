//! The files the trash names, which a sweep of the store must not take for lost ones. Every test
//! runs on SQLite and, with the `mysql` feature, on MySQL.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;

use import_db::on_both;
use omeka_db::ids::{BulkId, ItemId};
use omeka_db::repos::{BulkRepo, ItemRepo, MediaRepo};
use omeka_db::rows::{
    BulkKind, BulkPhase, HistorySource, HistoryStamp, NewBulk, NewItem, NewMedia, TrashKind,
};
use serde_json::json;

on_both!(
    the_trash_names_the_files_of_its_records_and_a_live_row_its_own,
    |pool| {
        let bulk = BulkRepo::<Db>::new(pool);
        let mut items = Vec::new();
        // More than one page of snapshots.
        for n in 0..=100 {
            let item = ItemRepo::<Db>::new(pool)
                .create(&NewItem::default())
                .await
                .unwrap()
                .id();
            MediaRepo::<Db>::new(pool)
                .create(&NewMedia {
                    item_id: item,
                    ingester: "upload".to_string(),
                    renderer: "file".to_string(),
                    storage_id: Some(format!("scan \"{n}\"")),
                    extension: (n > 0).then(|| "png".to_string()),
                    has_original: true,
                    ..NewMedia::default()
                })
                .await
                .unwrap();
            items.push(item);
        }
        let run = bulk
            .create(&NewBulk {
                owner_id: None,
                kind: BulkKind::Delete,
                query: json!({}),
                change: json!({ "kind": "delete" }),
                items: items.clone(),
            })
            .await
            .unwrap()
            .id;
        assert!(bulk.start(run, BulkPhase::Run).await.unwrap());
        let trash = async |run: BulkId, item: ItemId| {
            let stamp = HistoryStamp {
                user: None,
                source: HistorySource::Bulk(run),
            };
            bulk.trash_target(run, TrashKind::Item, item, &stamp, |_| None)
                .await
                .unwrap();
        };
        let long_ago = "2000-01-01T00:00:00".parse().unwrap();
        let later = "2100-01-01T00:00:00".parse().unwrap();
        let named = async |id: &str, since| {
            let ids = [id.to_string(), "no such file".to_string()];
            bulk.names_now(&ids, since).await.unwrap()
        };
        let first = vec![("scan \"0\"".to_string(), None)];
        let last = vec![("scan \"100\"".to_string(), Some("png".to_string()))];

        assert!(bulk.trashed_names().await.unwrap().is_empty());
        assert_eq!(named("scan \"0\"", later).await, first, "its row names it");

        for item in &items {
            trash(run, *item).await;
        }
        let names = bulk.trashed_names().await.unwrap();
        assert_eq!(names.len(), 101);
        assert!(names.contains(&first[0]) && names.contains(&last[0]));
        assert_eq!(
            named("scan \"0\"", later).await,
            first,
            "a run at work counts whatever the time"
        );
        assert_eq!(named("scan \"100\"", later).await, last);
        assert!(named("scan \"10", later).await.is_empty(), "a whole name");

        sqlx::query("UPDATE romeka_bulk SET status = 'done', ended = '2026-01-01 00:00:00'")
            .execute(pool)
            .await
            .unwrap();
        assert_eq!(named("scan \"0\"", long_ago).await, first);
        assert!(named("scan \"0\"", later).await.is_empty(), "known before");

        // A purge that began still has to delete the files; one that cleared a record is done.
        assert_eq!(bulk.claim_purge(None).await.unwrap(), [run]);
        assert_eq!(bulk.trashed_names().await.unwrap().len(), 101);
        let (_, _, image) = bulk.purged_trash(None, 1).await.unwrap().remove(0);
        bulk.clear_trash(run, items[0], &image.unwrap())
            .await
            .unwrap();
        assert_eq!(bulk.trashed_names().await.unwrap().len(), 100);
        assert!(named("scan \"0\"", long_ago).await.is_empty());
    }
);
