//! A search of fourteen different property rows, each asked twice, alone and beside the item set,
//! site and media filters, for a visitor, an author and an admin. On SQLite and, with the `mysql`
//! feature and `ROMEKA_MYSQL_URL`, on MySQL or MariaDB, where the later rows are written another way.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;

use std::time::Duration;

use import_db::on_both;
use omeka_db::ids::{ItemId, PropertyId, ResourceId};
use omeka_db::repos::MatchKind::{DataType, EndsWith, Eq, Exists, In, Resource, StartsWith};
use omeka_db::repos::{
    ItemFilter, ItemRepo, ItemSetRepo, Joiner, MatchKind, MediaRepo, MediaVisibility, Paging,
    PropertyRepo, QueryFilter, SiteRepo, UserRepo, ValueQuery, ValueRepo, VocabularyRepo,
};
use omeka_db::rows::{
    NewItem, NewItemSet, NewMedia, NewProperty, NewResource, NewSite, NewUser, NewValue,
    NewVocabulary,
};

const NOT: bool = true;

/// One property row: its kind, whether it is negated and its text. Then the value an item has when
/// it passes the row, and the value it has when it fails. Row `n` reads property `n`.
type Row = (
    MatchKind,
    bool,
    &'static str,
    Option<&'static str>,
    Option<&'static str>,
);

/// A value that is a link to one item, and the text that searches for it.
const LINK: &str = "link";

const ROWS: [Row; 14] = [
    (Exists, false, "", Some("map"), None),
    (In, false, "ett", Some("letters"), Some("map")),
    (Eq, false, "letter", Some("letter"), Some("letters")),
    (StartsWith, false, "let", Some("letter"), Some("a letter")),
    (EndsWith, false, "ter", Some("letter"), Some("letters")),
    (Resource, false, LINK, Some(LINK), Some("map")),
    (DataType, false, "literal", Some("map"), Some(LINK)),
    (Exists, NOT, "", None, Some("map")),
    (In, NOT, "ett", Some("map"), Some("letters")),
    (Eq, NOT, "letter", Some("letters"), Some("letter")),
    (StartsWith, NOT, "let", Some("a letter"), Some("letter")),
    (EndsWith, NOT, "ter", Some("letters"), Some("letter")),
    (Resource, NOT, LINK, None, Some(LINK)),
    (DataType, NOT, "literal", Some(LINK), Some("map")),
];

fn value(item: ItemId, property: PropertyId, text: &str, link: ItemId, public: bool) -> NewValue {
    let is_link = text == LINK;
    NewValue {
        resource_id: ResourceId(item.0),
        property_id: property,
        value_resource_id: is_link.then_some(ResourceId(link.0)),
        value_annotation_id: None,
        r#type: if is_link { "resource" } else { "literal" }.to_string(),
        lang: None,
        value: (!is_link).then(|| text.to_string()),
        uri: None,
        is_public: public,
    }
}

