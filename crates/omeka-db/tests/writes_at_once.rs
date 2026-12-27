//! Creates and saves that several people make at the same moment, on both engines: each is stored
//! whole and none is refused. The MySQL half also runs on MariaDB.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;
use crate::import_writes_db;

use std::sync::Arc;

use import_db::on_both;
use import_writes_db::world;
use omeka_db::ids::{ItemId, PropertyId, ResourceId};
use omeka_db::repos::{
    ItemRepo, ItemSave, ItemSetRepo, ItemWrite, MediaRepo, Membership, PageVersionRepo,
    SiteBlockAttachmentRepo, ValueRepo,
};
use omeka_db::rows::{
    AnnotationTree, AsRead, BlockChange, HistorySource, HistoryStamp, ImageValue, ItemRow, NewItem,
    NewItemSet, NewMedia, NewPageAttachment, NewPageBlock, NewResource, NewSitePage, PageCreate,
    PageImage, PageSave, PageSaveOutcome, ValueContent, ValueTree,
};
use tokio::sync::Barrier;

const PEOPLE: usize = 4;
const ROUNDS: usize = 15;
const EDIT: HistoryStamp = HistoryStamp {
    user: None,
    source: HistorySource::Edit,
};

fn plain(property: PropertyId, text: &str) -> ValueTree {
    ValueTree {
        content: ValueContent::literal(property, text),
        annotation: None,
    }
}

fn noted(property: PropertyId, text: &str) -> ValueTree {
    ValueTree {
        annotation: Some(AnnotationTree {
            resource: NewResource::default(),
            values: vec![plain(property, &format!("note on {text}"))],
        }),
        ..plain(property, text)
    }
}

fn save<'a>(write: ItemWrite<'a>, values: &'a [ValueTree]) -> ItemSave<'a> {
    ItemSave {
        write,
        values: Some(values),
        item_sets: Membership::default(),
        sites: Membership::default(),
        stamp: EDIT,
        replaces: None,
    }
}

fn as_read(row: ItemRow) -> AsRead<ItemRow> {
    AsRead { row, values: None }
}

/// Run `$body` for `$person` in `0..PEOPLE`, each on its own task with its own `$given`, and all from
/// the same moment. Answers what each one answered, in order.
macro_rules! at_once {
    ($pool:expr, $given:expr, |$db:ident, $person:ident, $own:ident| $body:expr) => {{
        let start = Arc::new(Barrier::new(PEOPLE));
        let mut tasks = Vec::new();
        for $person in 0..PEOPLE {
            let ($db, start, $own) = ($pool.clone(), Arc::clone(&start), $given);
            tasks.push(tokio::spawn(async move {
                start.wait().await;
                $body
            }));
        }
        let mut done = Vec::new();
        for task in tasks {
            done.push(task.await.unwrap());
        }
        done
    }};
}

/// The texts of a resource in stored order.
macro_rules! texts {
    ($pool:expr, $id:expr) => {
        ValueRepo::<Db>::new($pool)
            .list_for_resource($id)
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.value.unwrap())
            .collect::<Vec<_>>()
    };
}

on_both!(
    items_made_at_the_same_moment_all_hold_their_values,
    |pool| {
        let w = world!(pool);
        let title = w.title;
        for round in 0..ROUNDS {
            let made = at_once!(pool, NewItem::default(), |db, person, new| {
                let values = [plain(title, &format!("{round} {person}"))];
                ItemRepo::<Db>::new(&db)
                    .save(&save(
                        ItemWrite::Create {
                            new: &new,
                            media: &[],
                            pools: &[],
                            key: None,
                        },
                        &values,
                    ))
                    .await
            });
            for (person, row) in made.into_iter().enumerate() {
                let row = row.unwrap().unwrap();
                assert_eq!(texts!(pool, row.resource.id), [format!("{round} {person}")]);
            }
        }
    }
);

on_both!(sets_made_at_the_same_moment_all_hold_their_values, |pool| {
    let w = world!(pool);
    let title = w.title;
    for round in 0..ROUNDS {
        let made = at_once!(pool, NewItemSet::default(), |db, person, new| {
            let values = [plain(title, &format!("{round} {person}"))];
            let set = ItemSetRepo::<Db>::new(&db)
                .create_whole(&new, &values, None)
                .await?;
            Ok::<ResourceId, omeka_db::DbError>(set.resource.id)
        });
        for (person, id) in made.into_iter().enumerate() {
            assert_eq!(texts!(pool, id.unwrap()), [format!("{round} {person}")]);
        }
    }
});

