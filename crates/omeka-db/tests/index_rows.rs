//! The one builder of a `fulltext_search` row, on both engines: what it takes from a record, its
//! links and its media, and that an import's transaction and the pool write the same row.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;
use crate::import_writes_db;

use import_db::on_both;
use import_writes_db::{link, literal, world};
use omeka_db::ids::{MediaId, ResourceId};
use omeka_db::repos::{
    FulltextRepo, ImportWrites, ItemRepo, MediaVisibility, PropertyRepo, RelationRepo, TemplateRepo,
};
use omeka_db::rows::{
    FulltextSearchRow, ImportResource, NewImportItem, NewImportItemSet, NewImportMedia,
    ValueContent,
};
use serde_json::json;

fn hidden(value: ValueContent) -> ValueContent {
    ValueContent {
        is_public: false,
        ..value
    }
}

on_both!(
    an_index_row_holds_what_everyone_who_may_open_the_record_may_read,
    |pool| {
        let w = world!(pool);
        let fields = |is_public: bool, values: Vec<ValueContent>| {
            let mut fields = w.fields(values);
            fields.is_public = is_public;
            fields
        };
        let mut tx = pool.begin().await.unwrap();
        let mut writes = ImportWrites::<Db>::new(&mut tx);
        let mut items = Vec::new();
        // The letter template titles a record by `dcterms:alternative`.
        for (is_public, template, values) in [
            (false, None, vec![literal(w.title, "Secret", None)]),
            (true, None, vec![literal(w.title, "Open", None)]),
            (
                true,
                Some(w.template),
                vec![
                    hidden(literal(w.alternative, "Real name", None)),
                    literal(w.alternative, "Pen name", None),
                    literal(w.title, "Not the title", None),
                ],
            ),
            (true, None, vec![hidden(literal(w.title, "Unnamed", None))]),
        ] {
            let mut fields = fields(is_public, values);
            fields.template = template;
            let new = NewImportItem {
                fields,
                item_sets: Vec::new(),
                sites: Vec::new(),
            };
            items.push(writes.create_item(&new).await.unwrap());
        }
        let (secret, renamed) = (items[0], items[2]);
        let file = |item, is_public, position, text: &str| NewImportMedia {
            item,
            fields: fields(is_public, vec![literal(w.title, text, None)]),
            file: None,
            ingester: "html".to_string(),
            renderer: "html".to_string(),
            data: Some(json!({ "html": format!("<p>{text} body</p>") })),
            source: None,
            position,
        };
        let media_link = |media: MediaId| ValueContent {
            r#type: "resource:media".to_string(),
            value: None,
            value_resource_id: Some(media.as_resource()),
            ..literal(w.relation, "", None)
        };
        let secret_file = writes
            .create_media(&file(secret, true, 1, "Inside"))
            .await
            .unwrap();
        let open_file = writes
            .create_media(&file(renamed, true, 1, "Outside"))
            .await
            .unwrap();
        let mut values: Vec<ValueContent> = items.iter().map(|id| link(w.relation, *id)).collect();
        values.push(media_link(secret_file));
        values.push(media_link(open_file));
        values.push(hidden(link(w.relation, items[1])));
        let linker = writes
            .create_item(&NewImportItem {
                fields: fields(true, values.clone()),
                item_sets: Vec::new(),
                sites: Vec::new(),
            })
            .await
            .unwrap();
        let set = writes
            .create_item_set(&NewImportItemSet {
                fields: fields(true, values),
                is_open: true,
                sites: Vec::new(),
            })
            .await
            .unwrap();
        // Private letters with one file each: one of the secret's owner, one of another person.
        let mut private = Vec::new();
        for owner in w.users {
            let mut fields = fields(
                false,
                vec![link(w.relation, secret), media_link(secret_file)],
            );
            fields.owner = Some(owner);
            let new = NewImportItem {
                fields,
                item_sets: Vec::new(),
                sites: Vec::new(),
            };
            let item = writes.create_item(&new).await.unwrap();
            writes
                .create_media(&file(item, false, 1, "Draft"))
                .await
                .unwrap();
            private.push(item);
        }
        // Out of order, so the row follows the position and not the id.
        for new in [
            file(linker, true, 2, "Second"),
            file(linker, false, 3, "Kept back"),
            file(linker, true, 1, "First"),
        ] {
            writes.create_media(&new).await.unwrap();
        }
        tx.commit().await.unwrap();

        let index = FulltextRepo::<Db>::new(pool);
        let written = index.list().await.unwrap();
        let row = |resource: &str, id: ResourceId| -> &FulltextSearchRow {
            written
                .iter()
                .find(|row| row.resource == resource && row.id == id)
                .unwrap()
        };
        let words = |row: &FulltextSearchRow| -> Vec<String> {
            let text = row.text.as_deref().unwrap();
            let lines = text.lines().filter(|line| !line.is_empty());
            lines.map(str::to_string).collect()
        };
        assert_eq!(
            words(row("items", linker.as_resource())),
            [
                "Open",
                "Pen name",
                "Outside",
                "First",
                "First body",
                "Second",
                "Second body"
            ]
        );
        assert_eq!(
            words(row("item_sets", set.as_resource())),
            ["Open", "Pen name", "Outside"]
        );
        let titles: Vec<_> = items
            .iter()
            .map(|id| row("items", id.as_resource()).title.as_deref())
            .collect();
        assert_eq!(
            titles,
            [Some("Secret"), Some("Open"), Some("Pen name"), None]
        );
        // Whoever may open the private item may read its public file.
        assert_eq!(
            words(row("items", secret.as_resource())),
            ["Secret", "Inside", "Inside body"]
        );

        // `file` gives every media to the first person, as the secret item is theirs.
        assert_eq!(
            words(row("items", private[0].as_resource())),
            ["Secret", "Inside", "Draft", "Draft body"]
        );
        assert_eq!(
            words(row("items", private[1].as_resource())),
            [""; 0],
            "the owner may open neither the links nor the file"
        );

        index.clear().await.unwrap();
        for row in &written {
            let id = row.id.0;
            index
                .index(match row.resource.as_str() {
                    "items" => ImportResource::Item(id.into()),
                    "media" => ImportResource::Media(id.into()),
                    _ => ImportResource::ItemSet(id.into()),
                })
                .await
                .unwrap();
        }
        assert_eq!(index.list().await.unwrap(), written);
    }
);

