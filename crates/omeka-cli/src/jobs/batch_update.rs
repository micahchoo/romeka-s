//! Port of `application/src/Job/BatchUpdate.php`.
//!
//! Arguments: `resource`, an optional `query`, and up to three data maps:
//! `data` replaces the listed properties' values, `data_append` adds values,
//! `data_remove` deletes values that equal a listed literal. Each map keys a
//! `prefix:local_name` term to one string or an array of strings.
//!
//! Upstream passes `continueOnError` to `batchUpdate`, so one resource failing
//! does not stop the run; the port logs the failure on the job and continues.
//!
//! One resource's edit is atomic. The three maps apply in upstream's order
//! (replace, append, remove) to the values read before the edit, and the deletes
//! and inserts that result commit in one transaction, so a failed insert keeps
//! the values a replace would have deleted. An edit joins no site: a synced site
//! takes an item only when it is created (`omeka_api::site_items::attach_on_create`).
//!
//! The job acts on the values its owner reads, as the item form does: a record
//! the owner may not open is left out, and a value outside their read stays as
//! stored, in its place. A job with no owner, one an operator starts, reads
//! everything.

use std::collections::{BTreeMap, HashMap};

use async_trait::async_trait;
use serde::Deserialize;

use omeka_api::auth::Actor;
use omeka_api::read::query::media_visibility;
use omeka_api::read::value_sight::ValueSight;
use omeka_db::ids::{PropertyId, ResourceId, UserId, ValueId};
use omeka_db::repos::{
    ItemRepo, ItemSetRepo, JobRepo, MediaRepo, Paging, RelationRepo, ResourceRepo, UserRepo,
    ValueRepo,
};
use omeka_db::rows::{HistorySource, HistoryStamp, ImportResource, ValueContent, ValueRow};
use omeka_db::with_db;

use super::query::{chunk_size, query_arg};
use super::{Job, JobContext, JobError};
use crate::terms;

/// One map value: a single literal or a list of them.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum LiteralList {
    One(String),
    Many(Vec<String>),
}

impl LiteralList {
    fn into_vec(self) -> Vec<String> {
        match self {
            Self::One(text) => vec![text],
            Self::Many(list) => list,
        }
    }
}

/// One map: each property with its literals.
type Entries = Vec<(PropertyId, Vec<String>)>;

/// The job's three maps, the edit every selected resource receives.
struct Edit {
    replace: Entries,
    append: Entries,
    remove: Entries,
}

/// The rows one resource's edit deletes and inserts.
struct ValuePlan {
    delete: Vec<ValueId>,
    /// Each with the deleted value whose place it takes.
    insert: Vec<(Option<ValueId>, ValueContent)>,
}

impl Edit {
    fn is_empty(&self) -> bool {
        self.replace.is_empty() && self.append.is_empty() && self.remove.is_empty()
    }

    /// Apply replace, then append, then remove to `existing`, whose values `reads` tells the job
    /// may act on. Where a replaced property keeps others, the new values take the places of the
    /// old. A remove also drops a literal an earlier map would have inserted, as upstream's third
    /// `batchUpdate` sees the second's values.
    fn plan(&self, existing: &[ValueRow], reads: impl Fn(&ValueRow) -> bool) -> ValuePlan {
        let (mut kept, unread): (Vec<&ValueRow>, Vec<&ValueRow>) =
            existing.iter().partition(|value| reads(value));
        let mut delete = Vec::new();
        let mut insert: Vec<(PropertyId, &str)> = Vec::new();
        let mut free: Vec<(PropertyId, ValueId)> = Vec::new();
        for (property, literals) in &self.replace {
            let shared = unread.iter().any(|value| value.property_id == *property);
            kept.retain(|value| {
                let drops = value.property_id == *property;
                if drops {
                    delete.push(value.id);
                    free.extend(shared.then_some((*property, value.id)));
                }
                !drops
            });
            insert.extend(literals.iter().map(|text| (*property, text.as_str())));
        }
        for (property, literals) in &self.append {
            insert.extend(literals.iter().map(|text| (*property, text.as_str())));
        }
        for (property, literals) in &self.remove {
            let listed = |text: &str| literals.iter().any(|item| item == text);
            kept.retain(|value| {
                let current = value.value.as_deref().or(value.uri.as_deref());
                let drops = value.property_id == *property && current.is_some_and(listed);
                if drops {
                    delete.push(value.id);
                }
                !drops
            });
            insert.retain(|(at, text)| !(at == property && listed(text)));
        }
        ValuePlan {
            delete,
            insert: insert
                .into_iter()
                .map(|(property, text)| {
                    let place = free.iter().position(|(at, _)| *at == property);
                    let place = place.map(|at| free.remove(at).1);
                    (place, ValueContent::literal(property, text))
                })
                .collect(),
        }
    }
}

