//! The blocks of many pages and their attachments, on SQLite and, with the `mysql` feature, on MySQL
//! and MariaDB.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;
mod import_db;

use import_db::on_both;
use omeka_db::ids::PageId;
use omeka_db::repos::{SiteBlockAttachmentRepo, SiteRepo};
use omeka_db::rows::{NewSite, NewSiteBlock, NewSiteBlockAttachment, NewSitePage};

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
