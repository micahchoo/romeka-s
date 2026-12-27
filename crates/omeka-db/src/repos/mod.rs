//! Repositories: the only place in the workspace where SQL lives.
//!
//! Each repository is generic over [`Backend`] and borrows a `Pool<DB>`. One implementation serves
//! SQLite and MySQL; the statements that cannot be shared come from the backend
//! ([`crate::backend`]). A caller that names no backend gets SQLite, so
//! `ItemRepo::new(&sqlite_pool)` is unchanged and `ItemRepo::<MySql>::new(&mysql_pool)` is the
//! MySQL repository.
//!
//! Repositories speak in row structs. List filters mirror the query parameters of the matching
//! upstream adapter (`application/src/Api/Adapter/*.php`); where an adapter filter needs a join or
//! full-text search the port leaves it to a later unit and says so in the repository's
//! documentation.
//!
//! Timestamp policy mirrors upstream `AbstractEntityAdapter::updateTimestamps`: a create writes the
//! same instant into `created` and `modified`, an update rewrites `modified`, and both ignore a
//! caller-supplied `modified`.

mod assets;
mod attachments;
mod bulk;
mod bulk_reads;
mod bulk_trash;
mod bulk_writes;
mod collation;
mod custom_vocabs;
mod database;
mod fulltext;
mod identifiers;
mod import_delete;
mod import_evidence;
mod import_index;
mod import_ledger;
mod import_lifecycle;
mod import_made;
mod import_state;
mod import_touched;
mod import_writes;
mod imports;
mod item_history;
mod item_saves;
mod item_sites;
mod jobs;
mod media;
mod media_annotations;
mod media_derivatives;
mod media_extents;
mod media_item;
mod modules;
mod own_notes;
mod page_versions;
mod passwords;
mod publications;
mod query;
mod record_saves;
mod relations;
mod request_keys;
mod resource_reads;
mod resources;
mod revisions;
mod rewrites;
mod run_again;
mod sessions;
mod settings;
mod site_saves;
mod sites;
mod templates;
mod terms;
mod trash_links;
mod trash_names;
mod trash_rows;
mod user_uploads;
mod users;
mod value_visibility;
mod values;
mod visible_counts;
mod vocabularies;
mod work_filters;

