//! `FulltextRepo::delete_gone`, the first step of a rebuild of the search index: the rows of
//! records that are gone leave it, and no other row does. The test runs on SQLite and, with the
//! `mysql` feature, on MySQL.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;

use import_db::on_both;
use omeka_db::ids::ResourceId;
use omeka_db::repos::{FulltextRepo, ItemRepo, ItemSetRepo, MediaRepo, SiteRepo};
use omeka_db::rows::{FulltextSearchRow, NewItem, NewItemSet, NewMedia, NewSite, NewSitePage};

on_both!(
    only_the_rows_of_records_that_are_gone_leave_the_index,
    |pool| {
        let item = ItemRepo::<Db>::new(pool)
            .create(&NewItem::default())
            .await
            .unwrap()
            .id();
        let set = ItemSetRepo::<Db>::new(pool)
            .create(&NewItemSet::default())
            .await
            .unwrap()
            .id();
        let media = MediaRepo::<Db>::new(pool)
            .create(&NewMedia {
                item_id: item,
                ingester: "upload".to_string(),
                renderer: "file".to_string(),
                ..NewMedia::default()
            })
            .await
            .unwrap()
            .id();
        let sites = SiteRepo::<Db>::new(pool);
        let site = sites
            .create(&NewSite {
                slug: "ours".to_string(),
                theme: "default".to_string(),
                title: "Ours".to_string(),
                ..NewSite::default()
            })
            .await
            .unwrap();
        let page = sites
            .add_page(&NewSitePage {
                site_id: site.id,
                slug: "about".to_string(),
                title: "About".to_string(),
                ..NewSitePage::default()
            })
            .await
            .unwrap()
            .id;
        let index = FulltextRepo::<Db>::new(pool);
        let kept = [
            (set.0, "item_sets"),
            (item.0, "items"),
            (media.0, "media"),
            (page.0, "site_pages"),
        ];
        // An id that another kind has, an id that nothing has, and a kind of a module.
        let gone = [
            (item.0, "media"),
            (999, "items"),
            (999, "site_pages"),
            (item.0, "mappings"),
        ];
        for (id, resource) in kept.into_iter().chain(gone) {
            index
                .save(&FulltextSearchRow {
                    id: ResourceId(id),
                    resource: resource.to_string(),
                    owner_id: None,
                    is_public: true,
                    title: Some("harbour".to_string()),
                    text: None,
                })
                .await
                .unwrap();
        }

        assert_eq!(index.delete_gone().await.unwrap(), 4);

        let left = index.list().await.unwrap();
        let left: Vec<_> = left
            .iter()
            .map(|row| (row.id.0, row.resource.as_str()))
            .collect();
        assert_eq!(left, kept);
    }
);
