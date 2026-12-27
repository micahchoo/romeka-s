//! A list of classes or templates keeps the resources of any of them, and `in_sites` reads an item
//! set's sites. On SQLite and, with the `mysql` feature and `ROMEKA_MYSQL_URL`, on MySQL.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;

use import_db::on_both;
use omeka_db::ids::{ClassId, TemplateId};
use omeka_db::repos::{
    ClassRepo, ItemFilter, ItemRepo, ItemSetFilter, ItemSetRepo, MediaFilter, MediaRepo, Paging,
    QueryFilter, SiteRepo, TemplateRepo, VocabularyRepo,
};
use omeka_db::rows::{
    NewClass, NewItem, NewItemSet, NewMedia, NewResource, NewSite, NewTemplate, NewVocabulary,
};

on_both!(a_list_keeps_the_resources_of_any_of_its_ids, |pool| {
    let vocabulary = VocabularyRepo::<Db>::new(pool)
        .create(&NewVocabulary {
            owner_id: None,
            namespace_uri: "http://example.org/kinds/".to_string(),
            prefix: "kinds".to_string(),
            label: "Kinds".to_string(),
            comment: None,
        })
        .await
        .unwrap()
        .id;
    let mut kinds: Vec<(ClassId, TemplateId)> = Vec::new();
    for name in ["Letter", "Book", "Map"] {
        let class = NewClass {
            owner_id: None,
            vocabulary_id: vocabulary,
            local_name: name.to_string(),
            label: name.to_string(),
            comment: None,
        };
        let template = NewTemplate {
            label: name.to_string(),
            owner_id: None,
            resource_class_id: None,
            title_property_id: None,
            description_property_id: None,
        };
        kinds.push((
            ClassRepo::<Db>::new(pool).create(&class).await.unwrap().id,
            TemplateRepo::<Db>::new(pool)
                .create(&template)
                .await
                .unwrap()
                .id,
        ));
    }
    // One item, set and media of each kind, then one of none.
    for kind in kinds.iter().copied().map(Some).chain([None]) {
        let resource = NewResource {
            resource_class_id: kind.map(|(class, _)| class),
            resource_template_id: kind.map(|(_, template)| template),
            ..NewResource::default()
        };
        let item = NewItem {
            resource: resource.clone(),
            primary_media_id: None,
        };
        let item = ItemRepo::<Db>::new(pool).create(&item).await.unwrap().id();
        let set = NewItemSet {
            resource: resource.clone(),
            is_open: true,
        };
        ItemSetRepo::<Db>::new(pool).create(&set).await.unwrap();
        let media = NewMedia {
            resource,
            item_id: item,
            ingester: "html".to_string(),
            renderer: "html".to_string(),
            ..NewMedia::default()
        };
        MediaRepo::<Db>::new(pool).create(&media).await.unwrap();
    }

    let paging = Paging::default();
    for (wanted, count) in [(&kinds[..0], 4), (&kinds[..1], 1), (&kinds[..2], 2)] {
        let classes: Vec<ClassId> = wanted.iter().map(|(class, _)| *class).collect();
        let templates: Vec<TemplateId> = wanted.iter().map(|(_, template)| *template).collect();
        for (classes, templates) in [
            (classes.clone(), Vec::new()),
            (Vec::new(), templates.clone()),
            (classes, templates),
        ] {
            let items = ItemFilter {
                resource_class_ids: classes.clone(),
                resource_template_ids: templates.clone(),
                ..ItemFilter::default()
            };
            let items = ItemRepo::<Db>::new(pool).list(&items, &paging).await;
            assert_eq!(items.unwrap().len(), count, "{classes:?} {templates:?}");
            let sets = ItemSetFilter {
                resource_class_ids: classes.clone(),
                resource_template_ids: templates.clone(),
                ..ItemSetFilter::default()
            };
            let sets = ItemSetRepo::<Db>::new(pool).list(&sets, &paging).await;
            assert_eq!(sets.unwrap().len(), count, "{classes:?} {templates:?}");
            let media = MediaFilter {
                resource_class_ids: classes.clone(),
                resource_template_ids: templates.clone(),
                ..MediaFilter::default()
            };
            let media = MediaRepo::<Db>::new(pool).list(&media, &paging).await;
            assert_eq!(media.unwrap().len(), count, "{classes:?} {templates:?}");
        }
    }
});

on_both!(in_sites_reads_the_sites_of_an_item_set, |pool| {
    let sets = ItemSetRepo::<Db>::new(pool);
    let shown = sets.create(&NewItemSet::default()).await.unwrap().id();
    let loose = sets.create(&NewItemSet::default()).await.unwrap().id();
    let site = NewSite {
        slug: "museum".to_string(),
        theme: "default".to_string(),
        title: "Museum".to_string(),
        ..NewSite::default()
    };
    let sites = SiteRepo::<Db>::new(pool);
    let site = sites.create(&site).await.unwrap().id;
    sites.add_item_set(site, shown, Some(1)).await.unwrap();
    for (in_sites, wanted) in [(true, shown), (false, loose)] {
        let query = QueryFilter {
            in_sites: Some(in_sites),
            ..QueryFilter::default()
        };
        let found = sets
            .list_filtered(&ItemSetFilter::default(), &query, &Paging::default())
            .await
            .unwrap();
        let found: Vec<_> = found.iter().map(|row| row.id()).collect();
        assert_eq!(found, [wanted], "in_sites {in_sites}");
    }
});