pub use assets::{AssetFilter, AssetOwner, AssetRepo};
pub use attachments::SiteBlockAttachmentRepo;
pub use bulk::{BulkRepo, DescribedItem, PREVIEW_LASTS, RunsOf, UndoCandidate};
pub use bulk_trash::{Trashed, Untrashed};
pub use collation::{compare_natural, compare_opt_text_ci, compare_text_ci};
pub use custom_vocabs::CustomVocabRepo;
pub use database::DatabaseRepo;
pub use fulltext::{FulltextMatch, FulltextRepo, has_word, match_expression};
pub use identifiers::IdentifierRepo;
pub use import_delete::{Deletion, Seen};
pub use import_evidence::{EntryRepo, UploadAdvance, UploadRepo};
pub use import_ledger::{BeforeImageRepo, ImportResourceRepo};
pub use import_lifecycle::{
    DEAD_AFTER, DIED, HEARTBEAT, HEARTBEAT_EVERY, INTERRUPTED, RESUMED, StartOutcome, resumed_of,
    stamp_now,
};
pub use import_touched::{ImportTouchRepo, Pointer, Presence, PropertyUsers};
pub use import_writes::ImportWrites;
pub use imports::{ImportRepo, PlanSave, Standing, Watch};
pub use item_history::ItemHistoryRepo;
pub use item_saves::{ItemSave, ItemWrite, Membership};
pub use item_sites::ItemSiteRepo;
pub use jobs::{JobFilter, JobRepo};
pub use media::{MediaFileOwner, MediaFilter, MediaPage, MediaRepo};
pub use media_annotations::{
    ChangeOutcome, Cue, FtsQuery, InsertOutcome, MediaAnnotationRepo, MediaAnnotationRow,
    MediaAnnotationWrite, RestoredCue, SearchScope, TrackOutcome, UndoOutcome,
};
pub use media_derivatives::MediaDerivativeRepo;
pub use media_extents::{ExtentRow, MediaExtentRepo};
pub use modules::ModuleRepo;
pub use page_versions::{KEPT_VERSIONS, PageVersionRepo, Snapshot};
pub use passwords::PasswordCreationRepo;
pub use publications::{NewPublicationVersion, PublicationRepo};
pub use query::{Joiner, MatchKind, MediaKindFilter, MediaVisibility, QueryFilter, ValueQuery};
pub use relations::RelationRepo;
pub use request_keys::RequestKeyRepo;
pub use resource_reads::{ItemPage, ItemWindow, ListOrder};
pub use resources::{
    ItemFilter, ItemRepo, ItemSetFilter, ItemSetRepo, ResourceRepo, SitePool, SortLabel,
};
pub use revisions::RevisionRepo;
pub use rewrites::ValueRewriteRepo;
pub use run_again::Runs;
pub use sessions::{NewPassword, SessionRepo};
pub use settings::{SettingRepo, SiteSettingRepo, UserSettingRepo};
pub use site_saves::SiteSave;
pub use sites::{SiteFilter, SiteRepo};
pub use templates::TemplateRepo;
pub use terms::{ClassTerm, PropertyTerm, TermRepo, TermScope};
pub use user_uploads::UserUploadRepo;
pub use users::{ApiKeyRepo, UserFilter, UserRepo};
pub use values::{SortValue, ValueRepo};
pub use visible_counts::{
    ClassCount, ClassCounted, FieldCount, FieldCounts, LinkCount, SetItemCount,
};
pub use vocabularies::{
    ClassFilter, ClassRepo, PropertyFilter, PropertyRepo, VocabularyFilter, VocabularyRepo,
};
pub use work_filters::{OthersChanges, WorkFilters};

use serde_json::Value;
use sqlx::query::Query;
use sqlx::{
    Arguments, AssertSqlSafe, Encode, Executor, IntoArguments, Pool, SqlSafeStr, SqlStr, Type,
};

use crate::DbError;
use crate::backend::Backend;

/// A list window: upstream's `page` and `per_page`, already turned into `LIMIT` and `OFFSET`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Paging {
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

impl Paging {
    pub fn new(limit: i64, offset: i64) -> Self {
        Self {
            limit: Some(limit),
            offset: Some(offset),
        }
    }
}

/// A statement under construction: the SQL text plus the values bound so far.
///
/// `sqlx::QueryBuilder` panics on a value it cannot encode; here that is a [`DbError`].
pub(crate) struct Statement<DB: Backend> {
    sql: String,
    arguments: DB::Arguments,
}

impl<DB: Backend> Statement<DB> {
    pub(crate) fn new(sql: &str) -> Self {
        Self {
            sql: sql.to_string(),
            arguments: DB::Arguments::default(),
        }
    }

    /// Append SQL text.
    pub(crate) fn push(&mut self, sql: &str) -> &mut Self {
        self.sql.push_str(sql);
        self
    }

    /// Append a `?` placeholder and the value it stands for.
    pub(crate) fn bind<'q, T>(&mut self, value: T) -> Result<&mut Self, DbError>
    where
        T: 'q + Encode<'q, DB> + Type<DB>,
    {
        self.sql.push('?');
        self.arguments.add(value).map_err(|error| DbError::Bind {
            reason: error.to_string(),
        })?;
        Ok(self)
    }

    /// The SQL text as built so far, for the unit tests.
    #[cfg(test)]
    pub(crate) fn sql(&self) -> &str {
        &self.sql
    }

