//! `fulltext_search`: the MATCH queries and the write-path upsert and delete.
//!
//! Upstream `Module::searchFulltext` filters a resource list with
//! `MATCH(fulltext_search.title, fulltext_search.text) AGAINST (?)` and keeps rows whose score is
//! above zero (`application/Module.php`). MySQL runs that statement as written. SQLite has no
//! `MATCH` operator over a plain table, so its migration mirrors `fulltext_search` into the FTS5
//! virtual table `fulltext_search_fts`, keeps it in sync with triggers, and this module queries
//! that. The statement and the score direction per backend come from [`Backend`]; the write path
//! and the row shape are shared.
//!
//! `FulltextSearch::save` and `::delete` are the write half
//! (`application/src/Stdlib/FulltextSearch.php`). `Module::saveFulltext` calls `save` after a
//! create or update and `deleteFulltext` after a delete. [`FulltextRepo::index`] and
//! [`FulltextRepo::index_page`] build the row and save it.

use std::collections::BTreeMap;

use sqlx::{ColumnIndex, Decode, Encode, Executor, IntoArguments, Pool, Sqlite, Type};

use crate::DbError;
use crate::backend::Backend;
use crate::fulltext::collect_strings;
use crate::ids::{PageId, ResourceId};
use crate::repos::media_item::{Rows, bind_item_seen};
use crate::repos::query::push_row_visibility;
use crate::repos::run_again::Runs;
use crate::repos::{ImportWrites, MediaVisibility, Statement, bind_id};
use crate::rows::{FulltextSearchRow, ImportResource, SiteBlockRow, SitePageRow, SiteRow};

/// One index match: the resource id and its relevance score.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FulltextMatch {
    pub id: ResourceId,
    /// Higher is a better match, the direction MySQL's `MATCH` score runs in.
    pub score: f64,
}

/// Whether a query holds a word, which is what MySQL's `AGAINST` and FTS5 both need to match
/// anything.
pub fn has_word(needle: &str) -> bool {
    needle
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| !word.is_empty())
}

/// The FTS5 `MATCH` expression for a user query.
///
/// MySQL's natural-language mode splits the query on non-word characters and matches a row that
/// contains any of the words. FTS5 reads `MATCH` as a query expression, where a bare `"`, `*`, `-`
/// or `OR` changes or breaks the query, so every word is quoted and the words are joined with `OR`
/// to keep the any-word membership MySQL gives. MySQL binds the query unchanged, so this function
/// is the SQLite spelling of the same parameter.
///
/// `None` when the query holds no word, which matches nothing either way. Ranking still differs
/// from MySQL (`innodb_ft_min_token_size` drops short words there and FTS5 keeps them);
/// `DESIGN.md` excludes ranking particulars from differential matching.
pub fn match_expression(needle: &str) -> Option<String> {
    let words: Vec<String> = needle
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| format!("\"{}\"", word.replace('"', "\"\"")))
        .collect();
    if words.is_empty() {
        None
    } else {
        Some(words.join(" OR "))
    }
}

/// `fulltext_search` rows.
pub struct FulltextRepo<'a, DB: Backend = Sqlite> {
    pool: &'a Pool<DB>,
}