on_both!(a_create_whose_value_is_refused_stores_nothing, |pool| {
    let w = world!(pool);
    let item = ItemRepo::<Db>::new(pool).create(&NewItem::default()).await;
    let media = NewMedia {
        item_id: item.unwrap().id(),
        ingester: "html".to_string(),
        renderer: "html".to_string(),
        ..NewMedia::default()
    };
    let count = async || {
        sqlx::query_scalar::<Db, i64>("SELECT COUNT(*) FROM resource")
            .fetch_one(pool)
            .await
            .unwrap()
    };
    let before = count().await;
    let gone = PropertyId(999_999);
    let values = [noted(w.title, "kept"), plain(gone, "refused")];
    let sets = ItemSetRepo::<Db>::new(pool);
    let refused = sets
        .create_whole(&NewItemSet::default(), &values, None)
        .await;
    assert!(refused.unwrap_err().stored_nothing());
    let refused = MediaRepo::<Db>::new(pool)
        .create_whole(&media, &values, None)
        .await;
    assert!(refused.unwrap_err().stored_nothing());
    assert_eq!(count().await, before);
});

on_both!(
    values_with_notes_are_saved_on_several_items_at_once,
    |pool| {
        let w = world!(pool);
        let title = w.title;
        let mut items = Vec::new();
        for _ in 0..PEOPLE {
            items.push(
                ItemRepo::<Db>::new(pool)
                    .create(&NewItem::default())
                    .await
                    .unwrap(),
            );
        }
        for round in 0..ROUNDS {
            let done = at_once!(pool, items[person].clone(), |db, person, row| {
                let values = [noted(title, &format!("{round} {person}"))];
                let items = ItemRepo::<Db>::new(&db);
                let read = as_read(items.get(row.id()).await?.unwrap());
                let (read, row) = (&read, &row);
                items
                    .save(&save(ItemWrite::Update { read, row }, &values))
                    .await
            });
            for (person, row) in done.into_iter().enumerate() {
                let row = row.unwrap().unwrap();
                assert_eq!(texts!(pool, row.resource.id), [format!("{round} {person}")]);
            }
        }
        let notes: i64 = sqlx::query_scalar::<Db, i64>("SELECT COUNT(*) FROM value_annotation")
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(notes, PEOPLE as i64, "each save took the old note with it");
    }
);