    /// The finished statement, ready for [`fetch_all`].
    ///
    /// It vouches for the text, so what a person typed must come through [`Self::bind`] and never
    /// through [`Self::push`].
    pub(crate) fn into_parts(self) -> (SqlStr, DB::Arguments) {
        (AssertSqlSafe(self.sql).into_sql_str(), self.arguments)
    }
}

/// Bind a list window onto a statement.
///
/// An absent limit becomes the backend's "no limit" value: SQLite reads `-1`, MySQL has no such
/// value and gets a very large number.
pub(crate) fn push_paging<DB: Backend>(
    statement: &mut Statement<DB>,
    paging: &Paging,
) -> Result<(), DbError>
where
    for<'x> i64: Encode<'x, DB> + Type<DB>,
{
    statement.push(" LIMIT ");
    statement.bind(paging.limit.unwrap_or_else(DB::no_limit))?;
    statement.push(" OFFSET ");
    statement.bind(paging.offset.unwrap_or(0))?;
    Ok(())
}

/// Run a finished statement and return its raw rows.
///
/// The caller maps each row with the row struct's own `from_db_row`, which is the storage boundary.
pub(crate) async fn fetch_rows<DB>(
    sql: SqlStr,
    arguments: DB::Arguments,
    pool: &Pool<DB>,
) -> Result<Vec<DB::Row>, DbError>
where
    DB: Backend,
    DB::Arguments: IntoArguments<DB>,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
{
    let rows = sqlx::query_with::<DB, _>(sql, arguments)
        .fetch_all(pool)
        .await?;
    Ok(rows)
}

/// [`fetch_rows`], with each row mapped as it arrives. A raw row is several times larger than its
/// row struct, so a read of a long list keeps one raw row, not all of them.
pub(crate) async fn fetch_mapped<DB, T>(
    sql: SqlStr,
    arguments: DB::Arguments,
    pool: &Pool<DB>,
    map: impl Fn(&DB::Row) -> Result<T, DbError> + Send + Sync,
) -> Result<Vec<T>, DbError>
where
    DB: Backend,
    DB::Arguments: IntoArguments<DB>,
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
    T: Send + Unpin,
{
    let rows = sqlx::query_with::<DB, _>(sql, arguments)
        .map(|row: DB::Row| map(&row))
        .fetch_all(pool)
        .await?;
    rows.into_iter().collect()
}

/// Bind an id as the signed integer both engines store. Every id in this crate came out of an
/// integer column, so the cast preserves the value.
pub(crate) fn bind_id(id: impl Into<u64>) -> i64 {
    id.into() as i64
}

pub(crate) fn bind_opt_id<T: Into<u64>>(id: Option<T>) -> Option<i64> {
    id.map(bind_id)
}

/// Serialise a required JSON column. A value that cannot be encoded returns a `DbError` rather
/// than panicking, because the value came from a caller that only this crate writes.
pub(crate) fn json_text(value: &Value) -> Result<String, DbError> {
    serde_json::to_string(value).map_err(|error| DbError::Column {
        column: "json",
        reason: format!("cannot store as JSON: {error}"),
    })
}

/// Check an id that came back from an insert or a scalar select before it becomes a typed id.
pub(crate) fn new_id(raw: i64) -> Result<u64, DbError> {
    u64::try_from(raw).map_err(|_| DbError::Column {
        column: "id",
        reason: format!("insert returned id {raw}"),
    })
}

/// Run an insert and return the id the backend assigned.
///
/// Both engines report the id on the statement result, so no statement in this crate needs
/// `RETURNING` (SQLite only) or a second `SELECT LAST_INSERT_ID()` (MySQL only).
pub(crate) async fn insert_id<'q, DB, E>(
    query: Query<'q, DB, DB::Arguments>,
    executor: E,
) -> Result<u64, DbError>
where
    DB: Backend,
    DB::Arguments: IntoArguments<DB>,
    E: Executor<'q, Database = DB>,
{
    let result = query.execute(executor).await?;
    DB::inserted_id(&result)
}