/// `Omeka\Job\BatchUpdate`.
pub struct BatchUpdate;

#[async_trait]
impl Job for BatchUpdate {
    fn class(&self) -> &'static str {
        "Omeka\\Job\\BatchUpdate"
    }

    async fn perform(&self, context: &JobContext<'_>) -> Result<(), JobError> {
        let resource = context.required_str("resource")?.to_string();
        let query = query_arg(context, "query")?;
        let edit = Edit {
            replace: update_entries(context, "data").await?,
            append: update_entries(context, "data_append").await?,
            remove: update_entries(context, "data_remove").await?,
        };
        if edit.is_empty() {
            return Ok(());
        }

        let ids: Vec<ImportResource> = match resource.as_str() {
            "items" => item_ids(context, &query).await?,
            "item_sets" => item_set_ids(context, &query).await?,
            "media" => media_ids(context, &query).await?,
            other => {
                return Err(JobError::InvalidArgument(format!(
                    "unsupported resource \"{other}\" for BatchUpdate"
                )));
            }
        };

        // An item's history names the person who started the job, as an edit.
        let owner = with_db!(context.pool, |db| JobRepo::new(db)
            .get(context.job_id)
            .await)?
        .and_then(|job| job.owner_id);
        let stamp = HistoryStamp {
            user: owner,
            source: HistorySource::Edit,
        };
        let actor = actor(context, owner).await?;
        let chunk = chunk_size(context).await?;
        for ids in ids.chunks(chunk) {
            if context.should_stop().await? {
                return Ok(());
            }
            let named: Vec<ResourceId> = ids.iter().map(|target| target.id()).collect();
            let targets = Targets::load(context, actor.as_ref(), &named).await?;
            for target in ids {
                if let Err(error) = update_one(context, *target, &edit, &targets, &stamp).await {
                    let id = target.id().0;
                    context.log(&format!("resource {id}: {error}")).await?;
                }
            }
        }
        Ok(())
    }
}

/// The person the job acts for; `None` for a job with no owner.
async fn actor(context: &JobContext<'_>, owner: Option<UserId>) -> Result<Option<Actor>, JobError> {
    let Some(owner) = owner else {
        return Ok(None);
    };
    let row = with_db!(context.pool, |db| UserRepo::new(db).get(owner).await)?;
    let row = row.ok_or_else(|| JobError::Runtime("the job's owner is gone".to_string()))?;
    Ok(Some(Actor::new(row.id, row.role)))
}

/// What the job's owner reads of one chunk; `None` for all of it.
struct Targets<'a> {
    read: Option<(HashMap<ResourceId, Option<UserId>>, ValueSight<'a>)>,
}

impl<'a> Targets<'a> {
    /// Three statements for a chunk, and none for an owner who reads everything.
    async fn load(
        context: &JobContext<'_>,
        actor: Option<&'a Actor>,
        ids: &[ResourceId],
    ) -> Result<Self, JobError> {
        let Some(actor) = actor.filter(|actor| !actor.is_privileged()) else {
            return Ok(Self { read: None });
        };
        let visibility = media_visibility(actor);
        let (rows, values) = with_db!(context.pool, |db| {
            let repo = RelationRepo::new(db);
            match repo.visible_resources(ids, visibility).await {
                Ok(rows) => repo
                    .values_of(ids, visibility)
                    .await
                    .map(|values| (rows, values)),
                Err(error) => Err(error),
            }
        })?;
        let linked = values.into_iter().filter_map(|row| row.value_resource_id);
        let sight = ValueSight::load(context.pool, actor, linked)
            .await
            .map_err(|error| JobError::Runtime(error.to_string()))?;
        let owners = rows.into_iter().map(|row| (row.id, row.owner_id)).collect();
        Ok(Self {
            read: Some((owners, sight)),
        })
    }

    fn opens(&self, resource: ResourceId) -> bool {
        let read = self.read.as_ref();
        read.is_none_or(|(owners, _)| owners.contains_key(&resource))
    }

    fn reads(&self, value: &ValueRow) -> bool {
        self.read.as_ref().is_none_or(|(owners, sight)| {
            let owner = owners.get(&value.resource_id).copied().flatten();
            sight.reads(owner, value.is_public, value.value_resource_id)
        })
    }
}

