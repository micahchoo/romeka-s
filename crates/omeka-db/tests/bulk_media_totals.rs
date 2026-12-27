//! What a bulk delete's preview says about media: how many the items hold and the bytes of their
//! originals. Every test runs on SQLite and, with the `mysql` feature, on MySQL.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;

use import_db::on_both;
use omeka_db::ids::ItemId;
use omeka_db::repos::{BulkRepo, ItemRepo, MediaRepo};
use omeka_db::rows::{NewItem, NewMedia};

on_both!(
    the_media_of_the_items_are_counted_and_their_sizes_summed,
    |pool| {
        let mut items = Vec::new();
        for sizes in [
            &[Some(6_000_000_000_000), Some(5_000_000_000_000), None][..],
            &[None],
            &[],
            &[Some(7)],
        ] {
            let item = ItemRepo::<Db>::new(pool)
                .create(&NewItem::default())
                .await
                .unwrap()
                .id();
            for size in sizes {
                MediaRepo::<Db>::new(pool)
                    .create(&NewMedia {
                        item_id: item,
                        ingester: "upload".to_string(),
                        renderer: "file".to_string(),
                        size: *size,
                        ..NewMedia::default()
                    })
                    .await
                    .unwrap();
            }
            items.push(item);
        }
        let bulk = BulkRepo::<Db>::new(pool);
        let totals = async |items: &[ItemId]| bulk.media_totals(items).await.unwrap();

        assert_eq!(totals(&items[..1]).await, (3, 11_000_000_000_000));
        assert_eq!(totals(&items[1..2]).await, (1, 0), "no size recorded");
        assert_eq!(totals(&items[2..3]).await, (0, 0), "no media");
        assert_eq!(totals(&[]).await, (0, 0), "no items");
        // More items than one statement names, with media in the first and in the last of them.
        let mut many = vec![items[0]];
        many.extend((1..=600).map(|n| ItemId(items[3].0 + n)));
        many.push(items[3]);
        assert_eq!(totals(&many).await, (4, 11_000_000_000_007));
    }
);
