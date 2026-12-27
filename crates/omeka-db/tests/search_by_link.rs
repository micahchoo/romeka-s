//! A search finds a record by the title of a record it links to, as that title is now and only for
//! a caller who may open the linked record. No index row holds the title: the search reads it from
//! the linked record. On both engines.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;
use crate::import_writes_db;

use std::collections::BTreeSet;

use import_db::on_both;
use import_writes_db::{link, literal, world};
use omeka_db::ids::{ItemId, MediaId};
use omeka_db::repos::{
    BulkRepo, FulltextRepo, ImportWrites, ItemRepo, MediaVisibility, Trashed, Untrashed, ValueRepo,
};
use omeka_db::rows::{
    AnnotationTree, BulkKind, BulkPhase, HistorySource, HistoryStamp, ImportResource, NewBulk,
    NewImportItem, NewImportItemSet, NewImportMedia, NewResource, TrashKind, ValueContent,
    ValueTree,
};
use serde_json::json;

const VISITOR: MediaVisibility = MediaVisibility::Actor(None);

on_both!(
    a_search_reads_the_title_of_a_linked_record_as_it_is_now,
    |pool| {
        let w = world!(pool);
        let fields = |is_public: bool, values: Vec<ValueContent>| {
            let mut fields = w.fields(values);
            fields.is_public = is_public;
            fields
        };
        let item = |is_public: bool, values: Vec<ValueContent>| NewImportItem {
            fields: fields(is_public, values),
            item_sets: Vec::new(),
            sites: Vec::new(),
        };
        let hidden = |value: ValueContent| ValueContent {
            is_public: false,
            ..value
        };
        let mut tx = pool.begin().await.unwrap();
        let mut writes = ImportWrites::<Db>::new(&mut tx);
        let named = vec![
            literal(w.title, "Zebrafish record", None),
            literal(w.description, "Aquarium notes", None),
        ];
        let target = writes.create_item(&item(true, named)).await.unwrap();
        let to = || link(w.relation, target);
        let named = |text: &str| literal(w.title, text, None);
        // A link on the record itself, on its file, and on the note of a value.
        let letter = writes
            .create_item(&item(true, vec![named("Letter"), to(), to()]))
            .await
            .unwrap();
        let album = writes
            .create_item(&item(true, vec![named("Album")]))
            .await
            .unwrap();
        let file = |is_public: bool, position: i64| NewImportMedia {
            item: album,
            fields: fields(is_public, vec![to()]),
            file: None,
            ingester: "html".to_string(),
            renderer: "html".to_string(),
            data: None,
            source: None,
            position,
        };
        let page: MediaId = writes.create_media(&file(true, 1)).await.unwrap();
        let set = writes
            .create_item_set(&NewImportItemSet {
                fields: fields(true, vec![to()]),
                is_open: true,
                sites: Vec::new(),
            })
            .await
            .unwrap();
        // A private link, and a private file with one, are nobody's words, as in the index.
        let closed = writes
            .create_item(&item(true, vec![hidden(to())]))
            .await
            .unwrap();
        let folder = writes.create_item(&item(true, vec![])).await.unwrap();
        let kept: MediaId = writes
            .create_media(&NewImportMedia {
                item: folder,
                ..file(false, 1)
            })
            .await
            .unwrap();
        let noted = writes
            .create_item(&item(true, vec![named("Noted")]))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let note = AnnotationTree {
            resource: NewResource {
                is_public: true,
                ..NewResource::default()
            },
            values: vec![ValueTree {
                content: to(),
                annotation: None,
            }],
        };
        let value = ValueTree {
            content: named("Noted"),
            annotation: Some(note),
        };
        ValueRepo::<Db>::new(pool)
            .replace_all(noted.as_resource(), &[value])
            .await
            .unwrap();

        let index = FulltextRepo::<Db>::new(pool);
        index.index(ImportResource::Item(noted)).await.unwrap();
        for row in index.list().await.unwrap() {
            let own = row.id == target.as_resource();
            assert_eq!(row.text.unwrap().contains("Zebrafish"), own, "{:?}", row.id);
        }
        let find = async |kind: &str, word: &str, visibility| -> BTreeSet<u64> {
            let hits = index.search(kind, word, visibility).await.unwrap();
            assert!(hits.iter().all(|hit| hit.score > 0.0), "{hits:?}");
            assert!(hits.is_sorted_by(|a, b| a.score >= b.score), "{hits:?}");
            hits.into_iter().map(|hit| hit.id.0).collect()
        };
        let set_of = |ids: &[ItemId]| -> BTreeSet<u64> { ids.iter().map(|id| id.0).collect() };
        let all = set_of(&[target, letter, album, noted]);
        assert_eq!(find("items", "zebrafish", VISITOR).await, all);
        assert_eq!(
            find("media", "zebrafish", VISITOR).await,
            [page.0, kept.0].into_iter().collect(),
            "the list that asks tests the hits themselves"
        );
        assert_eq!(
            find("item_sets", "zebrafish", VISITOR).await,
            [set.0].into_iter().collect()
        );
        // Any word counts, and only a word of the title does.
        assert_eq!(
            find("items", "letter zebrafish", VISITOR).await,
            all.clone()
        );
        assert_eq!(find("items", "aquarium", VISITOR).await, set_of(&[target]));
        assert!(!all.contains(&closed.0) && !all.contains(&folder.0));

        // Private: its owner and `view-all` alone. They also open the private file of `folder`.
        let items = ItemRepo::<Db>::new(pool);
        let mut row = items.get(target).await.unwrap().unwrap();
        row.resource.is_public = false;
        items.update(&row).await.unwrap();
        let [owner, other] = w.users.map(|user| MediaVisibility::Actor(Some(user)));
        let private = set_of(&[target]);
        for (visibility, links) in [
            (VISITOR, false),
            (other, false),
            (owner, true),
            (MediaVisibility::All, true),
        ] {
            let found = find("items", "zebrafish", visibility).await;
            let links = if links {
                set_of(&[letter, album, noted, folder])
            } else {
                BTreeSet::new()
            };
            // The list that asks tests the hits themselves.
            assert_eq!(&found - &private, links, "{visibility:?}");
        }
        row.resource.is_public = true;
        items.update(&row).await.unwrap();

        // Renamed, by a save of the linked record alone.
        row.resource.title = Some("Dogfish record".to_string());
        items.update(&row).await.unwrap();
        let value = ValueTree {
            content: named("Dogfish record"),
            annotation: None,
        };
        ValueRepo::<Db>::new(pool)
            .replace_all(target.as_resource(), &[value])
            .await
            .unwrap();
        index.index(ImportResource::Item(target)).await.unwrap();
        assert!(find("items", "zebrafish", VISITOR).await.is_empty());
        assert_eq!(find("items", "dogfish", VISITOR).await, all);

        // To the trash, back, and gone.
        let bulk = BulkRepo::<Db>::new(pool);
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
        let gone = bulk.trash_target(run, TrashKind::Item, target, &stamp, |_| None);
        assert!(matches!(gone.await.unwrap(), Trashed::Trashed(_)));
        assert!(
            find("items", "dogfish", MediaVisibility::All)
                .await
                .is_empty()
        );
        sqlx::query("UPDATE romeka_bulk SET status = 'done' WHERE status = 'running'")
            .execute(pool)
            .await
            .unwrap();
        assert!(bulk.start(run, BulkPhase::Undo).await.unwrap());
        let sites = BTreeSet::new();
        let back = bulk.untrash_target(run, target, &sites, &stamp);
        assert!(matches!(back.await.unwrap(), Untrashed::Restored { .. }));
        assert_eq!(find("items", "dogfish", VISITOR).await, all);
        assert!(items.delete(target).await.unwrap());
        index.delete(target.as_resource(), "items").await.unwrap();
        assert!(
            find("items", "dogfish", MediaVisibility::All)
                .await
                .is_empty()
        );
    }
);