on_both!(
    one_item_saved_by_several_people_keeps_one_whole_set,
    |pool| {
        let w = world!(pool);
        let title = w.title;
        let item = ItemRepo::<Db>::new(pool)
            .create(&NewItem::default())
            .await
            .unwrap();
        for _ in 0..3 {
            let done = at_once!(pool, item.resource.id, |db, person, id| {
                // More values than one delete statement names.
                let mut values = vec![noted(title, &format!("{person}"))];
                values.extend((0..600 + person).map(|_| plain(title, &format!("{person}"))));
                ValueRepo::<Db>::new(&db).replace_all(id, &values).await
            });
            done.into_iter().for_each(Result::unwrap);
            let stored = texts!(pool, item.resource.id);
            let person: usize = stored[0].parse().unwrap();
            assert_eq!(stored, vec![person.to_string(); 601 + person]);
        }
        ValueRepo::<Db>::new(pool)
            .replace_all(item.resource.id, &[])
            .await
            .unwrap();
        let left: i64 = sqlx::query_scalar::<Db, i64>(
            "SELECT (SELECT COUNT(*) FROM value) + (SELECT COUNT(*) FROM value_annotation)",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(left, 0);
    }
);

fn no_snapshot(_: &PageImage) -> Result<serde_json::Value, omeka_db::DbError> {
    Ok(serde_json::json!({}))
}

/// Blocks that show all of `items`, from first to last or, for every second person, the other way.
fn blocks_of(items: &[ItemId], person: usize) -> Vec<NewPageBlock> {
    let mut items = items.to_vec();
    if person % 2 == 1 {
        items.reverse();
    }
    let block = |half: &[ItemId]| NewPageBlock {
        layout: "media".to_string(),
        data: serde_json::json!({}),
        layout_data: None,
        attachments: half
            .iter()
            .map(|item| NewPageAttachment {
                item_id: Some(*item),
                media_id: None,
                caption: String::new(),
            })
            .collect(),
    };
    items.chunks(4).map(block).collect()
}

/// The items a page shows, in order.
macro_rules! shown {
    ($pool:expr, $page:expr) => {{
        let rows = SiteBlockAttachmentRepo::<Db>::new($pool)
            .list_for_pages(&[$page])
            .await
            .unwrap();
        rows.iter()
            .map(|row| row.item_id.unwrap())
            .collect::<Vec<_>>()
    }};
}

on_both!(
    pages_that_show_the_same_items_are_made_and_saved_at_once,
    |pool| {
        let w = world!(pool);
        let site_id = w.sites[0];
        let mut items = Vec::new();
        for _ in 0..8 {
            let item = ItemRepo::<Db>::new(pool).create(&NewItem::default()).await;
            items.push(item.unwrap().id());
        }
        for round in 0..ROUNDS {
            let made = at_once!(pool, blocks_of(&items, person), |db, person, blocks| {
                let page = NewSitePage {
                    site_id,
                    slug: format!("{round}-{person}"),
                    ..NewSitePage::default()
                };
                let create = PageCreate {
                    page: &page,
                    blocks: &blocks,
                    user: None,
                };
                PageVersionRepo::<Db>::new(&db)
                    .create(&create, &no_snapshot)
                    .await
            });
            let made: Vec<_> = made.into_iter().map(Result::unwrap).collect();
            // Each page now shows the items the other way.
            let done = at_once!(
                pool,
                (made[person].clone(), blocks_of(&items, person + 1)),
                |db, person, own| {
                    let save = PageSave {
                        read: None,
                        page: &own.0,
                        blocks: BlockChange::Replace(&own.1),
                        user: None,
                        expected_modified: own.0.modified,
                        replaces: None,
                    };
                    PageVersionRepo::<Db>::new(&db)
                        .save(&save, &no_snapshot)
                        .await
                }
            );
            for (person, saved) in done.into_iter().enumerate() {
                let saved = saved.unwrap();
                assert!(
                    matches!(saved, PageSaveOutcome::Saved { version: 2, .. }),
                    "{saved:?}"
                );
                let mut wanted = items.clone();
                if person % 2 == 0 {
                    wanted.reverse();
                }
                assert_eq!(shown!(pool, made[person].id), wanted);
            }
        }
    }
);

on_both!(records_that_name_each_other_are_saved_at_once, |pool| {
    let w = world!(pool);
    let title = w.title;
    let mut items = Vec::new();
    for _ in 0..PEOPLE {
        items.push(
            ItemRepo::<Db>::new(pool)
                .create(&NewItem::default())
                .await
                .unwrap(),
        );
    }
    for _ in 0..ROUNDS {
        let done = at_once!(
            pool,
            (
                items[person].clone(),
                items[(person + 1) % PEOPLE].resource.id
            ),
            |db, person, own| {
                let (row, next) = own;
                let mut link = plain(title, "");
                link.content.r#type = "resource:item".to_string();
                link.content.value = None;
                link.content.value_resource_id = Some(next);
                let items = ItemRepo::<Db>::new(&db);
                let read = as_read(items.get(row.id()).await?.unwrap());
                let (read, row) = (&read, &row);
                items
                    .save(&save(ItemWrite::Update { read, row }, &[link]))
                    .await
            }
        );
        for (person, row) in done.into_iter().enumerate() {
            let row = row.unwrap().unwrap();
            let links = ValueRepo::<Db>::new(pool)
                .list_for_resource(row.resource.id)
                .await
                .unwrap();
            assert_eq!(links.len(), 1);
            assert_eq!(
                links[0].value_resource_id,
                Some(items[(person + 1) % PEOPLE].resource.id)
            );
        }
    }
});

on_both!(
    a_save_over_an_older_state_is_refused_and_stores_nothing,
    |pool| {
        let w = world!(pool);
        let title = w.title;
        let items = ItemRepo::<Db>::new(pool);
        let values = [noted(title, "first")];
        let new = NewItem::default();
        let row = items
            .save(&save(
                ItemWrite::Create {
                    new: &new,
                    media: &[],
                    pools: &[],
                    key: None,
                },
                &values,
            ))
            .await
            .unwrap()
            .unwrap();
        // The value reads the same and its note does not.
        let other = AsRead {
            row: items.get(row.id()).await.unwrap().unwrap(),
            values: Some(vec![ImageValue {
                content: ValueContent::literal(title, "first"),
                note: None,
            }]),
        };
        let mut moved = as_read(other.row.clone());
        moved.row.resource.is_public = !moved.row.resource.is_public;
        for read in [&other, &moved] {
            let write = ItemWrite::Update { read, row: &row };
            let refused = items.save(&save(write, &[plain(title, "mine")])).await;
            assert!(refused.unwrap_err().is_conflict());
            assert_eq!(texts!(pool, row.resource.id), ["first"]);
        }
    }
);
