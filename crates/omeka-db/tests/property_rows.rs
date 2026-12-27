//! Every `property[i][type]`, its negation and its joiners, for an anonymous caller, an author and
//! an admin: which items each search finds in one small world.
//!
//! `AbstractResourceEntityAdapter::buildPropertyQuery` is the upstream source. The expected items
//! are written out per caller; a negated type finds the rest, and joined rows combine as `AND` and
//! `OR` do.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::collections::BTreeSet;

use omeka_db::ids::{PropertyId, ResourceId, UserId};
use omeka_db::repos::{
    ItemFilter, ItemRepo, Joiner, MatchKind, MediaVisibility, Paging, PropertyRepo, QueryFilter,
    UserRepo, ValueQuery, ValueRepo, VocabularyRepo,
};
use omeka_db::rows::{NewItem, NewProperty, NewResource, NewUser, NewValue, NewVocabulary};
use sqlx::SqlitePool;

/// Positions in [`World::items`].
const HELMET: usize = 0;
const LINK: usize = 1;
const CUP: usize = 2;
const BARE: usize = 3;
const HIDDEN_LINK: usize = 4;
const SECRET: usize = 5;
const LINK_TO_SECRET: usize = 6;
const EVERY: [usize; 7] = [HELMET, LINK, CUP, BARE, HIDDEN_LINK, SECRET, LINK_TO_SECRET];

type Found = BTreeSet<usize>;

struct World {
    pool: SqlitePool,
    items: Vec<ResourceId>,
    author: UserId,
    title: PropertyId,
    description: PropertyId,
}

/// One search and the items it finds, for anonymous, the author and the admin in turn.
struct Case {
    query: ValueQuery,
    found: [Found; 3],
}

async fn item(pool: &SqlitePool, owner: Option<UserId>, title: Option<&str>) -> ResourceId {
    ItemRepo::new(pool)
        .create(&NewItem {
            resource: NewResource {
                owner_id: owner,
                title: title.map(str::to_string),
                is_public: true,
                ..NewResource::default()
            },
            primary_media_id: None,
        })
        .await
        .unwrap()
        .resource
        .id
}

fn literal(resource: ResourceId, property: PropertyId, text: &str, is_public: bool) -> NewValue {
    NewValue {
        resource_id: resource,
        property_id: property,
        value_resource_id: None,
        value_annotation_id: None,
        r#type: "literal".to_string(),
        lang: None,
        value: Some(text.to_string()),
        uri: None,
        is_public,
    }
}

fn link(from: ResourceId, property: PropertyId, to: ResourceId, is_public: bool) -> NewValue {
    NewValue {
        value_resource_id: Some(to),
        r#type: "resource".to_string(),
        value: None,
        ..literal(from, property, "", is_public)
    }
}

async fn world() -> World {
    let pool = common::memory().await;
    let author = UserRepo::new(&pool)
        .create(&NewUser {
            email: "author@example.org".to_string(),
            name: "Author".to_string(),
            password_hash: None,
            role: "author".to_string(),
            is_active: true,
            created: None,
        })
        .await
        .unwrap()
        .id;
    let vocabulary = VocabularyRepo::new(&pool)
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
    for name in ["title", "description"] {
        let property = PropertyRepo::new(&pool)
            .create(&NewProperty {
                owner_id: None,
                vocabulary_id: vocabulary,
                local_name: name.to_string(),
                label: name.to_string(),
                comment: None,
            })
            .await
            .unwrap();
        properties.push(property.id);
    }
    let (title, description) = (properties[0], properties[1]);
    let items = vec![
        item(&pool, Some(author), Some("Bronze helmet")).await,
        item(&pool, None, None).await,
        item(&pool, None, Some("Silver cup")).await,
        item(&pool, None, None).await,
        item(&pool, None, Some("Bronze pot")).await,
        item(&pool, Some(author), Some("Secret")).await,
        item(&pool, None, None).await,
    ];
    let page = NewValue {
        r#type: "uri".to_string(),
        value: None,
        uri: Some("http://example.org/cup".to_string()),
        ..literal(items[CUP], description, "", true)
    };
    for value in [
        literal(items[HELMET], title, "Bronze helmet", true),
        literal(items[HELMET], description, "A private note", false),
        link(items[LINK], description, items[HELMET], true),
        literal(items[CUP], title, "Silver cup", true),
        page,
        literal(items[HIDDEN_LINK], title, "Bronze pot", true),
        link(items[HIDDEN_LINK], description, items[HELMET], false),
        literal(items[SECRET], title, "Secret", false),
        link(items[LINK_TO_SECRET], description, items[SECRET], true),
    ] {
        ValueRepo::new(&pool).create(&value).await.unwrap();
    }
    World {
        pool,
        items,
        author,
        title,
        description,
    }
}