async fn item_ids(
    context: &JobContext<'_>,
    query: &super::query::BatchQuery,
) -> Result<Vec<ImportResource>, JobError> {
    Ok(with_db!(context.pool, |db| ItemRepo::new(db)
        .list(&query.item_filter(), &Paging::default())
        .await)?
    .into_iter()
    .map(|row| ImportResource::Item(row.id()))
    .collect())
}

async fn item_set_ids(
    context: &JobContext<'_>,
    query: &super::query::BatchQuery,
) -> Result<Vec<ImportResource>, JobError> {
    Ok(with_db!(context.pool, |db| ItemSetRepo::new(db)
        .list(&query.item_set_filter(), &Paging::default())
        .await)?
    .into_iter()
    .map(|row| ImportResource::ItemSet(row.id()))
    .collect())
}

async fn media_ids(
    context: &JobContext<'_>,
    query: &super::query::BatchQuery,
) -> Result<Vec<ImportResource>, JobError> {
    Ok(with_db!(context.pool, |db| MediaRepo::new(db)
        .list(&query.media_filter(), &Paging::default())
        .await)?
    .into_iter()
    .map(|row| ImportResource::Media(row.id()))
    .collect())
}

async fn update_entries(context: &JobContext<'_>, name: &str) -> Result<Entries, JobError> {
    let Some(value) = context.arg(name) else {
        return Ok(Vec::new());
    };
    if value.is_null() {
        return Ok(Vec::new());
    }
    let map: BTreeMap<String, LiteralList> = serde_json::from_value(value.clone())
        .map_err(|error| JobError::InvalidArgument(format!("argument \"{name}\": {error}")))?;

    let mut entries = Vec::with_capacity(map.len());
    for (term, literals) in map {
        let property = terms::resolve_property(context.pool, &term)
            .await
            .map_err(JobError::InvalidArgument)?;
        entries.push((property, literals.into_vec()));
    }
    Ok(entries)
}

