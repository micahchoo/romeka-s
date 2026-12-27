//! `RelationRepo`: the rows a page of resource documents reads, one statement per relation, on
//! SQLite and, with the `mysql` feature, on MySQL and MariaDB.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;

use std::collections::HashMap;

use import_db::on_both;
use omeka_db::ids::{ItemId, ItemSetId, MediaId, ResourceId, TemplateId};
use omeka_db::repos::{
    AssetRepo, ItemRepo, ItemSetRepo, MediaRepo, MediaVisibility, PropertyRepo, RelationRepo,
    SiteRepo, TemplateRepo, UserRepo, ValueRepo, VocabularyRepo,
};
use omeka_db::rows::{
    NewAsset, NewItem, NewItemSet, NewMedia, NewProperty, NewResource, NewSite, NewTemplate,
    NewTemplateProperty, NewUser, NewVocabulary, ValueContent,
};

on_both!(a_page_reads_each_relation_over_its_ids, |pool| {
    let vocabulary = VocabularyRepo::<Db>::new(pool)
        .create(&NewVocabulary {
            owner_id: None,
            namespace_uri: "http://purl.org/dc/terms/".into(),
            prefix: "dcterms".into(),
            label: "Dublin Core".into(),
            comment: None,
        })
        .await
        .unwrap();
    let properties = PropertyRepo::<Db>::new(pool);
    let title = properties
        .create(&NewProperty {
            owner_id: None,
            vocabulary_id: vocabulary.id,
            local_name: "title".into(),
            label: "Title".into(),
            comment: None,
        })
        .await
        .unwrap();
    let relation = properties
        .create(&NewProperty {
            owner_id: None,
            vocabulary_id: vocabulary.id,
            local_name: "relation".into(),
            label: "Relation".into(),
            comment: None,
        })
        .await
        .unwrap();
    let templates = TemplateRepo::<Db>::new(pool);
    let template = templates
        .create(&NewTemplate {
            owner_id: None,
            resource_class_id: None,
            title_property_id: None,
            description_property_id: None,
            label: "Letters".into(),
        })
        .await
        .unwrap();
    for (property, position) in [(relation.id, 1), (title.id, 2)] {
        templates
            .add_property(&NewTemplateProperty {
                resource_template_id: template.id,
                property_id: property,
                alternate_label: None,
                alternate_comment: None,
                position: Some(position),
                data_type: None,
                is_required: false,
                is_private: false,
                default_lang: None,
            })
            .await
            .unwrap();
    }
    let asset = AssetRepo::<Db>::new(pool)
        .create(&NewAsset {
            owner_id: None,
            name: "cover".into(),
            media_type: "image/png".into(),
            storage_id: "cover0001".into(),
            extension: Some("png".into()),
            alt_text: None,
        })
        .await
        .unwrap();

    let items = ItemRepo::<Db>::new(pool);
    let first = items
        .create(&NewItem {
            resource: NewResource {
                resource_template_id: Some(template.id),
                thumbnail_id: Some(asset.id),
                title: Some("First".into()),
                ..NewResource::default()
            },
            primary_media_id: None,
        })
        .await
        .unwrap();
    let second = items.create(&NewItem::default()).await.unwrap();
    let lonely = items.create(&NewItem::default()).await.unwrap();

    let media = MediaRepo::<Db>::new(pool);
    let later = media
        .create(&NewMedia {
            item_id: first.id(),
            ingester: "html".into(),
            renderer: "html".into(),
            position: Some(2),
            ..NewMedia::default()
        })
        .await
        .unwrap();
    let earlier = media
        .create(&NewMedia {
            item_id: first.id(),
            ingester: "html".into(),
            renderer: "html".into(),
            position: Some(1),
            ..NewMedia::default()
        })
        .await
        .unwrap();

    let sets = ItemSetRepo::<Db>::new(pool);
    let set = sets.create(&NewItemSet::default()).await.unwrap();
    let empty_set = sets.create(&NewItemSet::default()).await.unwrap();
    items.add_to_item_set(second.id(), set.id()).await.unwrap();
    items.add_to_item_set(first.id(), set.id()).await.unwrap();

    let site = SiteRepo::<Db>::new(pool)
        .create(&NewSite {
            slug: "s".into(),
            theme: "default".into(),
            title: "S".into(),
            ..NewSite::default()
        })
        .await
        .unwrap();
    items.add_to_site(first.id(), site.id).await.unwrap();

    let values = ValueRepo::<Db>::new(pool);
    let named = values
        .create(&ValueContent::literal(title.id, "First").on(first.resource.id))
        .await
        .unwrap();
    let link = values
        .create(
            &ValueContent {
                r#type: "resource:item".into(),
                value: None,
                value_resource_id: Some(first.resource.id),
                ..ValueContent::literal(relation.id, "")
            }
            .on(second.resource.id),
        )
        .await
        .unwrap();

    let reads = RelationRepo::<Db>::new(pool);
    let page = [first.id(), second.id(), lonely.id()];
    let resources: Vec<ResourceId> = page.iter().map(|id| ResourceId(id.0)).collect();

    let found: Vec<_> = reads
        .media_of_items(&page)
        .await
        .unwrap()
        .iter()
        .map(|row| row.id())
        .collect();
    assert_eq!(found, [earlier.id(), later.id()], "media order by position");

    assert_eq!(
        reads.item_sets_of_items(&page).await.unwrap(),
        [(first.id(), set.id()), (second.id(), set.id())]
    );
    assert_eq!(
        reads.sites_of_items(&page).await.unwrap(),
        [(first.id(), site.id)]
    );
    assert_eq!(
        reads
            .first_items(&[set.id(), empty_set.id()])
            .await
            .unwrap(),
        [(set.id(), first.id(), None)],
        "the smallest member id, and no row for an empty set"
    );

    let thumbnails = reads.thumbnail_assets(&resources).await.unwrap();
    assert_eq!(thumbnails.len(), 1);
    assert_eq!(thumbnails[0].id, asset.id);

    let on_page: Vec<_> = reads
        .values_of(&resources, MediaVisibility::All)
        .await
        .unwrap()
        .iter()
        .map(|row| row.id)
        .collect();
    assert_eq!(on_page, [named.id, link.id], "values by resource, then id");
    let pointing: Vec<_> = reads
        .values_pointing_at(&resources, MediaVisibility::All)
        .await
        .unwrap()
        .iter()
        .map(|row| row.id)
        .collect();
    assert_eq!(pointing, [link.id]);

    let mut titles: Vec<_> = reads
        .resources(&[first.resource.id, second.resource.id])
        .await
        .unwrap()
        .into_iter()
        .map(|row| (row.id, row.title))
        .collect();
    titles.sort();
    assert_eq!(
        titles,
        [
            (first.resource.id, Some("First".to_string())),
            (second.resource.id, None)
        ]
    );

    assert_eq!(
        reads.template_properties(&[template.id]).await.unwrap(),
        [(template.id, relation.id), (template.id, title.id)],
        "template properties in position order"
    );
});