impl World {
    fn callers(&self) -> [MediaVisibility; 3] {
        [
            MediaVisibility::Actor(None),
            MediaVisibility::Actor(Some(self.author)),
            MediaVisibility::All,
        ]
    }

    async fn find(&self, visibility: MediaVisibility, value: Vec<ValueQuery>) -> Found {
        let rows = ItemRepo::new(&self.pool)
            .list_filtered(
                &ItemFilter::default(),
                &QueryFilter {
                    value,
                    visibility,
                    ..QueryFilter::default()
                },
                &Paging::default(),
            )
            .await
            .unwrap();
        rows.iter()
            .map(|row| {
                let id = row.resource.id;
                self.items.iter().position(|item| *item == id).unwrap()
            })
            .collect()
    }

    /// Each search type as written, then negated.
    fn cases(&self) -> Vec<Case> {
        use MatchKind::{DataType, EndsWith, Eq, Exists, In, Resource, StartsWith};
        let (title, description) = (Some(self.title), Some(self.description));
        let helmet = self.items[HELMET].0.to_string();
        let rows: Vec<(_, _, &str, [&[usize]; 3])> = vec![
            (
                None,
                Eq,
                "Bronze helmet",
                [
                    &[HELMET, LINK],
                    &[HELMET, LINK],
                    &[HELMET, LINK, HIDDEN_LINK],
                ],
            ),
            (title, Eq, "Secret", [&[], &[SECRET], &[SECRET]]),
            (None, In, "private", [&[], &[HELMET], &[HELMET]]),
            (
                None,
                In,
                "secret",
                [&[], &[SECRET, LINK_TO_SECRET], &[SECRET, LINK_TO_SECRET]],
            ),
            (title, StartsWith, "bronze", [&[HELMET, HIDDEN_LINK]; 3]),
            (description, EndsWith, "/cup", [&[CUP]; 3]),
            (
                None,
                Resource,
                &helmet,
                [&[LINK], &[LINK], &[LINK, HIDDEN_LINK]],
            ),
            (None, Resource, "not a number", [&[]; 3]),
            (
                description,
                Exists,
                "",
                [
                    &[LINK, CUP, LINK_TO_SECRET],
                    &[HELMET, LINK, CUP, LINK_TO_SECRET],
                    &[HELMET, LINK, CUP, HIDDEN_LINK, LINK_TO_SECRET],
                ],
            ),
            (Some(PropertyId(0)), Exists, "", [&[]; 3]),
            (
                None,
                DataType,
                "resource",
                [
                    &[LINK, LINK_TO_SECRET],
                    &[LINK, LINK_TO_SECRET],
                    &[LINK, HIDDEN_LINK, LINK_TO_SECRET],
                ],
            ),
        ];
        let mut cases = Vec::new();
        for (property, kind, text, found) in rows {
            for negated in [false, true] {
                cases.push(Case {
                    query: ValueQuery {
                        property,
                        kind,
                        negated,
                        text: text.to_string(),
                        joiner: Joiner::And,
                    },
                    found: found.map(|found| {
                        EVERY
                            .into_iter()
                            .filter(|item| found.contains(item) != negated)
                            .collect()
                    }),
                });
            }
        }
        cases
    }
}

#[tokio::test]
async fn every_search_type_and_its_negation_finds_what_each_caller_may_see() {
    let world = world().await;
    for case in world.cases() {
        for (caller, found) in world.callers().into_iter().zip(&case.found) {
            let rows = world.find(caller, vec![case.query.clone()]).await;
            assert_eq!(rows, *found, "{:?} as {caller:?}", case.query);
        }
    }
}

#[tokio::test]
async fn joined_rows_combine_as_and_and_or_with_and_first() {
    let world = world().await;
    let cases = world.cases();
    let joined = |case: &Case, joiner| ValueQuery {
        joiner,
        ..case.query.clone()
    };
    for (index, caller) in world.callers().into_iter().enumerate() {
        for a in &cases {
            for b in &cases {
                let (left, right) = (&a.found[index], &b.found[index]);
                let and = vec![a.query.clone(), joined(b, Joiner::And)];
                assert_eq!(
                    world.find(caller, and.clone()).await,
                    left & right,
                    "{and:?}"
                );
                let or = vec![a.query.clone(), joined(b, Joiner::Or)];
                assert_eq!(world.find(caller, or.clone()).await, left | right, "{or:?}");
            }
        }
        for window in cases.windows(3) {
            let [a, b, c] = window else { unreachable!() };
            let rows = vec![
                a.query.clone(),
                joined(b, Joiner::Or),
                joined(c, Joiner::And),
            ];
            let expected = &a.found[index] | &(&b.found[index] & &c.found[index]);
            assert_eq!(world.find(caller, rows.clone()).await, expected, "{rows:?}");
        }
    }
}
