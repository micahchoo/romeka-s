//! The index row of a record holds what its last save stored, also when the index runs beside that
//! save. SQLite and, with the `mysql` feature, MySQL or MariaDB.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;
use crate::import_writes_db;

use std::time::Duration;

use import_db::on_both;
use import_writes_db::world;
use omeka_db::Backend;
use omeka_db::ids::ResourceId;
use omeka_db::repos::{FulltextRepo, ItemRepo, SiteRepo, ValueRepo};
use omeka_db::rows::{ImportResource, NewItem, NewSite, NewSitePage, ValueContent, ValueTree};

/// Long enough for the index to reach the lock.
const READ: Duration = Duration::from_millis(400);

/// Run each statement in `$tx`, with the id of the record, until one is refused.
macro_rules! run_all {
    ($tx:expr, $id:expr, $statements:expr) => {
        async {
            for sql in $statements {
                sqlx::query::<Db>(sqlx::AssertSqlSafe(sql))
                    .bind($id as i64)
                    .execute(&mut *$tx)
                    .await?;
            }
            Ok::<(), sqlx::Error>(())
        }
        .await
    };
}

/// Index with `$index` while somebody else runs `$change`. A statement of `$change` begins with the
/// lock of the record, as each save does. On MySQL that can end the one or the other; the change
/// then runs again, as `Runs` does it.
macro_rules! index_beside {
    ($pool:expr, $id:expr, $resource:literal, $change:expr, $index:expr) => {{
        let mut tx = $pool.begin_with(Db::begin_write()).await.unwrap();
        let hold = format!(
            "UPDATE fulltext_search SET owner_id = NULL WHERE resource = '{}' AND id = ?",
            $resource
        );
        run_all!(tx, $id, [hold.as_str()]).unwrap();
        let index = tokio::spawn($index);
        tokio::time::sleep(READ).await;
        let changed = run_all!(tx, $id, $change);
        match changed {
            Ok(()) => tx.commit().await.unwrap(),
            Err(_) => drop(tx),
        }
        index.await.unwrap().unwrap();
        if changed.is_err() {
            let mut tx = $pool.begin_with(Db::begin_write()).await.unwrap();
            run_all!(tx, $id, $change).unwrap();
            tx.commit().await.unwrap();
        }
    }};
}

macro_rules! text_of {
    ($pool:expr, $resource:literal, $id:expr) => {{
        let rows = FulltextRepo::<Db>::new($pool).list().await.unwrap();
        let row = rows
            .into_iter()
            .find(|row| row.resource == $resource && row.id == ResourceId($id));
        row.unwrap().text.unwrap()
    }};
}

on_both!(
    a_record_saved_beside_the_index_has_the_row_of_that_save,
    |pool| {
        let w = world!(pool);
        let item = ItemRepo::<Db>::new(pool).create(&NewItem::default()).await;
        let item = item.unwrap().id();
        let values = [ValueTree {
            content: ValueContent::literal(w.title, "old"),
            annotation: None,
        }];
        let stored = ValueRepo::<Db>::new(pool);
        stored
            .replace_all(ResourceId(item.0), &values)
            .await
            .unwrap();
        let target = ImportResource::Item(item);
        FulltextRepo::<Db>::new(pool).index(target).await.unwrap();
        assert_eq!(text_of!(pool, "items", item.0), "old");

        let db = pool.clone();
        index_beside!(
            pool,
            item.0,
            "items",
            [
                "UPDATE resource SET title = 'new' WHERE id = ?",
                "UPDATE value SET value = 'new' WHERE resource_id = ?",
                "UPDATE fulltext_search SET text = 'new' WHERE resource = 'items' AND id = ?",
            ],
            async move { FulltextRepo::<Db>::new(&db).index(target).await }
        );

        assert_eq!(text_of!(pool, "items", item.0), "new");
    }
);

on_both!(
    a_page_saved_beside_the_index_has_the_row_of_that_save,
    |pool| {
        let sites = SiteRepo::<Db>::new(pool);
        let site = sites.create(&NewSite::default()).await.unwrap();
        let new = NewSitePage {
            site_id: site.id,
            slug: "a".to_string(),
            title: "Old".to_string(),
            is_public: true,
            ..NewSitePage::default()
        };
        let page = sites.add_page(&new).await.unwrap().id;
        FulltextRepo::<Db>::new(pool)
            .index_page(page, |_| false)
            .await
            .unwrap();

        let db = pool.clone();
        index_beside!(
            pool,
            page.0,
            "site_pages",
            [
                "UPDATE site_page SET title = 'New' WHERE id = ?",
                "UPDATE fulltext_search SET title = 'New' WHERE resource = 'site_pages' AND id = ?",
            ],
            async move {
                FulltextRepo::<Db>::new(&db)
                    .index_page(page, |_| false)
                    .await
            }
        );

        let rows = FulltextRepo::<Db>::new(pool).list().await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title.as_deref(), Some("New"));
    }
);
