//! What a change of a site's items writes in the history of each item, also beside a save of one of
//! them. The MySQL halves also run on MariaDB.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;
use crate::import_writes_db;

use import_db::on_both;
use import_writes_db::world;
use omeka_db::ids::{ItemId, SiteId};
use omeka_db::repos::{ItemHistoryRepo, ItemRepo, ItemSetRepo, ItemSiteRepo, SiteRepo};
use omeka_db::rows::{FieldChange, HistorySource, HistoryStamp, NewItem};

const EDIT: HistoryStamp = HistoryStamp {
    user: None,
    source: HistorySource::Edit,
};

fn sites(before: &[SiteId], after: &[SiteId]) -> Vec<FieldChange> {
    vec![FieldChange::Sites {
        before: before.to_vec(),
        after: after.to_vec(),
    }]
}

/// The changes of each entry of the item, newest first.
macro_rules! entries {
    ($pool:expr, $item:expr) => {
        ItemHistoryRepo::<Db>::new($pool)
            .list($item)
            .await
            .unwrap()
            .into_iter()
            .map(|entry| entry.changes)
            .collect::<Vec<_>>()
    };
}

/// As many items as `N`, without values, sites or history.
macro_rules! items {
    ($pool:expr, $count:expr) => {{
        let mut items: Vec<ItemId> = Vec::new();
        for _ in 0..$count {
            let item = ItemRepo::<Db>::new($pool).create(&NewItem::default()).await;
            items.push(item.unwrap().id());
        }
        items
    }};
}

on_both!(
    a_change_records_every_site_of_each_item_it_changed,
    |pool| {
        let w = world!(pool);
        let [first, second] = w.sites;
        let items = items!(pool, 4);
        let [none, one, both, other] = items[..] else {
            panic!("four items");
        };
        let gone = ItemId(other.0 + 1000);
        let repo = ItemSiteRepo::<Db>::new(pool);
        repo.attach(first, &[one, both]).await.unwrap();
        repo.attach(second, &[both]).await.unwrap();

        // `both` is on the site already, as when another person added it in the meantime.
        let added = repo.change(second, &[none, one, both], &[], &EDIT).await;
        added.unwrap();
        assert_eq!(entries!(pool, none), [sites(&[], &[second])]);
        assert_eq!(entries!(pool, one), [sites(&[first], &[first, second])]);
        assert!(entries!(pool, both).is_empty());

        // `other` is not on the site, and `gone` is no item.
        let removed = repo
            .change(first, &[none], &[one, both, other, gone], &EDIT)
            .await;
        removed.unwrap();
        assert_eq!(
            entries!(pool, none),
            [sites(&[second], &[first, second]), sites(&[], &[second])]
        );
        assert_eq!(
            entries!(pool, one),
            [
                sites(&[first, second], &[second]),
                sites(&[first], &[first, second])
            ]
        );
        assert_eq!(entries!(pool, both), [sites(&[first, second], &[second])]);
        for item in [other, gone] {
            assert!(entries!(pool, item).is_empty());
        }
    }
);

// Items past one statement's worth, each with its own entry.
on_both!(a_change_of_many_items_records_each, |pool| {
    let w = world!(pool);
    let items = items!(pool, 1001);
    let repo = ItemSiteRepo::<Db>::new(pool);
    repo.change(w.sites[0], &items, &[], &EDIT).await.unwrap();
    repo.change(w.sites[1], &[], &items, &EDIT).await.unwrap();
    repo.change(w.sites[0], &[], &items, &EDIT).await.unwrap();
    for item in [items[0], items[999], items[1000]] {
        let site = w.sites[0];
        assert_eq!(
            entries!(pool, item),
            [sites(&[site], &[]), sites(&[], &[site])]
        );
    }
    let entries: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM romeka_item_history")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(entries, 2002);
});

// An import undo reads `modified` to see that somebody changed the item after the import.
on_both!(a_change_moves_modified_of_the_items_it_changed, |pool| {
    let w = world!(pool);
    let items = items!(pool, 3);
    let [joined, left, other] = items[..] else {
        panic!("three items");
    };
    let repo = ItemSiteRepo::<Db>::new(pool);
    repo.attach(w.sites[0], &[left, other]).await.unwrap();
    let old = "UPDATE resource SET modified = '2001-01-01 00:00:00' WHERE id > ?";
    import_db::exec_id!(pool, old, 0);
    repo.change(w.sites[0], &[joined], &[left], &EDIT)
        .await
        .unwrap();
    for (item, moved) in [(joined, true), (left, true), (other, false)] {
        let row = ItemRepo::<Db>::new(pool).get(item).await.unwrap().unwrap();
        let modified = row.resource.modified.unwrap().to_string();
        assert_eq!(modified != "2001-01-01 00:00:00", moved, "{item}");
    }
});

