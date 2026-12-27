//! `TermRepo`: the vocabulary prefixes and the property and class terms a request can print, on
//! SQLite and, with the `mysql` feature, on MySQL and MariaDB.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;

use import_db::on_both;
#[cfg(feature = "mysql")]
use omeka_db::ids::ResourceId;
use omeka_db::repos::{
    ClassRepo, ItemRepo, PropertyRepo, TemplateRepo, TermRepo, TermScope, ValueRepo, VocabularyRepo,
};
#[cfg(feature = "mysql")]
use omeka_db::repos::{ItemFilter, Paging};
use omeka_db::rows::{
    NewClass, NewItem, NewProperty, NewResource, NewTemplate, NewTemplateProperty, NewVocabulary,
    ValueContent,
};

on_both!(the_referenced_scope_keeps_the_terms_a_row_names, |pool| {
    let vocabulary = VocabularyRepo::<Db>::new(pool)
        .create(&NewVocabulary {
            owner_id: None,
            namespace_uri: "http://xmlns.com/foaf/0.1/".into(),
            prefix: "foaf".into(),
            label: "Friend of a Friend".into(),
            comment: None,
        })
        .await
        .unwrap();
    let properties = PropertyRepo::<Db>::new(pool);
    let mut made = Vec::new();
    for local_name in ["givenName", "givenname", "templated", "unused"] {
        made.push(
            properties
                .create(&NewProperty {
                    owner_id: None,
                    vocabulary_id: vocabulary.id,
                    local_name: local_name.into(),
                    label: format!("Label {local_name}"),
                    comment: None,
                })
                .await
                .unwrap(),
        );
    }
    let classes = ClassRepo::<Db>::new(pool);
    let person = classes
        .create(&NewClass {
            owner_id: None,
            vocabulary_id: vocabulary.id,
            local_name: "Person".into(),
            label: "Person".into(),
            comment: None,
        })
        .await
        .unwrap();
    let unused_class = classes
        .create(&NewClass {
            owner_id: None,
            vocabulary_id: vocabulary.id,
            local_name: "Agent".into(),
            label: "Agent".into(),
            comment: None,
        })
        .await
        .unwrap();
    let item = ItemRepo::<Db>::new(pool)
        .create(&NewItem {
            resource: NewResource {
                resource_class_id: Some(person.id),
                ..NewResource::default()
            },
            primary_media_id: None,
        })
        .await
        .unwrap();
    let values = ValueRepo::<Db>::new(pool);
    for property in &made[..2] {
        values
            .create(&ValueContent::literal(property.id, "Ada").on(item.resource.id))
            .await
            .unwrap();
    }
    let templates = TemplateRepo::<Db>::new(pool);
    let template = templates
        .create(&NewTemplate {
            owner_id: None,
            resource_class_id: None,
            title_property_id: None,
            description_property_id: None,
            label: "People".into(),
        })
        .await
        .unwrap();
    templates
        .add_property(&NewTemplateProperty {
            resource_template_id: template.id,
            property_id: made[2].id,
            alternate_label: None,
            alternate_comment: None,
            position: Some(1),
            data_type: None,
            is_required: false,
            is_private: false,
            default_lang: None,
        })
        .await
        .unwrap();

    let terms = TermRepo::<Db>::new(pool);
    assert_eq!(
        terms.prefixes().await.unwrap(),
        [(vocabulary.id, "foaf".to_string())]
    );

    let mut referenced: Vec<_> = terms
        .properties(TermScope::Referenced)
        .await
        .unwrap()
        .into_iter()
        .map(|term| (term.id, term.local_name, term.vocabulary_label))
        .collect();
    referenced.sort();
    assert_eq!(
        referenced,
        [
            (made[0].id, "givenName".into(), "Friend of a Friend".into()),
            (made[1].id, "givenname".into(), "Friend of a Friend".into()),
            (made[2].id, "templated".into(), "Friend of a Friend".into()),
        ],
        "a value or a template names each; the case pair stays two terms"
    );
    let all = terms.properties(TermScope::All).await.unwrap();
    assert_eq!(all.len(), 4);
    let unused = all.iter().find(|term| term.id == made[3].id).unwrap();
    assert_eq!(unused.label, "Label unused");
    assert_eq!(unused.vocabulary_id, vocabulary.id);

    let referenced: Vec<_> = terms
        .classes(TermScope::Referenced)
        .await
        .unwrap()
        .into_iter()
        .map(|term| (term.id, term.vocabulary_id, term.local_name))
        .collect();
    assert_eq!(referenced, [(person.id, vocabulary.id, "Person".into())]);
    let mut all: Vec<_> = terms
        .classes(TermScope::All)
        .await
        .unwrap()
        .into_iter()
        .map(|term| term.id)
        .collect();
    all.sort();
    assert_eq!(all, [person.id, unused_class.id]);
});

