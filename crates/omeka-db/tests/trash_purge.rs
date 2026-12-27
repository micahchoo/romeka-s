//! The purge's claim and its read of the trash, page after page. Every test runs on SQLite and, with the
//! `mysql` feature, on MySQL.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;

use std::collections::BTreeSet;
use std::sync::mpsc;
use std::time::Duration;

use import_db::{exec_id, on_both};
use omeka_db::ids::{BulkId, ItemId};
use omeka_db::repos::{BulkRepo, ItemRepo, Trashed, Untrashed};
use omeka_db::rows::{
    BulkKind, BulkPhase, HistorySource, HistoryStamp, NewBulk, NewItem, TrashKind,
};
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
            assert!(bulk.start(run, BulkPhase::Run).await.unwrap());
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

const GROW_OLD: &str = "UPDATE romeka_bulk SET heartbeat = '2000-01-01 00:00:00'";

fn stamp(run: BulkId) -> HistoryStamp {
    HistoryStamp {
        user: None,
        source: HistorySource::Bulk(run),
    }
}

/// A delete run of new items, previewed. Expands where `Db` names the engine.
macro_rules! delete_of {
    ($pool:expr, $count:expr) => {{
        let mut items: Vec<ItemId> = Vec::new();
        for _ in 0..$count {
            let new = ItemRepo::<Db>::new($pool)
                .create(&NewItem::default())
                .await;
            items.push(new.unwrap().id());
        }
        let new = NewBulk {
            owner_id: None,
            kind: BulkKind::Delete,
            query: json!({}),
            change: json!({ "kind": "delete" }),
            items: items.clone(),
        };
        let run = BulkRepo::<Db>::new($pool).create(&new).await.unwrap().id;
        (run, items)
    }};
}

on_both!(
    a_worker_that_outlived_its_run_moves_no_more_records,
    |pool| {
        let bulk = BulkRepo::<Db>::new(pool);
        let (run, items) = delete_of!(pool, 2);
        let trash = async |item| {
            bulk.trash_target(run, TrashKind::Item, item, &stamp(run), |_| None)
                .await
                .unwrap()
        };
        let untrash = async |item| {
            bulk.untrash_target(run, item, &BTreeSet::new(), &stamp(run))
                .await
                .unwrap()
        };
        let settle = async || {
            sqlx::query(GROW_OLD).execute(pool).await.unwrap();
            assert_eq!(bulk.settle_dead().await.unwrap(), [run]);
        };
        assert!(bulk.start(run, BulkPhase::Run).await.unwrap());
        assert!(matches!(trash(items[0]).await, Trashed::Trashed(_)));
        settle().await;
        assert_eq!(trash(items[1]).await, Trashed::Settled);

        assert!(bulk.start(run, BulkPhase::Undo).await.unwrap());
        let image = bulk.trash_image(run, items[0]).await.unwrap();
        assert!(image.is_some());
        assert_eq!(
            trash(items[1]).await,
            Trashed::Settled,
            "an undo has the run now"
        );
        settle().await;
        let image = bulk.trash_image(run, items[0]).await.unwrap();
        assert_eq!(image, None, "no files to move back");
        assert_eq!(untrash(items[0]).await, Untrashed::Settled);

        assert_eq!(bulk.claim_purge(None).await.unwrap(), [run]);
        assert_eq!(untrash(items[0]).await, Untrashed::Settled);
        assert_eq!(trash(items[1]).await, Trashed::Settled);
        let there = ItemRepo::<Db>::new(pool);
        assert!(there.get(items[0]).await.unwrap().is_none());
        assert!(there.get(items[1]).await.unwrap().is_some());
        assert_eq!(bulk.purged_trash(None, 10).await.unwrap().len(), 1);
    }
);

on_both!(a_claim_waits_for_the_record_whose_turn_it_is, |pool| {
    let bulk = BulkRepo::<Db>::new(pool);
    let (run, items) = delete_of!(pool, 1);
    assert!(bulk.start(run, BulkPhase::Run).await.unwrap());
    sqlx::query(GROW_OLD).execute(pool).await.unwrap();
    let (claimed, claim) = mpsc::channel();
    let mut claiming = None;
    let trashed = bulk
        .trash_target(run, TrashKind::Item, items[0], &stamp(run), |_| {
            let (pool, claimed) = (pool.clone(), claimed.clone());
            claiming = Some(tokio::spawn(async move {
                let bulk = BulkRepo::<Db>::new(&pool);
                assert_eq!(bulk.settle_dead().await.unwrap(), [run]);
                let runs = bulk.claim_purge(None).await.unwrap();
                claimed.send(runs).unwrap();
            }));
            let early = claim.recv_timeout(Duration::from_millis(500));
            assert!(
                early.is_err(),
                "the run was claimed in the middle of a turn"
            );
            None
        })
        .await;
    assert!(matches!(trashed.unwrap(), Trashed::Trashed(_)));
    claiming.unwrap().await.unwrap();
    assert_eq!(claim.recv().unwrap(), [run]);
    let left = bulk.purged_trash(None, 10).await.unwrap();
    assert_eq!(left.len(), 1, "the purge sees what the turn did");
});