impl<'a, DB: Backend> FulltextRepo<'a, DB>
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    DB::Arguments: IntoArguments<DB>,
    usize: ColumnIndex<DB::Row>,
    for<'x> i64: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<i64>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> bool: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> String: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Option<String>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> Vec<u8>: Decode<'x, DB> + Type<DB>,
    for<'x> Option<Vec<u8>>: Decode<'x, DB> + Encode<'x, DB> + Type<DB>,
    for<'x> &'x str: Encode<'x, DB> + Type<DB> + ColumnIndex<DB::Row>,
    for<'x> f64: Decode<'x, DB> + Type<DB>,
{
    pub fn new(pool: &'a Pool<DB>) -> Self {
        Self { pool }
    }

    /// The records of one resource name that match `needle` for a caller, best first: those whose
    /// index row holds one of its words, and those that link to a record whose title does.
    ///
    /// `Module::searchFulltext` inner-joins the table and keeps rows whose score is above zero, so
    /// a row with no matching word is absent rather than present with a zero score.
    ///
    /// A row does not hold the titles of the records it links to, as upstream's does. They are read
    /// here instead, as they are now and only from a linked record that `visibility` may open, so a
    /// change of one record writes no row of another. Whether the caller may open the hits is for
    /// the caller to ask.
    pub async fn search(
        &self,
        resource: &str,
        needle: &str,
        visibility: MediaVisibility,
    ) -> Result<Vec<FulltextMatch>, DbError> {
        let Some(parameter) = DB::fulltext_needle(needle) else {
            return Ok(Vec::new());
        };
        let rows: Vec<(i64, f64)> = sqlx::query_as::<DB, (i64, f64)>(DB::fulltext_select())
            .bind(parameter)
            .bind(resource)
            .fetch_all(self.pool)
            .await?;
        let mut scores: BTreeMap<i64, f64> = rows
            .into_iter()
            .map(|(id, raw)| (id, DB::fulltext_score(raw)))
            .collect();
        if let Some(statement) = linking_statement::<DB>(resource, needle, visibility)? {
            let (sql, arguments) = statement.into_parts();
            let linking: Vec<(i64, f64)> = sqlx::query_as_with::<DB, _, _>(sql, arguments)
                .fetch_all(self.pool)
                .await?;
            for (id, score) in linking {
                *scores.entry(id).or_default() += score;
            }
        }
        let mut matches = scores
            .into_iter()
            .map(|(id, score)| {
                let id = ResourceId(crate::repos::new_id(id)?);
                Ok(FulltextMatch { id, score })
            })
            .collect::<Result<Vec<_>, DbError>>()?;
        // Stable, so equal scores stay in id order.
        matches.sort_by(|a, b| b.score.total_cmp(&a.score));
        Ok(matches)
    }

    /// Write the row of an item, an item set or a media as it is stored now. A record that is
    /// gone gets none.
    ///
    /// The transaction locks the record before it reads it, as each save of a record does. So of two
    /// writes at the same moment the later one has read what the other stored.
    pub async fn index(&self, target: ImportResource) -> Result<(), DbError> {
        let mut runs = Runs::default();
        loop {
            match self.index_once(target).await {
                Err(error) => runs.again(error).await?,
                done => return done,
            }
        }
    }

    async fn index_once(&self, target: ImportResource) -> Result<(), DbError> {
        let mut tx = self.pool.begin_with(DB::begin_write()).await?;
        ImportWrites::<DB>::new(&mut tx).index_row(target).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Write the row of a site page: `SitePageAdapter::getFulltextOwner`, `::getFulltextIsPublic`,
    /// `::getFulltextTitle` and `::getFulltextText`. The page is public only when the page and its
    /// site are both public, and the owner is the site's owner. It locks the page as [`Self::index`]
    /// locks a record. `is_made` tells a block whose `data` was made from its settings and from
    /// records; its words are read from the settings alone.
    pub async fn index_page(
        &self,
        id: PageId,
        is_made: impl Fn(&SiteBlockRow) -> bool,
    ) -> Result<(), DbError> {
        let mut runs = Runs::default();
        loop {
            match self.index_page_once(id, &is_made).await {
                Err(error) => runs.again(error).await?,
                done => return done,
            }
        }
    }

    async fn index_page_once(
        &self,
        id: PageId,
        is_made: impl Fn(&SiteBlockRow) -> bool,
    ) -> Result<(), DbError> {
        let mut tx = self.pool.begin_with(DB::begin_write()).await?;
        let lock = format!("SELECT * FROM site_page WHERE id = ?{}", DB::for_update());
        let page = sqlx::query(sqlx::AssertSqlSafe(lock))
            .bind(bind_id(id))
            .fetch_optional(&mut *tx)
            .await?;
        let Some(page) = page else {
            return Ok(());
        };
        let page = SitePageRow::from_db_row::<DB>(&page)?;
        let site = sqlx::query("SELECT * FROM site WHERE id = ?")
            .bind(bind_id(page.site_id))
            .fetch_optional(&mut *tx)
            .await?;
        let Some(site) = site else {
            return Ok(());
        };
        let site = SiteRow::from_db_row::<DB>(&site)?;
        let blocks =
            sqlx::query("SELECT * FROM site_page_block WHERE page_id = ? ORDER BY position, id")
                .bind(bind_id(id))
                .fetch_all(&mut *tx)
                .await?;
        let mut texts = Vec::new();
        for block in &blocks {
            let block = SiteBlockRow::from_db_row::<DB>(block)?;
            // `SitePageAdapter::getFulltextText` asks each layout for its text. The layouts live
            // in `omeka-site`, so the port reads every string in the stored `data` and strips
            // markup, which reaches the same words for the text-bearing layouts (html, media
            // caption, table of contents).
            if !is_made(&block) {
                collect_strings(&block.data, &mut texts);
            }
            if let Some(layout_data) = &block.layout_data {
                collect_strings(layout_data, &mut texts);
            }
        }
        let row = FulltextSearchRow {
            id: ResourceId(id.0),
            resource: "site_pages".to_string(),
            owner_id: site.owner_id,
            is_public: page.is_public && site.is_public,
            title: Some(page.title),
            text: Some(texts.join("\n")),
        };
        Self::save_on(&mut tx, &row).await?;
        tx.commit().await?;
        Ok(())
    }

    /// `FulltextSearch::save`: insert or overwrite the row for one resource.
    pub async fn save(&self, row: &FulltextSearchRow) -> Result<(), DbError> {
        let mut conn = self.pool.acquire().await?;
        Self::save_on(&mut conn, row).await
    }

    async fn save_on(conn: &mut DB::Connection, row: &FulltextSearchRow) -> Result<(), DbError> {
        sqlx::query(DB::upsert_fulltext_search())
            .bind(bind_id(row.id))
            .bind(&row.resource)
            .bind(crate::repos::bind_opt_id(row.owner_id))
            .bind(row.is_public)
            .bind(&row.title)
            .bind(&row.text)
            .execute(conn)
            .await?;
        Ok(())
    }

    /// `FulltextSearch::delete`: drop the row for one resource.
    pub async fn delete(&self, id: ResourceId, resource: &str) -> Result<bool, DbError> {
        let done = sqlx::query("DELETE FROM fulltext_search WHERE id = ? AND resource = ?")
            .bind(bind_id(id))
            .bind(resource)
            .execute(self.pool)
            .await?;
        Ok(DB::rows_affected(&done) > 0)
    }

    /// Every index row, by resource name then id.
    pub async fn list(&self) -> Result<Vec<FulltextSearchRow>, DbError> {
        let rows = sqlx::query::<DB>("SELECT * FROM fulltext_search ORDER BY resource, id")
            .fetch_all(self.pool)
            .await?;
        rows.iter()
            .map(FulltextSearchRow::from_db_row::<DB>)
            .collect()
    }

    /// Drop the rows that index nothing any more: those of a record or a page that is gone, and
    /// those of a kind this server does not search. Answers how many went.
    pub async fn delete_gone(&self) -> Result<u64, DbError> {
        let done = sqlx::query(
            "DELETE FROM fulltext_search WHERE NOT (
                 (resource = 'items'
                  AND EXISTS (SELECT 1 FROM item WHERE item.id = fulltext_search.id))
              OR (resource = 'item_sets'
                  AND EXISTS (SELECT 1 FROM item_set WHERE item_set.id = fulltext_search.id))
              OR (resource = 'media'
                  AND EXISTS (SELECT 1 FROM media WHERE media.id = fulltext_search.id))
              OR (resource = 'site_pages'
                  AND EXISTS (SELECT 1 FROM site_page WHERE site_page.id = fulltext_search.id)))",
        )
        .execute(self.pool)
        .await?;
        Ok(DB::rows_affected(&done))
    }
}

