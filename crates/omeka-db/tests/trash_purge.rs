//! The purge's read of the trash, page after page. Every test runs on SQLite and, with the
//! `mysql` feature, on MySQL.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;
mod import_db;

use import_db::{exec_id, on_both};
use omeka_db::repos::{BulkRepo, ItemRepo};
use omeka_db::rows::{BulkKind, HistorySource, HistoryStamp, NewBulk, NewItem, TrashKind};
use serde_json::json;

on_both!(
    the_purge_reads_each_record_once_past_those_it_had_to_leave,
    |pool| {
        let bulk = BulkRepo::<Db>::new(pool);
        let mut expected = Vec::new();
        let mut all = Vec::new();
        for _ in 0..6 {
            let new = ItemRepo::<Db>::new(pool).create(&NewItem::default()).await;
            all.push(new.unwrap().id());
        }
        // The second run holds the lower item ids, so the order is by run first.
        for items in [all.split_off(3), all] {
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
            let stamp = HistoryStamp {
                user: None,
                source: HistorySource::Bulk(run),
            };
            for item in items {
                bulk.trash_target(run, TrashKind::Item, item, &stamp, |_| None)
                    .await
                    .unwrap();
                expected.push((run, item));
            }
        }
        assert!(bulk.purged_trash(None, 10).await.unwrap().is_empty());
        sqlx::query("UPDATE romeka_bulk SET status = 'done', ended = '2026-01-01 00:00:00'")
            .execute(pool)
            .await
            .unwrap();
        bulk.claim_purge(None).await.unwrap();
        exec_id!(
            pool,
            "UPDATE romeka_bulk_target SET image = '{}' WHERE item_id = ?",
            expected[1].1.0
        );

        let (mut seen, mut unread, mut after) = (Vec::new(), Vec::new(), None);
        loop {
            let page = bulk.purged_trash(after, 2).await.unwrap();
            if page.is_empty() {
                break;
            }
            for (run, item, image) in page {
                after = Some((run, item));
                seen.push((run, item));
                if image.is_err() {
                    unread.push((run, item));
                }
            }
        }
        assert_eq!(seen, expected);
        assert_eq!(unread, expected[1..2]);
    }
);
