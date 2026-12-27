//! What a merge of spellings leaves beside the values, on both engines: the search rows an index
//! rebuild would write and the history a save would record, also when two writes meet.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;
use crate::import_writes_db;

use import_db::on_both;
use import_writes_db::{World, link, literal, world};
use omeka_db::ids::{ItemId, ItemSetId, MediaId};
use omeka_db::repos::{
    FulltextRepo, ImportWrites, ItemHistoryRepo, MediaVisibility, ValueRepo, ValueRewriteRepo,
};
use omeka_db::rows::{
    AnnotationTree, FieldChange, FulltextSearchRow, HistorySource, HistoryStamp, ImageValue,
    ImportAction, ImportFields, ImportResource, ItemSlots, MergeWrite, NewImportItem,
    NewImportItemSet, NewImportMedia, NewResource, TextValueRow, ValueContent, ValueTree,
    resource_type,
};
use serde_json::json;

const EDIT: HistoryStamp = HistoryStamp {
    user: None,
    source: HistorySource::Edit,
};

fn file(w: &World, item: ItemId, position: i64, tag: &str) -> NewImportMedia {
    NewImportMedia {
        item,
        fields: w.fields(vec![literal(w.subject, tag, None)]),
        file: None,
        ingester: "html".to_string(),
        renderer: "html".to_string(),
        data: Some(json!({ "html": format!("<p>page {position}</p>") })),
        source: None,
        position,
    }
}

/// The merge an api call plans: every value spelled `from` becomes `to`, and one that would then
/// repeat another value of its record goes.
fn plan(w: &World, rows: &[TextValueRow], from: &str, to: &str) -> MergeWrite {
    let spelled =
        |text: &str| -> Vec<&TextValueRow> { rows.iter().filter(|row| row.text == text).collect() };
    let kept = spelled(to);
    let (delete, rewrite): (Vec<_>, Vec<_>) = spelled(from)
        .into_iter()
        .partition(|row| kept.iter().any(|kept| kept.resource_id == row.resource_id));
    let mut resources: Vec<_> = spelled(from)
        .into_iter()
        .map(|row| match row.resource_type.as_str() {
            resource_type::ITEM => ImportResource::Item(ItemId(row.resource_id.0)),
            resource_type::MEDIA => ImportResource::Media(MediaId(row.resource_id.0)),
            _ => ImportResource::ItemSet(ItemSetId(row.resource_id.0)),
        })
        .collect();
    resources.dedup();
    MergeWrite {
        rewrite: rewrite.iter().map(|row| row.id).collect(),
        to: to.to_string(),
        of_type: "literal".to_string(),
        delete: delete.iter().map(|row| row.id).collect(),
        list_terms: None,
        terms_read: None,
        list_states: None,
        resources,
        default_title_property: Some(w.title),
    }
}

macro_rules! planned {
    ($pool:expr, $w:expr, $from:expr, $to:expr) => {{
        let rows = ValueRewriteRepo::<Db>::new($pool)
            .text_values("literal", Some($w.subject), MediaVisibility::All)
            .await
            .unwrap();
        plan(&$w, &rows, $from, $to)
    }};
}

/// `count` items tagged `tag`, each with two files that carry the tag too.
macro_rules! tagged {
    ($pool:expr, $w:expr, $count:expr, $tag:expr) => {{
        let mut tx = $pool.begin().await.unwrap();
        let mut writes = ImportWrites::<Db>::new(&mut tx);
        let mut items = Vec::new();
        for index in 0..$count {
            let new = NewImportItem {
                fields: $w.fields(vec![
                    literal($w.title, &format!("Letter {index}"), None),
                    literal($w.subject, $tag, None),
                ]),
                item_sets: Vec::new(),
                sites: Vec::new(),
            };
            let item = writes.create_item(&new).await.unwrap();
            for position in 1..=2 {
                let media = file(&$w, item, position, $tag);
                writes.create_media(&media).await.unwrap();
            }
            writes.index_item(item).await.unwrap();
            items.push(item);
        }
        tx.commit().await.unwrap();
        items
    }};
}

/// Assert that writing every row again changes none.
macro_rules! assert_rebuild_agrees {
    ($pool:expr) => {{
        let index = FulltextRepo::<Db>::new($pool);
        let written = index.list().await.unwrap();
        for row in &written {
            let target = match row.resource.as_str() {
                "items" => ImportResource::Item(ItemId(row.id.0)),
                "media" => ImportResource::Media(MediaId(row.id.0)),
                _ => ImportResource::ItemSet(ItemSetId(row.id.0)),
            };
            index.index(target).await.unwrap();
        }
        assert_eq!(written, index.list().await.unwrap());
        written
    }};
}

