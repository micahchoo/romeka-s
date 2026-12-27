//! A run stays readable when a later version stored a reason this one does not know, as after a
//! rollback. Every test runs on SQLite and, with the `mysql` feature, on MySQL.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;

use import_db::on_both;
use omeka_db::repos::{BulkRepo, ItemRepo};
use omeka_db::rows::{BulkKind, FailReason, NewBulk, NewItem};
use serde_json::json;

on_both!(
    a_reason_of_a_later_version_is_read_as_no_known_reason,
    |pool| {
        let mut items = Vec::new();
        for _ in 0..2 {
            let item = ItemRepo::<Db>::new(pool)
                .create(&NewItem::default())
                .await
                .unwrap();
            items.push(item.id());
        }
        let bulk = BulkRepo::<Db>::new(pool);
        let run = bulk
            .create(&NewBulk {
                owner_id: None,
                kind: BulkKind::Edit,
                query: json!({}),
                change: json!({}),
                items: items.clone(),
            })
            .await
            .unwrap()
            .id;
        for (item, reason) in items.iter().zip(["denied", "wordOfALaterVersion"]) {
            sqlx::query(
                "UPDATE romeka_bulk_target SET state = 'failed', error = ? WHERE item_id = ?",
            )
            .bind(reason)
            .bind(item.0 as i64)
            .execute(pool)
            .await
            .unwrap();
        }

        let failures: Vec<_> = bulk
            .failures(run, 10)
            .await
            .unwrap()
            .iter()
            .map(|target| (target.item_id, target.error))
            .collect();

        assert_eq!(
            failures,
            [(items[0], Some(FailReason::Denied)), (items[1], None)]
        );
    }
);