/// The records of the kind `resource` that link to a record `visibility` may open whose title holds
/// a word of `needle`, each with its best score. `None` for a kind that links to none.
///
/// A link counts when it is public, on the record or on the note of one of its public values. An
/// item also has the links of its media that `visibility` may open, as its index row has their text.
fn linking_statement<DB: Backend>(
    resource: &str,
    needle: &str,
    visibility: MediaVisibility,
) -> Result<Option<Statement<DB>>, DbError>
where
    for<'x> i64: Encode<'x, DB> + Type<DB>,
    for<'x> String: Encode<'x, DB> + Type<DB>,
{
    let table = match resource {
        "items" => "item",
        "item_sets" => "item_set",
        "media" => "media",
        _ => return Ok(None),
    };
    let Some((named, words)) = DB::fulltext_named(needle) else {
        return Ok(None);
    };
    let mut statement = Statement::<DB>::new("");
    for (part, word) in named
        .split('?')
        .zip(words.into_iter().map(Some).chain([None]))
    {
        statement.push(part);
        if let Some(word) = word {
            statement.bind(word)?;
        }
    }
    // `CROSS JOIN` and the plus signs keep SQLite on the few named records.
    statement.push(
        ", link (id, score) AS (SELECT v.resource_id, named.score FROM named \
         CROSS JOIN resource linked ON linked.id = named.id \
         CROSS JOIN value v ON v.value_resource_id = named.id \
         WHERE +v.is_public = 1 AND v.type LIKE 'resource%'",
    );
    push_row_visibility(&mut statement, visibility, "+linked")?;
    bind_item_seen(&mut statement, visibility, "linked", Rows::Named)?;
    statement.push(
        "), holder (id, score) AS (SELECT id, score FROM link \
         UNION ALL SELECT noted.resource_id, link.score FROM link \
         CROSS JOIN value noted ON noted.value_annotation_id = link.id \
         WHERE +noted.is_public = 1) \
         SELECT id, MAX(score) FROM (SELECT holder.id, holder.score FROM holder \
         CROSS JOIN ",
    );
    statement.push(table).push(" kind ON kind.id = holder.id");
    if table == "item" {
        statement.push(
            " UNION ALL SELECT media.item_id, holder.score FROM holder \
             CROSS JOIN media ON media.id = holder.id \
             CROSS JOIN resource file ON file.id = media.id WHERE 1 = 1",
        );
        push_row_visibility(&mut statement, visibility, "+file")?;
    }
    statement.push(") hit GROUP BY id");
    Ok(Some(statement))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn match_expression_quotes_every_word() {
        assert_eq!(
            match_expression("oil canvas").as_deref(),
            Some("\"oil\" OR \"canvas\"")
        );
        assert_eq!(
            match_expression("d'Angelo").as_deref(),
            Some("\"d\" OR \"Angelo\"")
        );
        assert_eq!(
            match_expression("\"quoted\"").as_deref(),
            Some("\"quoted\"")
        );
        assert_eq!(
            match_expression("AND OR NEAR").as_deref(),
            Some("\"AND\" OR \"OR\" OR \"NEAR\"")
        );
    }

    #[test]
    fn match_expression_without_a_word_is_empty() {
        assert_eq!(match_expression("   "), None);
        assert_eq!(match_expression("!!! ***"), None);
    }

    #[test]
    fn a_word_test_matches_what_the_expression_keeps() {
        assert!(has_word("oil canvas"));
        assert!(has_word("d'Angelo"));
        assert!(!has_word("   "));
        assert!(!has_word("!!! ***"));
    }
}