/// The rows that scans on the one connection of `pool` have read.
#[cfg(feature = "mysql")]
async fn scanned(pool: &sqlx::MySqlPool) -> u64 {
    let (_, rows): (String, String) =
        sqlx::query_as("SHOW SESSION STATUS LIKE 'Handler_read_rnd_next'")
            .fetch_one(pool)
            .await
            .unwrap();
    rows.parse().unwrap()
}

/// MariaDB 11 planned a kept statement anew after another one read whole rows, and then read the
/// whole table for each term.
#[cfg(feature = "mysql")]
#[tokio::test]
async fn the_term_lists_do_not_read_every_row_after_whole_rows_were_read_on_mysql() {
    const ITEMS: usize = 500;
    let Some(db) = common::mysql().await else {
        return;
    };
    // One connection, so its counter holds the reads of the lists.
    let one = sqlx::mysql::MySqlPoolOptions::new()
        .max_connections(1)
        .connect_with((*db.pool.connect_options()).clone())
        .await
        .unwrap();
    let pool = &one;
    let vocabulary = VocabularyRepo::<sqlx::MySql>::new(pool)
        .create(&NewVocabulary {
            owner_id: None,
            namespace_uri: "http://example.org/terms/".into(),
            prefix: "made".into(),
            label: "Made up".into(),
            comment: None,
        })
        .await
        .unwrap();
    let property_repo = PropertyRepo::<sqlx::MySql>::new(pool);
    let class_repo = ClassRepo::<sqlx::MySql>::new(pool);
    let (mut properties, mut classes) = (Vec::new(), Vec::new());
    for number in 0..30 {
        let property = NewProperty {
            owner_id: None,
            vocabulary_id: vocabulary.id,
            local_name: format!("term{number}"),
            label: format!("Term {number}"),
            comment: None,
        };
        let made = property_repo.create(&property).await.unwrap();
        properties.push(made.id);
        let class = NewClass {
            owner_id: None,
            vocabulary_id: vocabulary.id,
            local_name: format!("Class{number}"),
            label: format!("Class {number}"),
            comment: None,
        };
        let made = class_repo.create(&class).await.unwrap();
        classes.push(made.id);
    }
    let values = ValueRepo::<sqlx::MySql>::new(pool);
    let items = ItemRepo::<sqlx::MySql>::new(pool);
    let mut item = ResourceId(0);
    for number in 0..ITEMS {
        let new = NewItem {
            resource: NewResource {
                resource_class_id: Some(classes[number % 3]),
                ..NewResource::default()
            },
            ..NewItem::default()
        };
        item = items.create(&new).await.unwrap().resource.id;
        values
            .create(&ValueContent::literal(properties[number % 3], "Ada").on(item))
            .await
            .unwrap();
    }
    sqlx::raw_sql("ANALYZE TABLE `value`, `resource`")
        .execute(pool)
        .await
        .unwrap();

    let terms = TermRepo::<sqlx::MySql>::new(pool);
    let (mut of_properties, mut of_classes) = (0, 0);
    // The last round tells what a statement costs that was kept over the reads of the others.
    for _ in 0..3 {
        let before = scanned(pool).await;
        let named = terms.properties(TermScope::Referenced).await.unwrap();
        assert_eq!(named.len(), 3);
        let between = scanned(pool).await;
        let named = terms.classes(TermScope::Referenced).await.unwrap();
        assert_eq!(named.len(), 3);
        of_classes = scanned(pool).await - between;
        of_properties = between - before;
        values.list_for_resource(item).await.unwrap();
        items
            .list(&ItemFilter::default(), &Paging::default())
            .await
            .unwrap();
    }
    // The counter also holds the rows of the status list and of the short table of the terms.
    assert!(
        of_properties.max(of_classes) < 2 * ITEMS as u64,
        "rows read: {of_properties} for the properties, {of_classes} for the classes"
    );
    one.close().await;
    db.cleanup().await;
}
