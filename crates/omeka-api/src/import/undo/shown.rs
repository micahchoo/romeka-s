//! What the site pages show, which an undo keeps.
//!
//! A block of upstream names what it shows in an attachment row. A block of this product (a gallery,
//! a map, a hero) names it in its settings, which only the blocks themselves can read. No index
//! finds a record there, so all settings are read once, and again after a save of a page. A block
//! that shows what a search finds names no record.

use std::collections::HashSet;

use omeka_core::site::RomkaCarrier;
use omeka_db::Backend;
use omeka_db::DbError;
use omeka_db::repos::ImportTouchRepo;
use omeka_db::rows::ImportTarget;
use omeka_site::blocks::romeka::{self, ItemSelection};
use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Pool, Type};

#[derive(Default)]
pub(super) struct Shown {
    /// The blocks the sets were read from, `None` before the first read.
    blocks: Option<(i64, i64)>,
    items: HashSet<u64>,
    media: HashSet<u64>,
}

impl Shown {
    pub async fn shows<DB>(
        &mut self,
        pool: &Pool<DB>,
        target: ImportTarget,
    ) -> Result<bool, DbError>
    where
        DB: Backend,
        for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
        for<'q> DB::Arguments<'q>: IntoArguments<'q, DB>,
        usize: ColumnIndex<DB::Row>,
        for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
        for<'x> String: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
        for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
    {
        let reads = ImportTouchRepo::<DB>::new(pool);
        // Before the settings, so that a save between the two makes the next read a new one.
        let blocks = Some(reads.blocks_now().await?);
        if self.blocks != blocks {
            self.read(&reads.blocks_with_settings().await?);
            self.blocks = blocks;
        }
        let named = match target {
            ImportTarget::Item(id) => self.items.contains(&id.0),
            ImportTarget::Media(id) => self.media.contains(&id.0),
            _ => false,
        };
        Ok(named || reads.is_attached(target).await?)
    }

    fn read(&mut self, blocks: &[(String, String)]) {
        self.items.clear();
        self.media.clear();
        for (layout, layout_data) in blocks {
            let Some(carrier) = serde_json::from_str::<serde_json::Value>(layout_data)
                .ok()
                .and_then(|data| data.get("romeka").and_then(RomkaCarrier::parse))
            else {
                continue;
            };
            let media = romeka::media_refs(layout, &carrier);
            self.media.extend(media.iter().map(|id| id.get()));
            if let Some(ItemSelection::Picked(items)) = romeka::items(&carrier) {
                self.items.extend(items.iter().map(|id| id.get()));
            }
        }
    }
}
