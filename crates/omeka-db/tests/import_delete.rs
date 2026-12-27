//! The deletes of import undo (`ImportTouchRepo::delete_as_seen`): a record goes only while it is as
//! it was seen. On SQLite and, with the `mysql` feature, on MySQL and MariaDB.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;
use crate::import_writes_db;

use std::cell::Cell;
use std::time::Duration;

use import_db::on_both;
use import_writes_db::{World, world};
use omeka_db::Backend;
use omeka_db::ids::{ItemId, MediaId};
use omeka_db::repos::{
    Deletion, ImportTouchRepo, ItemHistoryRepo, ItemRepo, MediaRepo, Presence, SiteRepo, ValueRepo,
};
use omeka_db::rows::{
    FieldChange, HistorySource, HistoryStamp, ImportTarget, NewItem, NewMedia, NewSitePage,
    ValueContent, ValueTree,
};

const EDIT: HistoryStamp = HistoryStamp {
    user: None,
    source: HistorySource::Edit,
};

/// Each write that somebody could make on a record, with the record.
/// `theirs` is a file of another item.
fn writes(w: &World, item: ItemId, file: MediaId, theirs: MediaId) -> Vec<(ImportTarget, String)> {
    let year = Cell::new(2030);
    let edit = |id: u64| {
        year.set(year.get() + 1);
        let year = year.get();
        format!("UPDATE resource SET modified = '{year}-01-01 00:00:00' WHERE id = {id}")
    };
    let other = w.other.0;
    let link = |id: u64| {
        format!(
            "INSERT INTO `value` (resource_id, property_id, value_resource_id, type, is_public)
             VALUES ({other}, {}, {id}, 'resource', 1)",
            w.relation.0
        )
    };
    let join = |item: u64, set: u64| {
        format!("INSERT INTO item_item_set (item_id, item_set_id) VALUES ({item}, {set})")
    };
    // What a gallery shows is in the settings of its block.
    let block = "INSERT INTO site_page_block (page_id, layout, data, layout_data, position)
                 VALUES (1, 'html', '{}', '{}', 1)"
        .to_string();
    let attach = |item: u64, file: &str| {
        format!(
            "INSERT INTO site_block_attachment (block_id, item_id, media_id, caption, position)
             SELECT MAX(id), {item}, {file}, '', 1 FROM site_page_block"
        )
    };
    let note = format!(
        "INSERT INTO romeka_media_annotation
             (media_id, created, modified, motivation, selector_kind, body_json, body_text)
         VALUES ({}, '2030-01-01 00:00:00', '2030-01-01 00:00:00', 'commenting', 'whole', '{{}}', 'n')",
        file.0
    );
    let on_item = ImportTarget::Item(item);
    let on_file = ImportTarget::Media(file);
    let set = w.sets[0];
    vec![
        (on_item, edit(item.0)),
        (on_item, link(item.0)),
        (on_file, edit(file.0)),
        (on_file, link(file.0)),
        (on_file, note.clone()),
        // The item takes its files along, so what changes one of them counts for the item.
        (on_item, edit(file.0)),
        (on_item, link(file.0)),
        (on_item, note),
        (
            on_item,
            format!(
                "UPDATE media SET item_id = {} WHERE id = {}",
                item.0, theirs.0
            ),
        ),
        (on_item, block.clone()),
        (on_file, block),
        (on_item, attach(item.0, "NULL")),
        (on_file, attach(item.0, &file.0.to_string())),
        (on_item, attach(other, &file.0.to_string())),
        (
            on_file,
            format!("UPDATE media SET item_id = {other} WHERE id = {}", file.0),
        ),
        (ImportTarget::ItemSet(set), edit(set.0)),
        (ImportTarget::ItemSet(set), link(set.0)),
        (ImportTarget::ItemSet(set), join(other, set.0)),
        (
            ImportTarget::ResourceTemplate(w.template),
            format!(
                "UPDATE resource SET resource_template_id = {} WHERE id = {other}",
                w.template.0
            ),
        ),
        (
            ImportTarget::Property(w.subject),
            format!(
                "INSERT INTO `value` (resource_id, property_id, value, type, is_public)
                 VALUES ({other}, {}, 'theirs', 'literal', 1)",
                w.subject.0
            ),
        ),
    ]
}

/// A new file of an item.
macro_rules! file_in {
    ($pool:expr, $item:expr) => {
        MediaRepo::<Db>::new($pool)
            .create(&NewMedia {
                item_id: $item,
                ingester: "html".into(),
                renderer: "html".into(),
                ..NewMedia::default()
            })
            .await
            .unwrap()
            .id()
    };
}

