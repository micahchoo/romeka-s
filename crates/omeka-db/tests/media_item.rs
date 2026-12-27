//! Who sees a media, on SQLite and, with the `mysql` feature, on MySQL and MariaDB: the media and
//! its item are each public or the caller's own (`Module::filterMedia` beside
//! `ResourceVisibilityFilter`). Every read that takes a caller is held to one table, so a list, its
//! total, a count and a single read cannot disagree.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;

use import_db::on_both;
use omeka_db::ids::{ClassId, MediaId, ResourceId, UserId};
use omeka_db::repos::{
    ClassCounted, ClassRepo, ItemFilter, ItemRepo, Joiner, MatchKind, MediaFilter, MediaRepo,
    MediaVisibility, Paging, PropertyRepo, QueryFilter, RelationRepo, ResourceRepo, UserRepo,
    ValueQuery, ValueRepo, ValueRewriteRepo, VocabularyRepo,
};
use omeka_db::rows::{
    NewClass, NewItem, NewMedia, NewProperty, NewResource, NewUser, NewValue, NewVocabulary,
};

fn value(resource: ResourceId, property: omeka_db::ids::PropertyId) -> NewValue {
    NewValue {
        resource_id: resource,
        property_id: property,
        value_resource_id: None,
        value_annotation_id: None,
        r#type: "literal".to_string(),
        lang: None,
        value: Some("word".to_string()),
        uri: None,
        is_public: true,
    }
}