on_both!(a_merge_leaves_the_rows_a_rebuild_writes, |pool| {
    let w = world!(pool);
    let items = tagged!(pool, w, 3, "Co. Cork");
    let mut tx = pool.begin().await.unwrap();
    let mut writes = ImportWrites::<Db>::new(&mut tx);
    let item = |values: Vec<ValueContent>| NewImportItem {
        fields: w.fields(values),
        item_sets: Vec::new(),
        sites: Vec::new(),
    };
    // Only its file carries the word.
    let holder = writes
        .create_item(&item(vec![
            literal(w.title, "Album", None),
            link(w.relation, items[0]),
        ]))
        .await
        .unwrap();
    writes
        .create_media(&file(&w, holder, 1, "Co. Cork"))
        .await
        .unwrap();
    writes.index_item(holder).await.unwrap();
    writes
        .create_item_set(&NewImportItemSet {
            fields: w.fields(vec![literal(w.subject, "Co. Cork", None)]),
            is_open: true,
            sites: Vec::new(),
        })
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let merge = planned!(pool, w, "Co. Cork", "Cork");
    assert_eq!(merge.resources.len(), 11);
    ValueRewriteRepo::<Db>::new(pool)
        .merge(&merge, &EDIT)
        .await
        .unwrap();

    let written = assert_rebuild_agrees!(pool);
    let text = |id: u64| {
        let row = written
            .iter()
            .find(|row| row.resource == "items" && row.id.0 == id);
        row.unwrap().text.clone().unwrap()
    };
    assert_eq!(text(holder.0), "Album\nLetter 0\nCork\npage 1");
    assert!(
        written
            .iter()
            .all(|row| !row.text.as_deref().unwrap().contains("Co. Cork"))
    );
});

// Enough values that they are read in more than one statement.
on_both!(a_large_merge_reads_a_file_once_for_its_item, |pool| {
    let w = world!(pool);
    let mut tx = pool.begin().await.unwrap();
    let mut writes = ImportWrites::<Db>::new(&mut tx);
    for _ in 0..100 {
        let new = NewImportItem {
            fields: w.fields(vec![literal(w.subject, "Co. Cork", None)]),
            item_sets: Vec::new(),
            sites: Vec::new(),
        };
        let item = writes.create_item(&new).await.unwrap();
        for position in 1..=5 {
            let tag = if position == 1 { "Co. Cork" } else { "Boats" };
            let media = file(&w, item, position, tag);
            writes.create_media(&media).await.unwrap();
        }
        writes.index_item(item).await.unwrap();
    }
    tx.commit().await.unwrap();
    let merge = planned!(pool, w, "Co. Cork", "Cork");
    assert_eq!(merge.resources.len(), 200);
    ValueRewriteRepo::<Db>::new(pool)
        .merge(&merge, &EDIT)
        .await
        .unwrap();
    assert_rebuild_agrees!(pool);
});