/// Each write of [`writes`] on a record that was seen before it, then the delete.
macro_rules! each_write {
    ($pool:expr, |$sql:ident, $delete:ident| $body:block) => {{
        let w = world!($pool);
        let item = ItemRepo::<Db>::new($pool)
            .create(&NewItem::default())
            .await
            .unwrap()
            .id();
        let file = file_in!($pool, item);
        let theirs = file_in!($pool, w.other);
        let page = SiteRepo::<Db>::new($pool)
            .add_page(&NewSitePage {
                site_id: w.sites[0],
                slug: "page".into(),
                title: "Page".into(),
                ..NewSitePage::default()
            })
            .await
            .unwrap();
        assert_eq!(page.id.0, 1);
        for (target, $sql) in writes(&w, item, file, theirs) {
            let seen = ImportTouchRepo::<Db>::new($pool)
                .seen(target)
                .await
                .unwrap();
            let pool = $pool.clone();
            let $delete = async move {
                ImportTouchRepo::<Db>::new(&pool)
                    .delete_as_seen(target, &seen, &EDIT)
                    .await
            };
            let done = $body;
            assert_eq!(done, Deletion::Changed, "{}", $sql);
            let there = ImportTouchRepo::<Db>::new($pool)
                .presence(target)
                .await
                .unwrap();
            assert_ne!(there, Presence::Gone, "{}", $sql);
        }
        (w, item, file)
    }};
}

on_both!(a_record_changed_after_it_was_seen_stays, |pool| {
    let (w, item, file) = each_write!(pool, |sql, delete| {
        sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .execute(pool)
            .await
            .unwrap();
        delete.await.unwrap()
    });

    // Seen again as they are now, they go.
    let touch = ImportTouchRepo::<Db>::new(pool);
    for target in [
        ImportTarget::Media(file),
        ImportTarget::Item(item),
        ImportTarget::ItemSet(w.sets[0]),
        ImportTarget::ResourceTemplate(w.template),
        ImportTarget::Property(w.subject),
    ] {
        let seen = touch.seen(target).await.unwrap();
        let done = touch.delete_as_seen(target, &seen, &EDIT).await.unwrap();
        assert_eq!(done, Deletion::Deleted, "{target:?}");
        assert_eq!(touch.presence(target).await.unwrap(), Presence::Gone);
    }
    let history = ItemHistoryRepo::<Db>::new(pool)
        .list(w.other)
        .await
        .unwrap();
    let left = |change: &FieldChange| matches!(change, FieldChange::ItemSets { after, .. } if after.is_empty());
    assert!(history[0].changes.iter().any(left), "{history:?}");
});

on_both!(a_delete_waits_for_a_write_that_is_not_ended, |pool| {
    each_write!(pool, |sql, delete| {
        let mut other = pool.begin_with(Db::begin_write()).await.unwrap();
        sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .execute(&mut *other)
            .await
            .unwrap();
        let delete = tokio::spawn(delete);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!delete.is_finished(), "{sql}");
        other.commit().await.unwrap();
        delete.await.unwrap().unwrap()
    });
});

on_both!(an_unchanged_record_goes_with_all_its_rows, |pool| {
    let w = world!(pool);
    let item = ItemRepo::<Db>::new(pool)
        .create(&NewItem::default())
        .await
        .unwrap();
    let text = ValueTree {
        content: ValueContent::literal(w.title, "mine"),
        annotation: None,
    };
    let files = [file_in!(pool, item.id()), file_in!(pool, item.id())];
    let theirs = file_in!(pool, w.other);
    for (id, kind) in [
        (item.resource.id, "items"),
        (files[0].as_resource(), "media"),
        (files[1].as_resource(), "media"),
    ] {
        ValueRepo::<Db>::new(pool)
            .replace_all(id, std::slice::from_ref(&text))
            .await
            .unwrap();
        sqlx::query("INSERT INTO fulltext_search (id, resource, is_public, title, text) VALUES (?, ?, 1, 'a', 'a')")
            .bind(i64::try_from(id.0).unwrap())
            .bind(kind)
            .execute(pool)
            .await
            .unwrap();
    }
    let touch = ImportTouchRepo::<Db>::new(pool);
    let target = ImportTarget::Item(item.id());
    let seen = touch.seen(target).await.unwrap();

    let first = touch.delete_as_seen(target, &seen, &EDIT).await.unwrap();
    let second = touch.delete_as_seen(target, &seen, &EDIT).await.unwrap();

    assert_eq!((first, second), (Deletion::Deleted, Deletion::Gone));
    for file in files {
        let left = touch.presence(ImportTarget::Media(file)).await.unwrap();
        assert_eq!(left, Presence::Gone);
    }
    let other = touch.presence(ImportTarget::Media(theirs)).await.unwrap();
    assert_ne!(other, Presence::Gone, "a file of another item stays");
    for sql in [
        "SELECT COUNT(*) FROM value WHERE value = 'mine'",
        "SELECT COUNT(*) FROM fulltext_search",
    ] {
        let left: i64 = sqlx::query_scalar(sql).fetch_one(pool).await.unwrap();
        assert_eq!(left, 0, "{sql}");
    }
});
