//! Reading the bulk runs deletes each expired preview with its targets and nothing else. Every test
//! runs on SQLite and, with the `mysql` feature, on MySQL.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;

use import_db::on_both;
use omeka_db::repos::{BulkRepo, ItemRepo};
use omeka_db::rows::{BulkKind, NewBulk, NewItem};
use serde_json::json;

on_both!(
    an_expired_preview_goes_with_its_targets_and_other_runs_stay,
    |pool| {
        let item = ItemRepo::<Db>::new(pool)
            .create(&NewItem::default())
            .await
            .unwrap()
            .id();
        let bulk = BulkRepo::<Db>::new(pool);
        let mut ids = Vec::new();
        for _ in 0..3 {
            let new = NewBulk {
                owner_id: None,
                kind: BulkKind::Edit,
                query: json!({}),
                change: json!({}),
                items: vec![item],
            };
            ids.push(bulk.create(&new).await.unwrap().id);
        }
        let [ran, expired, fresh] = ids[..] else {
            panic!("three runs")
        };
        for (status, created, id) in [
            ("done", "2000-01-01 00:00:00", ran),
            ("previewed", "2000-01-01 00:00:00", expired),
        ] {
            sqlx::query("UPDATE romeka_bulk SET status = ?, created = ? WHERE id = ?")
                .bind(status)
                .bind(created)
                .bind(id.0 as i64)
                .execute(pool)
                .await
                .unwrap();
        }

        assert_eq!(bulk.settle_dead().await.unwrap(), []);

        assert!(bulk.get(ran).await.unwrap().is_some());
        assert!(bulk.get(expired).await.unwrap().is_none());
        assert!(bulk.get(fresh).await.unwrap().is_some());
        let targets: Vec<i64> =
            sqlx::query_scalar("SELECT bulk_id FROM romeka_bulk_target ORDER BY bulk_id")
                .fetch_all(pool)
                .await
                .unwrap();
        assert_eq!(targets, [ran.0 as i64, fresh.0 as i64]);
    }
);