on_both!(
    a_merge_records_the_changed_property_in_order_with_its_annotation,
    |pool| {
        let w = world!(pool);
        let items = tagged!(pool, w, 1, "Co. Cork");
        let tagged = |tag: &str, note: Option<&str>| ValueTree {
            content: literal(w.subject, tag, None),
            annotation: note.map(|note| AnnotationTree {
                resource: NewResource::default(),
                values: vec![ValueTree {
                    content: literal(w.description, note, None),
                    annotation: None,
                }],
            }),
        };
        let values = [
            tagged("Co. Cork", None),
            tagged("Boats", Some("Probably")),
            tagged("Cork", None),
        ];
        ValueRepo::<Db>::new(pool)
            .replace_all(items[0].as_resource(), &values)
            .await
            .unwrap();
        let merge = planned!(pool, w, "Boats", "Ships");
        let repo = ValueRewriteRepo::<Db>::new(pool);
        repo.merge(&merge, &EDIT).await.unwrap();
        // Co. Cork repeats Cork, so it goes.
        let merge = planned!(pool, w, "Co. Cork", "Cork");
        assert_eq!(merge.delete.len(), 1);
        repo.merge(&merge, &EDIT).await.unwrap();

        let entries = ItemHistoryRepo::<Db>::new(pool)
            .list(items[0])
            .await
            .unwrap();
        let shown: Vec<_> = entries
            .iter()
            .map(|entry| match &entry.changes[..] {
                [
                    FieldChange::Values {
                        property,
                        before,
                        after,
                    },
                ] => {
                    assert_eq!(*property, w.subject);
                    [before, after].map(|list| {
                        let text = |value: &ImageValue| value.content.value.clone().unwrap();
                        let shown = |value: &ImageValue| {
                            let notes = value.note_values().iter().map(text);
                            let words: Vec<_> = [text(value)].into_iter().chain(notes).collect();
                            words.join(": ")
                        };
                        list.iter().map(shown).collect::<Vec<_>>()
                    })
                }
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            shown,
            [
                [
                    vec!["Co. Cork", "Ships: Probably", "Cork"],
                    vec!["Ships: Probably", "Cork"]
                ],
                [
                    vec!["Co. Cork", "Boats: Probably", "Cork"],
                    vec!["Co. Cork", "Ships: Probably", "Cork"]
                ],
            ]
        );
    }
);

on_both!(two_merges_at_once_leave_the_rows_a_rebuild_writes, |pool| {
    let w = world!(pool);
    tagged!(pool, w, 40, "Co. Cork");
    let repo = ValueRewriteRepo::<Db>::new(pool);
    let mut word = "Co. Cork".to_string();
    for round in 0..4 {
        // Both planned from the same read, so the later one writes over the earlier.
        let one = planned!(pool, w, &word, &format!("Cork {round}"));
        let two = planned!(pool, w, &word, &format!("Corcaigh {round}"));
        assert_eq!(one.rewrite.len(), 120);
        let (first, second) = tokio::join!(repo.merge(&one, &EDIT), repo.merge(&two, &EDIT));
        first.unwrap();
        second.unwrap();
        let written = assert_rebuild_agrees!(pool);
        let last = |text: &str| {
            let whole = |row: &FulltextSearchRow| row.text.as_deref().unwrap().contains(text);
            written.iter().all(whole)
        };
        word = [one.to, two.to].into_iter().find(|to| last(to)).unwrap();
    }
});

on_both!(
    a_merge_beside_saves_of_its_items_goes_through_and_loses_neither,
    |pool| {
        let w = world!(pool);
        let items = tagged!(pool, w, 40, "Co. Cork");
        let merge = planned!(pool, w, "Co. Cork", "Cork");
        let repo = ValueRewriteRepo::<Db>::new(pool);
        let saves = async {
            for (index, item) in items.iter().enumerate() {
                // The link makes the save touch a second record of the merge.
                let linked = items[(index * 7 + 3) % items.len()];
                let fields = ImportFields {
                    values: vec![
                        link(w.relation, linked),
                        literal(w.description, "Saved", None),
                    ],
                    mapped_terms: vec![w.relation, w.description],
                    ..ImportFields::default()
                };
                // MySQL may end the save and not the merge when each waits for the other.
                let mut attempt = 0;
                loop {
                    attempt += 1;
                    let begin = <Db as omeka_db::Backend>::begin_write();
                    let mut tx = pool.begin_with(begin).await.unwrap();
                    let saved = ImportWrites::<Db>::new(&mut tx)
                        .apply_item(*item, ImportAction::Append, &fields, &ItemSlots::default())
                        .await;
                    match saved {
                        Ok(_) => break tx.commit().await.unwrap(),
                        Err(error) => assert!(attempt < 5, "{error}"),
                    }
                }
            }
        };
        let (merged, ()) = tokio::join!(repo.merge(&merge, &EDIT), saves);
        merged.unwrap();
        let written = assert_rebuild_agrees!(pool);
        for row in written.iter().filter(|row| row.resource == "items") {
            let text = row.text.as_deref().unwrap();
            assert!(
                text.contains("Cork") && !text.contains("Co. Cork"),
                "{text}"
            );
            assert!(text.contains("Saved"), "{text}");
        }
    }
);

/// A plain read on MySQL and MariaDB answers as of the first one in the transaction. A save that
/// ends while the merge waits for another record must still be in the row the merge writes.
#[cfg(feature = "mysql")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_save_that_ends_while_a_merge_waits_stays_in_its_search_row() {
    type Db = sqlx::MySql;
    let Some(db) = common::mysql().await else {
        return;
    };
    let pool = &db.pool;
    let w = world!(pool);
    let items = tagged!(pool, w, 3, "Co. Cork");
    let merge = planned!(pool, w, "Co. Cork", "Cork");

    let mut holder = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM resource WHERE id = ? FOR UPDATE")
        .bind(items[1].0)
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    let merging = tokio::spawn({
        let pool = pool.clone();
        async move {
            ValueRewriteRepo::<Db>::new(&pool)
                .merge(&merge, &EDIT)
                .await
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!merging.is_finished(), "the merge did not wait");
    let last = items[2].as_resource();
    let note = literal(w.description, "Added meanwhile", None).on(last);
    ValueRepo::<Db>::new(pool).create(&note).await.unwrap();
    FulltextRepo::<Db>::new(pool)
        .index(ImportResource::Item(items[2]))
        .await
        .unwrap();
    holder.rollback().await.unwrap();
    merging.await.unwrap().unwrap();

    let written = assert_rebuild_agrees!(pool);
    let row = written
        .iter()
        .find(|row| row.resource == "items" && row.id == last);
    assert!(
        row.unwrap()
            .text
            .as_deref()
            .unwrap()
            .contains("Added meanwhile")
    );
    db.cleanup().await;
}