on_both!(every_read_asks_the_media_and_its_item, |pool| {
    let mut users = Vec::new();
    for name in ["one", "two"] {
        let user = UserRepo::<Db>::new(pool)
            .create(&NewUser {
                email: format!("{name}@example.org"),
                name: name.into(),
                password_hash: None,
                role: "author".into(),
                is_active: true,
                created: None,
            })
            .await
            .unwrap();
        users.push(user.id);
    }
    let vocabulary = VocabularyRepo::<Db>::new(pool)
        .create(&NewVocabulary {
            owner_id: None,
            namespace_uri: "http://example.org/ns/".to_string(),
            prefix: "ex".to_string(),
            label: "Example".to_string(),
            comment: None,
        })
        .await
        .unwrap()
        .id;
    let property = PropertyRepo::<Db>::new(pool)
        .create(&NewProperty {
            owner_id: None,
            vocabulary_id: vocabulary,
            local_name: "about".to_string(),
            label: "About".to_string(),
            comment: None,
        })
        .await
        .unwrap()
        .id;
    let class: ClassId = ClassRepo::<Db>::new(pool)
        .create(&NewClass {
            owner_id: None,
            vocabulary_id: vocabulary,
            local_name: "Scan".to_string(),
            label: "Scan".to_string(),
            comment: None,
        })
        .await
        .unwrap()
        .id;
    let items = ItemRepo::<Db>::new(pool);
    let media = MediaRepo::<Db>::new(pool);
    let values = ValueRepo::<Db>::new(pool);
    let target = items.create(&NewItem::default()).await.unwrap().id();

    // Every item and media state: public or private, nobody's or one of the two users'.
    type State = (bool, Option<UserId>);
    let states: Vec<State> = [true, false]
        .into_iter()
        .flat_map(|public| [None, Some(users[0]), Some(users[1])].map(|owner| (public, owner)))
        .collect();
    let mut made: Vec<(MediaId, State, State)> = Vec::new();
    let mut pointers = Vec::new();
    for item_state in &states {
        let resource = |state: &State, title: &str| NewResource {
            is_public: state.0,
            owner_id: state.1,
            title: Some(title.to_string()),
            ..NewResource::default()
        };
        let item = items
            .create(&NewItem {
                resource: resource(item_state, "item"),
                primary_media_id: None,
            })
            .await
            .unwrap()
            .id();
        for media_state in &states {
            let title = format!("scan {}", made.len());
            let row = media
                .create(&NewMedia {
                    resource: NewResource {
                        resource_class_id: Some(class),
                        ..resource(media_state, &title)
                    },
                    item_id: item,
                    ..NewMedia::default()
                })
                .await
                .unwrap();
            let id = row.id();
            values
                .create(&value(row.resource.id, property))
                .await
                .unwrap();
            values
                .create(&NewValue {
                    value: None,
                    r#type: "resource:item".to_string(),
                    value_resource_id: Some(target.as_resource()),
                    ..value(row.resource.id, property)
                })
                .await
                .unwrap();
            // A public item that links the media, for a search by the media's title.
            let pointer = items.create(&NewItem::default()).await.unwrap().id();
            values
                .create(&NewValue {
                    value: None,
                    r#type: "resource:media".to_string(),
                    value_resource_id: Some(row.resource.id),
                    ..value(pointer.as_resource(), property)
                })
                .await
                .unwrap();
            pointers.push((title, pointer));
            made.push((id, *media_state, *item_state));
        }
    }

    for visibility in [
        MediaVisibility::Actor(None),
        MediaVisibility::Actor(Some(users[0])),
        MediaVisibility::Actor(Some(users[1])),
        MediaVisibility::All,
    ] {
        let sees = |(public, owner): State| match visibility {
            MediaVisibility::All => true,
            MediaVisibility::Actor(user) => public || (user.is_some() && user == owner),
        };
        let seen: Vec<MediaId> = made
            .iter()
            .filter(|(_, own, item)| sees(*own) && sees(*item))
            .map(|(id, _, _)| *id)
            .collect();
        let filter = MediaFilter::default();
        let query = QueryFilter {
            visibility,
            ..QueryFilter::default()
        };

        assert_eq!(media.visible_ids(visibility).await.unwrap(), seen);
        let page = media.window(&filter, &query, false, 100, 0).await.unwrap();
        let ids: Vec<MediaId> = page.rows.iter().map(|row| row.id()).collect();
        assert_eq!((page.total, &ids), (seen.len() as i64, &seen));
        let past = media.window(&filter, &query, false, 10, 90).await.unwrap();
        assert_eq!(
            past.total,
            seen.len() as i64,
            "{visibility:?}: past the end"
        );
        let listed: Vec<MediaId> = media
            .list_filtered(
                &filter,
                &QueryFilter::default(),
                visibility,
                &Paging::default(),
            )
            .await
            .unwrap()
            .iter()
            .map(|row| row.id())
            .collect();
        assert_eq!(listed, seen, "{visibility:?}: the list read in memory");
        let mut single = Vec::new();
        for (id, _, _) in &made {
            single.extend(media.get_visible(*id, visibility).await.unwrap());
        }
        let single: Vec<MediaId> = single.iter().map(|row| row.id()).collect();
        assert_eq!(single, seen, "{visibility:?}: one by one");
        let all: Vec<ResourceId> = made.iter().map(|(id, _, _)| id.as_resource()).collect();
        let mut named: Vec<u64> = RelationRepo::<Db>::new(pool)
            .visible_resources(&all, visibility)
            .await
            .unwrap()
            .iter()
            .map(|row| row.id.0)
            .collect();
        named.sort_unstable();
        let raw: Vec<u64> = seen.iter().map(|id| id.0).collect();
        assert_eq!(named, raw, "{visibility:?}: named together");

        let ids: Vec<MediaId> = made.iter().map(|(id, _, _)| *id).collect();
        let mut together: Vec<MediaId> = RelationRepo::<Db>::new(pool)
            .media(&ids, visibility)
            .await
            .unwrap()
            .iter()
            .map(|row| row.id())
            .collect();
        together.sort_unstable_by_key(|id| id.0);
        assert_eq!(together, seen, "{visibility:?}: a group of media");

        let counts = ResourceRepo::<Db>::new(pool)
            .class_counts(ClassCounted::Media, visibility)
            .await
            .unwrap();
        assert_eq!(counts[0].count, seen.len() as i64, "{visibility:?}: class");
        let links = values
            .link_counts(target.as_resource(), visibility)
            .await
            .unwrap();
        assert_eq!(
            links[0].resources,
            seen.len() as i64,
            "{visibility:?}: links"
        );
        let texts: Vec<u64> = ValueRewriteRepo::<Db>::new(pool)
            .text_values("literal", Some(property), visibility)
            .await
            .unwrap()
            .iter()
            .map(|row| row.resource_id.0)
            .collect();
        assert_eq!(texts, raw, "{visibility:?}: text values");

        for ((title, pointer), (id, _, _)) in pointers.iter().zip(&made) {
            let found = items
                .list_filtered(
                    &ItemFilter::default(),
                    &QueryFilter {
                        value: vec![ValueQuery {
                            property: Some(property),
                            kind: MatchKind::Eq,
                            negated: false,
                            text: title.clone(),
                            joiner: Joiner::And,
                        }],
                        visibility,
                        ..QueryFilter::default()
                    },
                    &Paging::default(),
                )
                .await
                .unwrap();
            let found: Vec<_> = found.iter().map(|row| row.id()).collect();
            let want = if seen.contains(id) {
                vec![*pointer]
            } else {
                vec![]
            };
            assert_eq!(found, want, "{visibility:?}: a search by {title}");
        }
    }
});