// It reads the same date of an item set, which changes when a site shows, drops or moves it.
on_both!(
    new_item_sets_of_a_site_move_modified_of_those_that_changed,
    |pool| {
        let w = world!(pool);
        let [first, second] = w.sets;
        let sites = SiteRepo::<Db>::new(pool);
        let old = "UPDATE resource SET modified = '2001-01-01 00:00:00' WHERE id > ?";
        for (wanted, moved) in [
            (vec![first, second], vec![first, second]),
            (vec![first, second], vec![]),
            (vec![second, first], vec![first, second]),
            (vec![second], vec![first]),
            (vec![first, second, first], vec![first, second]),
        ] {
            import_db::exec_id!(pool, old, 0);
            sites.replace_item_sets(w.sites[0], &wanted).await.unwrap();
            let mut dated = Vec::new();
            for set in w.sets {
                let row = ItemSetRepo::<Db>::new(pool).get(set).await.unwrap();
                let modified = row.unwrap().resource.modified.unwrap().to_string();
                if modified != "2001-01-01 00:00:00" {
                    dated.push(set);
                }
            }
            assert_eq!(dated, moved, "{wanted:?}");
            let shown = sites.list_item_sets(w.sites[0]).await.unwrap();
            let shown: Vec<_> = shown.iter().map(|row| row.item_set_id).collect();
            let last = wanted.len().min(2);
            assert_eq!(shown, wanted[wanted.len() - last..], "{wanted:?}");
        }
    }
);

/// MySQL and MariaDB answer every plain read of a transaction as of its first one, and end one of
/// two writes that wait for each other. SQLite has one writer at a time.
#[cfg(feature = "mysql")]
mod beside_a_save {
    use std::time::Duration;

    use super::*;

    type Db = sqlx::MySql;

    async fn lock(save: &mut sqlx::Transaction<'_, Db>, item: ItemId) {
        sqlx::query("SELECT id FROM resource WHERE id = ? FOR UPDATE")
            .bind(item.0)
            .execute(&mut **save)
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_change_that_waited_records_the_site_the_save_added() {
        let Some(db) = common::mysql().await else {
            return;
        };
        let w = world!(&db.pool);
        let [first, second] = w.sites;
        let items = items!(&db.pool, 2);
        let mut save = db.pool.begin().await.unwrap();
        lock(&mut save, items[1]).await;

        let (pool, all) = (db.pool.clone(), items.clone());
        let change = tokio::spawn(async move {
            let repo = ItemSiteRepo::<Db>::new(&pool);
            repo.change(second, &all, &[], &EDIT).await
        });
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!change.is_finished(), "the change did not wait");
        for sql in [
            "INSERT INTO item_site (site_id, item_id) VALUES (?, ?)",
            "UPDATE resource SET modified = '2001-01-01 00:00:00' WHERE ? > 0 AND id = ?",
        ] {
            let query = sqlx::query(sql).bind(first.0).bind(items[1].0);
            query.execute(&mut *save).await.unwrap();
        }
        save.commit().await.unwrap();
        change.await.unwrap().unwrap();

        assert_eq!(entries!(&db.pool, items[0]), [sites(&[], &[second])]);
        assert_eq!(
            entries!(&db.pool, items[1]),
            [sites(&[first], &[first, second])]
        );
        db.cleanup().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_change_that_the_server_ended_for_a_save_runs_again() {
        let Some(db) = common::mysql().await else {
            return;
        };
        let w = world!(&db.pool);
        let site = w.sites[0];
        let items = items!(&db.pool, 2);
        let mut save = db.pool.begin().await.unwrap();
        // The server ends the write that has changed the fewest rows.
        for row in 0..300 {
            sqlx::query("INSERT INTO session (id, modified, data) VALUES (?, 0, '')")
                .bind(row.to_string())
                .execute(&mut *save)
                .await
                .unwrap();
        }
        lock(&mut save, items[1]).await;

        let (pool, all) = (db.pool.clone(), items.clone());
        let change = tokio::spawn(async move {
            let repo = ItemSiteRepo::<Db>::new(&pool);
            repo.change(site, &all, &[], &EDIT).await
        });
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!change.is_finished(), "the change did not wait");
        // The save links to the first item, which the change holds.
        lock(&mut save, items[0]).await;
        save.commit().await.unwrap();
        change.await.unwrap().unwrap();

        for item in items {
            assert_eq!(entries!(&db.pool, item), [sites(&[], &[site])]);
        }
        db.cleanup().await;
    }
}