on_both!(an_empty_id_list_reads_nothing, |pool| {
    let reads = RelationRepo::<Db>::new(pool);
    let no_items: [ItemId; 0] = [];
    let no_resources: [ResourceId; 0] = [];
    let no_sets: [ItemSetId; 0] = [];
    let no_templates: [TemplateId; 0] = [];
    assert!(reads.media_of_items(&no_items).await.unwrap().is_empty());
    assert!(
        reads
            .item_sets_of_items(&no_items)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(reads.sites_of_items(&no_items).await.unwrap().is_empty());
    assert!(reads.items(&no_items).await.unwrap().is_empty());
    assert!(reads.item_sets(&no_sets).await.unwrap().is_empty());
    assert!(
        reads
            .media(&[], MediaVisibility::All)
            .await
            .unwrap()
            .is_empty()
    );
    let counts = reads.media_counts_of_items(&no_items, MediaVisibility::All);
    assert!(counts.await.unwrap().is_empty());
    let first = reads.first_media_of_items(&no_items, MediaVisibility::All);
    assert!(first.await.unwrap().is_empty());
    assert!(reads.first_items(&no_sets).await.unwrap().is_empty());
    assert!(
        reads
            .thumbnail_assets(&no_resources)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        reads
            .values_of(&no_resources, MediaVisibility::All)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        reads
            .values_pointing_at(&no_resources, MediaVisibility::All)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(reads.resources(&no_resources).await.unwrap().is_empty());
    assert!(
        reads
            .template_properties(&no_templates)
            .await
            .unwrap()
            .is_empty()
    );
});

// The public site asks for the titles of every resource a browse filters, so the id list is as
// long as the collection, past what one statement may bind (32766 on SQLite, 65535 on MySQL).
on_both!(
    hidden_titles_answers_an_id_list_longer_than_one_statement_binds,
    |pool| {
        let vocabulary = VocabularyRepo::<Db>::new(pool)
            .create(&NewVocabulary {
                owner_id: None,
                namespace_uri: "http://purl.org/dc/terms/".into(),
                prefix: "dcterms".into(),
                label: "Dublin Core".into(),
                comment: None,
            })
            .await
            .unwrap();
        let title = PropertyRepo::<Db>::new(pool)
            .create(&NewProperty {
                owner_id: None,
                vocabulary_id: vocabulary.id,
                local_name: "title".into(),
                label: "Title".into(),
                comment: None,
            })
            .await
            .unwrap();
        let item = ItemRepo::<Db>::new(pool)
            .create(&NewItem {
                resource: NewResource {
                    title: Some("Hiddentitle".into()),
                    is_public: true,
                    ..NewResource::default()
                },
                primary_media_id: None,
            })
            .await
            .unwrap();
        let values = ValueRepo::<Db>::new(pool);
        for (text, is_public) in [("Hiddentitle", false), ("Shown title", true)] {
            values
                .create(
                    &ValueContent {
                        is_public,
                        ..ValueContent::literal(title.id, text)
                    }
                    .on(item.resource.id),
                )
                .await
                .unwrap();
        }

        let mut ids: Vec<ResourceId> = (1_000_000..1_070_000).map(ResourceId).collect();
        ids.push(item.resource.id);
        let shown = RelationRepo::<Db>::new(pool)
            .hidden_titles(&ids, MediaVisibility::Actor(None))
            .await
            .unwrap();
        assert_eq!(
            shown,
            vec![(item.resource.id, Some("Shown title".to_string()))]
        );
    }
);

on_both!(the_records_of_a_long_list_of_ids_are_read, |pool| {
    let items = ItemRepo::<Db>::new(pool);
    let first = items.create(&NewItem::default()).await.unwrap().id();
    let last = items.create(&NewItem::default()).await.unwrap().id();

    let mut ids = vec![ResourceId(first.0)];
    ids.extend((1_000_000..1_002_500).map(ResourceId));
    ids.push(ResourceId(last.0));
    let read: Vec<_> = RelationRepo::<Db>::new(pool)
        .visible_resources(&ids, MediaVisibility::All)
        .await
        .unwrap()
        .iter()
        .map(|row| row.id)
        .collect();
    assert_eq!(read, [ResourceId(first.0), ResourceId(last.0)]);
});

on_both!(every_membership_is_read_private_sets_included, |pool| {
    let items = ItemRepo::<Db>::new(pool);
    let sets = ItemSetRepo::<Db>::new(pool);
    let reads = RelationRepo::<Db>::new(pool);
    assert!(reads.item_set_pairs().await.unwrap().is_empty());

    let first = items.create(&NewItem::default()).await.unwrap().id();
    let second = items.create(&NewItem::default()).await.unwrap().id();
    items.create(&NewItem::default()).await.unwrap();
    let open = sets.create(&NewItemSet::default()).await.unwrap().id();
    let hidden = sets
        .create(&NewItemSet {
            resource: NewResource {
                is_public: false,
                ..NewResource::default()
            },
            ..NewItemSet::default()
        })
        .await
        .unwrap()
        .id();
    for (item, set) in [(second, hidden), (first, hidden), (first, open)] {
        items.add_to_item_set(item, set).await.unwrap();
    }

    assert_eq!(
        reads.item_set_pairs().await.unwrap(),
        [(first, open), (first, hidden), (second, hidden)],
        "by item then item set, without the item that is in no set"
    );
});

on_both!(
    the_first_media_of_an_item_is_the_first_the_caller_may_see,
    |pool| {
        let owner = UserRepo::<Db>::new(pool)
            .create(&NewUser {
                email: "owner@example.org".into(),
                name: "Owner".into(),
                password_hash: None,
                role: "author".into(),
                is_active: true,
                created: None,
            })
            .await
            .unwrap()
            .id;
        // The files of each item: position, public, owned.
        let files: [&[(Option<i64>, bool, bool)]; 4] = [
            &[
                (Some(3), true, false),
                (Some(1), false, true),
                (Some(2), true, false),
            ],
            // No position stands first, and the lower id decides a tie.
            &[
                (Some(1), true, false),
                (None, true, false),
                (None, true, false),
            ],
            &[(Some(1), false, false)],
            &[],
        ];
        let mut items = Vec::new();
        let mut made: Vec<Vec<MediaId>> = Vec::new();
        for files in files {
            let item = ItemRepo::<Db>::new(pool)
                .create(&NewItem::default())
                .await
                .unwrap()
                .id();
            items.push(item);
            let mut ids = Vec::new();
            for (position, is_public, owned) in files {
                ids.push(
                    MediaRepo::<Db>::new(pool)
                        .create(&NewMedia {
                            resource: NewResource {
                                is_public: *is_public,
                                owner_id: owned.then_some(owner),
                                ..NewResource::default()
                            },
                            item_id: item,
                            ingester: "upload".into(),
                            renderer: "file".into(),
                            data: None,
                            source: None,
                            media_type: None,
                            storage_id: None,
                            extension: None,
                            sha256: None,
                            size: None,
                            has_original: false,
                            has_thumbnails: false,
                            position: *position,
                            lang: None,
                            alt_text: None,
                        })
                        .await
                        .unwrap()
                        .id(),
                );
            }
            made.push(ids);
        }
        let relations = RelationRepo::<Db>::new(pool);
        for (visibility, want, files_seen) in [
            (
                MediaVisibility::All,
                vec![made[0][1], made[1][1], made[2][0]],
                [Some(3), Some(3), Some(1)],
            ),
            (
                MediaVisibility::Actor(Some(owner)),
                vec![made[0][1], made[1][1]],
                [Some(3), Some(3), None],
            ),
            (
                MediaVisibility::Actor(None),
                vec![made[0][2], made[1][1]],
                [Some(2), Some(3), None],
            ),
        ] {
            let mut found: Vec<MediaId> = relations
                .first_media_of_items(&items, visibility)
                .await
                .unwrap()
                .iter()
                .map(omeka_db::rows::MediaRow::id)
                .collect();
            found.sort_unstable();
            let mut want = want;
            want.sort_unstable();
            assert_eq!(found, want, "{visibility:?}");

            let counts = relations.media_counts_of_items(&items, visibility).await;
            let counts: HashMap<ItemId, usize> = counts.unwrap().into_iter().collect();
            let counts = items[..3].iter().map(|item| counts.get(item).copied());
            assert_eq!(counts.collect::<Vec<_>>(), files_seen, "{visibility:?}");
        }
    }
);

on_both!(items_and_media_are_read_from_a_long_list_of_ids, |pool| {
    let items = ItemRepo::<Db>::new(pool);
    let reads = RelationRepo::<Db>::new(pool);
    let first = items.create(&NewItem::default()).await.unwrap().id();
    let last = items.create(&NewItem::default()).await.unwrap().id();
    let file = MediaRepo::<Db>::new(pool)
        .create(&NewMedia {
            item_id: first,
            ingester: "html".into(),
            renderer: "html".into(),
            ..NewMedia::default()
        })
        .await
        .unwrap()
        .id();

    let mut ids = vec![first];
    ids.extend((1_000_000..1_070_000).map(ItemId));
    ids.push(last);
    let read: Vec<_> = reads.items(&ids).await.unwrap();
    assert_eq!(
        read.iter().map(|row| row.id()).collect::<Vec<_>>(),
        [first, last]
    );

    let mut ids: Vec<MediaId> = (1_000_000..1_070_000).map(MediaId).collect();
    ids.push(file);
    let read = reads.media(&ids, MediaVisibility::All).await.unwrap();
    assert_eq!(read.iter().map(|row| row.id()).collect::<Vec<_>>(), [file]);
});
