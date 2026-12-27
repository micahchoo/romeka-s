//! The blocks of many pages and their attachments, on SQLite and, with the `mysql` feature, on MySQL
//! and MariaDB.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;

use import_db::on_both;
use omeka_db::ids::PageId;
use omeka_db::repos::{PageVersionRepo, SiteBlockAttachmentRepo, SiteRepo};
use omeka_db::rows::{
    NewPageAttachment, NewPageBlock, NewSite, NewSiteBlock, NewSiteBlockAttachment, NewSitePage,
    PageCreate,
};

on_both!(many_pages_read_as_each_page_alone, |pool| {
    let sites = SiteRepo::<Db>::new(pool);
    let attachments = SiteBlockAttachmentRepo::<Db>::new(pool);
    let site = sites
        .create(&NewSite {
            slug: "museum".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let mut pages = Vec::new();
    for slug in ["first", "unasked", "bare", "last"] {
        let new = NewSitePage {
            site_id: site.id,
            slug: slug.into(),
            ..Default::default()
        };
        pages.push(sites.add_page(&new).await.unwrap().id);
    }
    // Later rows lead, and equal positions fall back to the id.
    for page_id in [pages[3], pages[0], pages[1]] {
        for position in [2, 1, 1] {
            let new = NewSiteBlock {
                page_id,
                layout: "media".into(),
                data: serde_json::json!({}),
                layout_data: None,
                position,
            };
            let block_id = sites.add_block(&new).await.unwrap().id;
            for position in [2, 1, 1] {
                let new = NewSiteBlockAttachment {
                    block_id,
                    item_id: None,
                    media_id: None,
                    caption: String::new(),
                    position,
                };
                attachments.create(&new).await.unwrap();
            }
        }
    }

    // More ids than one statement takes, with a page at each end.
    let gone = (0..1000).map(|id| PageId(1_000_000 + id));
    let mut asked = vec![pages[0], pages[2]];
    asked.extend(gone);
    asked.push(pages[3]);
    let mut blocks = Vec::new();
    let mut attached = Vec::new();
    for page in [pages[0], pages[3]] {
        for block in sites.list_blocks(page).await.unwrap() {
            attached.extend(attachments.list_for_block(block.id).await.unwrap());
            blocks.push(block);
        }
    }
    assert_eq!((blocks.len(), attached.len()), (6, 18));
    assert_eq!(sites.blocks_of_pages(&asked).await.unwrap(), blocks);
    let mut read = attachments.list_for_pages(&asked).await.unwrap();
    attached.sort_by_key(|row| (row.block_id, row.position, row.id));
    read.sort_by_key(|row| row.block_id);
    assert_eq!(read, attached);

    assert_eq!(sites.blocks_of_pages(&[]).await.unwrap(), []);
    assert_eq!(attachments.list_for_pages(&[]).await.unwrap(), []);
});

on_both!(each_block_keeps_its_attachments_in_order, |pool| {
    let sites = SiteRepo::<Db>::new(pool);
    let new = NewSite {
        slug: "museum".into(),
        ..Default::default()
    };
    let site_id = sites.create(&new).await.unwrap().id;
    // Together more rows than one statement inserts, and a block starts inside a statement.
    let captions = |block: usize, count: usize| -> Vec<String> {
        (1..=count).map(|n| format!("{block} \\ '{n}' ?")).collect()
    };
    let wanted = [captions(1, 150), captions(2, 0), captions(3, 120)];
    let blocks: Vec<NewPageBlock> = wanted
        .iter()
        .map(|captions| NewPageBlock {
            layout: "media".into(),
            data: serde_json::json!({}),
            layout_data: None,
            attachments: captions
                .iter()
                .map(|caption| NewPageAttachment {
                    item_id: None,
                    media_id: None,
                    caption: caption.clone(),
                })
                .collect(),
        })
        .collect();
    let page = PageVersionRepo::<Db>::new(pool)
        .create(
            &PageCreate {
                page: &NewSitePage {
                    site_id,
                    slug: "long".into(),
                    ..Default::default()
                },
                blocks: &blocks,
                user: None,
            },
            &|_| Ok(serde_json::json!({})),
        )
        .await
        .unwrap();

    let attachments = SiteBlockAttachmentRepo::<Db>::new(pool);
    let stored = sites.list_blocks(page.id).await.unwrap();
    assert_eq!(stored.len(), wanted.len());
    for (block, wanted) in stored.iter().zip(&wanted) {
        let rows = attachments.list_for_block(block.id).await.unwrap();
        let read: Vec<(i64, &str)> = rows
            .iter()
            .map(|row| (row.position, row.caption.as_str()))
            .collect();
        let wanted: Vec<(i64, &str)> = (1..).zip(wanted.iter().map(String::as_str)).collect();
        assert_eq!(read, wanted);
    }
});