/// Edit one resource in one transaction.
async fn update_one(
    context: &JobContext<'_>,
    target: ImportResource,
    edit: &Edit,
    targets: &Targets<'_>,
    stamp: &HistoryStamp,
) -> Result<(), JobError> {
    let resource = target.id();
    if !targets.opens(resource) {
        return Ok(());
    }
    let stored = with_db!(context.pool, |db| ValueRepo::new(db)
        .list_for_resource(resource)
        .await)?;
    let plan = edit.plan(&stored, |value| targets.reads(value));
    if plan.delete.is_empty() && plan.insert.is_empty() {
        return Ok(());
    }
    with_db!(context.pool, |db| ValueRepo::new(db)
        .rewrite(target, &plan.delete, &plan.insert, stamp)
        .await)?;
    // Upstream's batch update runs the adapter's `updateTimestamps`.
    with_db!(context.pool, |db| ResourceRepo::new(db)
        .touch(&[resource])
        .await)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::Runner;
    use crate::testing::{compose, refuse_value, seeded_db, site_items, synced_site};
    use omeka_db::DbPool;
    use omeka_db::ids::ItemId;
    use omeka_db::repos::ValueRepo;
    use omeka_db::rows::{NewItem, NewResource};

    async fn item_with(pool: &sqlx::SqlitePool, title: &str, values: &[(&str, &str)]) -> ItemId {
        let item = ItemRepo::new(pool)
            .create(&NewItem {
                resource: NewResource {
                    title: Some(title.to_string()),
                    ..NewResource::default()
                },
                primary_media_id: None,
            })
            .await
            .unwrap();
        for (term, text) in values {
            let property = crate::terms::resolve_property(&DbPool::from(pool.clone()), term)
                .await
                .unwrap();
            ValueRepo::new(pool)
                .create(&ValueContent::literal(property, *text).on(item.resource.id))
                .await
                .unwrap();
        }
        item.id()
    }

    async fn texts(pool: &sqlx::SqlitePool, item: ItemId) -> Vec<String> {
        ValueRepo::new(pool)
            .list_for_resource(ResourceId(item.0))
            .await
            .unwrap()
            .into_iter()
            .filter_map(|value| value.value)
            .collect()
    }

    async fn run(pool: &sqlx::SqlitePool, args: serde_json::Value) -> omeka_db::ids::JobId {
        let pool = DbPool::from(pool.clone());
        let job_id = compose(&pool, &BatchUpdate, args).await;
        Runner::new(&pool).run(job_id).await.expect("run");
        job_id
    }

    #[tokio::test]
    async fn a_replace_whose_insert_fails_keeps_the_old_values() {
        let db = seeded_db().await;
        let item = item_with(&db.pool, "Doc", &[("dcterms:description", "old")]).await;
        refuse_value(&db.pool, "refused").await;

        let job_id = run(
            &db.pool,
            serde_json::json!({
                "resource": "items",
                "data": {"dcterms:description": ["new", "refused"]}
            }),
        )
        .await;

        assert_eq!(texts(&db.pool, item).await, ["old"]);
        let log = omeka_db::repos::JobRepo::new(&db.pool)
            .get(job_id)
            .await
            .unwrap()
            .and_then(|job| job.log)
            .unwrap_or_default();
        assert!(
            log.contains(&format!("resource {}", item.0)),
            "the failure is logged on the job: {log}"
        );
    }

    #[tokio::test]
    async fn a_batch_update_joins_no_synced_site() {
        let db = seeded_db().await;
        let featured = serde_json::json!({"property": [
            {"property": "dcterms:subject", "type": "eq", "text": "featured"}
        ]});
        let site = synced_site(&db.pool, "featured", featured).await;
        let newcomer = item_with(&db.pool, "Newcomer", &[]).await;

        run(
            &db.pool,
            serde_json::json!({
                "resource": "items",
                "data_append": {"dcterms:subject": "featured"}
            }),
        )
        .await;

        assert_eq!(
            texts(&db.pool, newcomer).await,
            ["featured"],
            "the edit wrote the value the pool selects"
        );
        assert!(
            site_items(&db.pool, site).await.is_empty(),
            "a synced site takes an item only when it is created"
        );
    }

    #[tokio::test]
    async fn batch_update_replaces_and_appends_values() {
        let db = seeded_db().await;
        let item = ItemRepo::new(&db.pool)
            .create(&NewItem {
                resource: NewResource {
                    title: Some("Doc".to_string()),
                    ..NewResource::default()
                },
                primary_media_id: None,
            })
            .await
            .unwrap();
        let resource = item.resource.id;
        let values = ValueRepo::new(&db.pool);
        let description = crate::terms::resolve_property(&db.db_pool, "dcterms:description")
            .await
            .unwrap();
        values
            .create(&ValueContent::literal(description, "old").on(resource))
            .await
            .unwrap();

        let job_id = compose(
            &db.db_pool,
            &BatchUpdate,
            serde_json::json!({
                "resource": "items",
                "data": {"dcterms:description": ["new"]},
                "data_append": {"dcterms:subject": ["one", "two"]}
            }),
        )
        .await;
        Runner::new(&db.db_pool).run(job_id).await.expect("run");

        let stored = values.list_for_resource(resource).await.unwrap();
        let description_texts: Vec<&str> = stored
            .iter()
            .filter(|value| value.property_id == description)
            .filter_map(|value| value.value.as_deref())
            .collect();
        assert_eq!(description_texts, ["new"]);

        let subject = crate::terms::resolve_property(&db.db_pool, "dcterms:subject")
            .await
            .unwrap();
        let subject_texts: Vec<&str> = stored
            .iter()
            .filter(|value| value.property_id == subject)
            .filter_map(|value| value.value.as_deref())
            .collect();
        assert_eq!(subject_texts, ["one", "two"]);
        assert_eq!(
            omeka_db::repos::JobRepo::new(&db.pool)
                .status(job_id)
                .await
                .unwrap()
                .as_deref(),
            Some("completed")
        );
    }

    #[tokio::test]
    async fn batch_update_removes_only_listed_literals() {
        let db = seeded_db().await;
        let item = ItemRepo::new(&db.pool)
            .create(&NewItem {
                resource: NewResource {
                    title: Some("Doc".to_string()),
                    ..NewResource::default()
                },
                primary_media_id: None,
            })
            .await
            .unwrap();
        let resource = item.resource.id;
        let values = ValueRepo::new(&db.pool);
        let subject = crate::terms::resolve_property(&db.db_pool, "dcterms:subject")
            .await
            .unwrap();
        values
            .create(&ValueContent::literal(subject, "keep").on(resource))
            .await
            .unwrap();
        values
            .create(&ValueContent::literal(subject, "drop").on(resource))
            .await
            .unwrap();

        let job_id = compose(
            &db.db_pool,
            &BatchUpdate,
            serde_json::json!({
                "resource": "items",
                "data_remove": {"dcterms:subject": "drop"}
            }),
        )
        .await;
        Runner::new(&db.db_pool).run(job_id).await.expect("run");

        let stored = values.list_for_resource(resource).await.unwrap();
        let remaining: Vec<&str> = stored
            .iter()
            .filter_map(|value| value.value.as_deref())
            .collect();
        assert_eq!(remaining, ["keep"]);
    }
}