on_both!(
    a_type_that_titles_by_another_property_writes_the_titles_and_the_index_rows,
    |pool| {
        let w = world!(pool);
        let mut tx = pool.begin().await.unwrap();
        let mut writes = ImportWrites::<Db>::new(&mut tx);
        let mut items = Vec::new();
        // The letter template titles a record by `dcterms:alternative`.
        for template in [Some(w.template), None] {
            let mut fields = w.fields(vec![
                hidden(literal(w.title, "Real name", None)),
                literal(w.title, "Pen name", None),
                literal(w.alternative, "Nickname", None),
            ]);
            fields.is_public = true;
            fields.template = template;
            let new = NewImportItem {
                fields,
                item_sets: Vec::new(),
                sites: Vec::new(),
            };
            items.push(writes.create_item(&new).await.unwrap());
        }
        tx.commit().await.unwrap();
        let index = FulltextRepo::<Db>::new(pool);
        let titles = async || {
            let rows = index.list().await.unwrap();
            let mut titles = Vec::new();
            for id in &items {
                let item = ItemRepo::<Db>::new(pool).get(*id).await.unwrap().unwrap();
                let row = rows.iter().find(|row| row.id == id.as_resource()).unwrap();
                titles.push((item.resource.title.unwrap(), row.title.clone().unwrap()));
            }
            titles
        };
        let pair = |stored: &str, public: &str| (stored.to_string(), public.to_string());
        let other = pair("Real name", "Pen name");
        let named = pair("Nickname", "Nickname");
        assert_eq!(titles().await, [named.clone(), other.clone()]);

        let templates = TemplateRepo::<Db>::new(pool);
        let mut template = templates.get(w.template).await.unwrap().unwrap();
        for (property, title) in [
            (Some(w.title), &other),
            (Some(w.alternative), &named),
            (None, &other),
            (Some(w.alternative), &named),
        ] {
            template.title_property_id = property;
            assert!(templates.update(&template).await.unwrap());
            assert_eq!(titles().await, [title.clone(), other.clone()]);
        }
        assert!(templates.delete(w.template).await.unwrap());
        assert_eq!(titles().await, [other.clone(), other.clone()]);
    }
);

on_both!(
    a_deleted_property_keeps_the_titles_that_other_values_hold,
    |pool| {
        let w = world!(pool);
        let item = |values: Vec<ValueContent>| {
            let mut fields = w.fields(values);
            fields.is_public = true;
            NewImportItem {
                fields,
                item_sets: Vec::new(),
                sites: Vec::new(),
            }
        };
        let gone = || hidden(literal(w.description, "Harbour", None));
        let named = |text: &str| literal(w.title, text, None);
        let mut tx = pool.begin().await.unwrap();
        let mut writes = ImportWrites::<Db>::new(&mut tx);
        let mut items = Vec::new();
        for values in [
            vec![named("Harbour"), gone()],
            vec![hidden(named("Harbour")), gone()],
            vec![named("Letter"), gone()],
            vec![gone()],
        ] {
            items.push(writes.create_item(&item(values)).await.unwrap());
        }
        tx.commit().await.unwrap();
        // The last two were titled by the description, as upstream leaves them after their item
        // type is deleted.
        for id in &items[2..] {
            sqlx::query("UPDATE resource SET title = 'Harbour' WHERE id = ?")
                .bind(id.0 as i64)
                .execute(pool)
                .await
                .unwrap();
            let index = FulltextRepo::<Db>::new(pool);
            index.index(ImportResource::Item(*id)).await.unwrap();
        }

        let properties = PropertyRepo::<Db>::new(pool);
        assert!(properties.delete(w.description).await.unwrap());

        let index = FulltextRepo::<Db>::new(pool);
        let relations = RelationRepo::<Db>::new(pool);
        let titles = async || {
            let rows = index.list().await.unwrap();
            let ids: Vec<ResourceId> = items.iter().map(|id| id.as_resource()).collect();
            let hidden = relations
                .hidden_titles(&ids, MediaVisibility::Actor(None))
                .await
                .unwrap();
            let mut titles = Vec::new();
            for id in &items {
                let item = ItemRepo::<Db>::new(pool).get(*id).await.unwrap().unwrap();
                let row = rows.iter().find(|row| row.id == id.as_resource()).unwrap();
                titles.push((
                    item.resource.title,
                    hidden.iter().any(|(hidden, _)| *hidden == id.as_resource()),
                    row.title.clone(),
                ));
            }
            titles
        };
        let text = |text: &str| Some(text.to_string());
        let expected = [
            (text("Harbour"), false, text("Harbour")),
            (text("Harbour"), true, None),
            (text("Letter"), false, text("Letter")),
            (None, false, None),
        ];
        assert_eq!(titles().await, expected);
        for id in &items {
            index.index(ImportResource::Item(*id)).await.unwrap();
        }
        assert_eq!(titles().await, expected, "a rebuild writes the same titles");
    }
);
