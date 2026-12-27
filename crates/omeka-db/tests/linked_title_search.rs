//! A property search also reads the titles of linked items. What it finds when a private and a
//! public value of the linked item hold the same text, for a visitor, the owner, another author
//! and an admin. On SQLite and, with the `mysql` feature and `ROMEKA_MYSQL_URL`, on MySQL.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;

use import_db::on_both;
use omeka_db::ids::{PropertyId, ResourceId};
use omeka_db::repos::{
    ItemFilter, ItemRepo, Joiner, MatchKind, MediaVisibility, Paging, PropertyRepo, QueryFilter,
    TemplateRepo, UserRepo, ValueQuery, ValueRepo, VocabularyRepo,
};
use omeka_db::rows::{
    NewItem, NewProperty, NewResource, NewTemplate, NewUser, NewValue, NewVocabulary,
};

const TEXT: &str = "Bronze";
const PRIVATE: bool = false;
const PUBLIC: bool = true;

#[derive(Clone, Copy)]
enum Field {
    Title,
    /// The property the template names as its title.
    Name,
    Note,
}
use Field::{Name, Note, Title};

/// One linked item titled [`TEXT`]: whether it is public, whether it has the template, and its
/// values that hold the text. Then whether a caller who sees only what is public may see the item
/// and that its title is [`TEXT`].
type Linked = (bool, bool, &'static [(Field, bool)], bool);

const LINKED: [Linked; 11] = [
    (PUBLIC, false, &[], true),
    (PUBLIC, false, &[(Title, PUBLIC)], true),
    (PUBLIC, false, &[(Title, PRIVATE)], false),
    (PUBLIC, false, &[(Title, PRIVATE), (Title, PUBLIC)], true),
    // A public note with the same text does not make a private title public.
    (PUBLIC, false, &[(Title, PRIVATE), (Note, PUBLIC)], false),
    (PUBLIC, false, &[(Title, PUBLIC), (Note, PRIVATE)], true),
    // With the template, `dcterms:title` is a property like any other.
    (PUBLIC, true, &[(Name, PRIVATE), (Title, PUBLIC)], false),
    (PUBLIC, true, &[(Name, PUBLIC), (Title, PRIVATE)], true),
    // The template named `dcterms:title` when the title was stored.
    (PUBLIC, true, &[(Title, PRIVATE)], false),
    // A search uses a private item's title only for a caller who may see the item.
    (PRIVATE, false, &[], false),
    (PRIVATE, false, &[(Title, PUBLIC)], false),
];

fn value(resource: ResourceId, property: PropertyId, is_public: bool) -> NewValue {
    NewValue {
        resource_id: resource,
        property_id: property,
        value_resource_id: None,
        value_annotation_id: None,
        r#type: "literal".to_string(),
        lang: None,
        value: Some(TEXT.to_string()),
        uri: None,
        is_public,
    }
}

fn row(property: PropertyId, kind: MatchKind, negated: bool, text: &str) -> ValueQuery {
    ValueQuery {
        property: Some(property),
        kind,
        negated,
        text: text.to_string(),
        joiner: Joiner::And,
    }
}

on_both!(a_linked_title_is_found_only_by_who_may_see_it, |pool| {
    let mut users = Vec::new();
    for name in ["owner", "other"] {
        let user = NewUser {
            email: format!("{name}@example.org"),
            name: name.to_string(),
            password_hash: None,
            role: "author".to_string(),
            is_active: true,
            created: None,
        };
        users.push(UserRepo::<Db>::new(pool).create(&user).await.unwrap().id);
    }
    let vocabulary = VocabularyRepo::<Db>::new(pool)
        .create(&NewVocabulary {
            owner_id: None,
            namespace_uri: "http://purl.org/dc/terms/".to_string(),
            prefix: "dcterms".to_string(),
            label: "Dublin Core".to_string(),
            comment: None,
        })
        .await
        .unwrap()
        .id;
    let mut properties = Vec::new();
    for name in ["title", "name", "note", "relation"] {
        let property = NewProperty {
            owner_id: None,
            vocabulary_id: vocabulary,
            local_name: name.to_string(),
            label: name.to_string(),
            comment: None,
        };
        let created = PropertyRepo::<Db>::new(pool).create(&property).await;
        properties.push(created.unwrap().id);
    }
    let relation = properties[3];
    let template = TemplateRepo::<Db>::new(pool)
        .create(&NewTemplate {
            owner_id: None,
            resource_class_id: None,
            title_property_id: Some(properties[1]),
            description_property_id: None,
            label: "Named".to_string(),
        })
        .await
        .unwrap()
        .id;

    // For each linked item one item without a title that points at it.
    let mut linkers = Vec::new();
    for (is_public, has_template, values, _) in LINKED {
        let linked = NewItem {
            resource: NewResource {
                owner_id: Some(users[0]),
                resource_template_id: has_template.then_some(template),
                title: Some(TEXT.to_string()),
                is_public,
                ..NewResource::default()
            },
            primary_media_id: None,
        };
        let linker = NewItem {
            resource: NewResource {
                is_public: true,
                ..NewResource::default()
            },
            primary_media_id: None,
        };
        let items = ItemRepo::<Db>::new(pool);
        let linked = items.create(&linked).await.unwrap().resource.id;
        let linker = items.create(&linker).await.unwrap().resource.id;
        let mut rows: Vec<NewValue> = values
            .iter()
            .map(|(field, is_public)| value(linked, properties[*field as usize], *is_public))
            .collect();
        rows.push(NewValue {
            value_resource_id: Some(linked),
            r#type: "resource".to_string(),
            value: None,
            ..value(linker, relation, PUBLIC)
        });
        for row in rows {
            ValueRepo::<Db>::new(pool).create(&row).await.unwrap();
        }
        linkers.push(linker);
    }

    let callers: [(MediaVisibility, bool); 4] = [
        (MediaVisibility::Actor(None), false),
        (MediaVisibility::Actor(Some(users[0])), true),
        (MediaVisibility::Actor(Some(users[1])), false),
        (MediaVisibility::All, true),
    ];
    for (visibility, sees_private) in callers {
        for (kind, text) in [
            (MatchKind::In, "ronz"),
            (MatchKind::StartsWith, "Bro"),
            (MatchKind::EndsWith, "nze"),
            (MatchKind::Eq, TEXT),
        ] {
            for negated in [false, true] {
                // Beside the search under test: a row every linker passes, and a row none passes.
                let every = row(relation, MatchKind::Exists, false, "");
                let none = row(relation, MatchKind::Eq, false, "Silver");
                let search = row(relation, kind, negated, text);
                let or = |row: &ValueQuery| ValueQuery {
                    joiner: Joiner::Or,
                    ..row.clone()
                };
                for rows in [
                    vec![every.clone(), search.clone()],
                    vec![every.clone(), search.clone(), search.clone()],
                    vec![every.clone(), none.clone(), or(&search)],
                ] {
                    let filter = QueryFilter {
                        value: rows,
                        visibility,
                        ..QueryFilter::default()
                    };
                    let found: Vec<ResourceId> = ItemRepo::<Db>::new(pool)
                        .list_filtered(&ItemFilter::default(), &filter, &Paging::default())
                        .await
                        .unwrap()
                        .iter()
                        .map(|item| item.resource.id)
                        .collect();
                    for (index, (_, _, _, public)) in LINKED.iter().enumerate() {
                        assert_eq!(
                            found.contains(&linkers[index]),
                            (*public || sees_private) != negated,
                            "linked item {index} as {visibility:?}: {:?}",
                            filter.value
                        );
                    }
                }
            }
        }
    }
});