on_both!(many_different_rows_find_the_items_that_pass_all, |pool| {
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
    let vocabulary = NewVocabulary {
        owner_id: None,
        namespace_uri: "http://example.org/terms/".to_string(),
        prefix: "ex".to_string(),
        label: "Example".to_string(),
        comment: None,
    };
    let vocabularies = VocabularyRepo::<Db>::new(pool);
    let vocabulary_id = vocabularies.create(&vocabulary).await.unwrap().id;
    let mut properties = Vec::new();
    for index in 0..ROWS.len() {
        let property = NewProperty {
            owner_id: None,
            vocabulary_id,
            local_name: format!("p{index}"),
            label: format!("P{index}"),
            comment: None,
        };
        let created = PropertyRepo::<Db>::new(pool).create(&property).await;
        properties.push(created.unwrap().id);
    }
    let new_set = NewItemSet {
        resource: NewResource::default(),
        is_open: true,
    };
    let set = ItemSetRepo::<Db>::new(pool).create(&new_set).await;
    let set = set.unwrap().id();
    let new_site = NewSite {
        slug: "site".to_string(),
        title: "Site".to_string(),
        ..NewSite::default()
    };
    let site = SiteRepo::<Db>::new(pool).create(&new_site).await;
    let site = site.unwrap().id;
    let items = ItemRepo::<Db>::new(pool);
    let link = items.create(&NewItem::default()).await.unwrap().id();

    // An item that passes every row except `fails`, with the value of row `private` private, in
    // the set, in the site and with media as `places` says.
    let make = async |fails: Option<usize>, private: Option<usize>, places: [bool; 3]| {
        let new = NewItem {
            resource: NewResource {
                owner_id: Some(users[0]),
                is_public: true,
                ..NewResource::default()
            },
            primary_media_id: None,
        };
        let item = items.create(&new).await.unwrap().id();
        for (index, (_, _, _, pass, fail)) in ROWS.iter().enumerate() {
            let text = if fails == Some(index) { fail } else { pass };
            if let Some(text) = text {
                let public = private != Some(index);
                let new = value(item, properties[index], text, link, public);
                ValueRepo::<Db>::new(pool).create(&new).await.unwrap();
            }
        }
        if places[0] {
            items.add_to_item_set(item, set).await.unwrap();
        }
        if places[1] {
            items.add_to_site(item, site).await.unwrap();
        }
        if places[2] {
            let media = NewMedia {
                resource: NewResource {
                    is_public: true,
                    ..NewResource::default()
                },
                item_id: item,
                ingester: "upload".to_string(),
                renderer: "file".to_string(),
                ..NewMedia::default()
            };
            MediaRepo::<Db>::new(pool).create(&media).await.unwrap();
        }
        item
    };
    let all = [true; 3];
    let passes = make(None, None, all).await;
    // Each of these fails one row, so a search that loses or changes a row finds it.
    for index in 0..ROWS.len() {
        make(Some(index), None, all).await;
    }
    // Who may not see the private value does not find the first and finds the second.
    let private_pass = make(None, Some(1), all).await;
    let private_fail = make(Some(8), Some(8), all).await;
    let no_set = make(None, None, [false, true, true]).await;
    let no_site = make(None, None, [true, false, true]).await;
    let no_media = make(None, None, [true, true, false]).await;

    for (visibility, sees_private) in [
        (MediaVisibility::Actor(None), false),
        (MediaVisibility::Actor(Some(users[1])), false),
        (MediaVisibility::Actor(Some(users[0])), true),
        (MediaVisibility::All, true),
    ] {
        // Every row takes every place, so each is written both ways.
        for first in 0..ROWS.len() {
            let mut rows: Vec<ValueQuery> = ROWS
                .iter()
                .enumerate()
                .map(|(index, (kind, negated, text, _, _))| ValueQuery {
                    property: Some(properties[index]),
                    kind: *kind,
                    negated: *negated,
                    text: text.replace(LINK, &link.0.to_string()),
                    joiner: [Joiner::And, Joiner::AndGroup][index % 2],
                })
                .collect();
            rows.rotate_left(first);
            rows.extend(rows.clone());
            for filtered in [false, true] {
                let query = QueryFilter {
                    value: rows.clone(),
                    visibility,
                    item_set_ids: if filtered { vec![set] } else { Vec::new() },
                    site_id: filtered.then_some(site),
                    has_media: filtered.then_some(true),
                    ..QueryFilter::default()
                };
                let (filter, paging) = (ItemFilter::default(), Paging::default());
                let search = items.list_filtered(&filter, &query, &paging);
                let found = tokio::time::timeout(Duration::from_secs(10), search).await;
                let mut found: Vec<ItemId> = found
                    .expect("a search of 28 rows took over 10 s")
                    .unwrap()
                    .iter()
                    .map(|item| item.id())
                    .collect();
                found.sort_by_key(|id| id.0);
                let mut expected = vec![passes];
                expected.push(if sees_private {
                    private_pass
                } else {
                    private_fail
                });
                if !filtered {
                    expected.extend([no_set, no_site, no_media]);
                }
                assert_eq!(
                    found, expected,
                    "row {first} first, filtered {filtered}, {visibility:?}"
                );
            }
        }
    }
});
