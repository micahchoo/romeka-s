//! Which stored values a person's read of a resource holds. A write acts on these and leaves
//! every other value as stored.

use std::collections::{BTreeSet, HashSet};

use omeka_db::DbPool;
use omeka_db::ids::{ResourceId, UserId};
use omeka_db::repos::RelationRepo;
use omeka_db::with_db;

use super::db_error;
use super::query::media_visibility;
use crate::auth::Actor;
use crate::errors::ApiError;

/// Linked resources per statement.
const CHUNK: usize = 500;

/// What one person reads of the values whose links were looked up.
#[derive(Debug)]
pub struct ValueSight<'a> {
    actor: &'a Actor,
    /// The linked resources the person may open; `None` for all.
    opens: Option<HashSet<ResourceId>>,
}

impl<'a> ValueSight<'a> {
    /// Look up which of `linked` the person may open: one statement for 500 links, and none for a
    /// person with `view-all`. A link that is not among them counts as one they may not open.
    ///
    /// # Errors
    /// A storage failure.
    pub async fn load(
        pool: &DbPool,
        actor: &'a Actor,
        linked: impl IntoIterator<Item = ResourceId>,
    ) -> Result<Self, ApiError> {
        if actor.is_privileged() {
            return Ok(Self { actor, opens: None });
        }
        let linked: Vec<ResourceId> = linked
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut opens = HashSet::new();
        for chunk in linked.chunks(CHUNK) {
            let rows = with_db!(pool, |db| RelationRepo::new(db)
                .visible_resources(chunk, media_visibility(actor))
                .await)
            .map_err(db_error)?;
            opens.extend(rows.into_iter().map(|row| row.id));
        }
        Ok(Self {
            actor,
            opens: Some(opens),
        })
    }

    /// The person.
    #[must_use]
    pub fn actor(&self) -> &Actor {
        self.actor
    }

    /// Whether the person reads every value.
    #[must_use]
    pub fn reads_all(&self) -> bool {
        self.opens.is_none()
    }

    /// Whether the person may open the linked resource.
    #[must_use]
    pub fn opens(&self, linked: ResourceId) -> bool {
        self.opens
            .as_ref()
            .is_none_or(|opens| opens.contains(&linked))
    }

    /// Whether the person reads a value with this visibility and link on a resource of `owner`.
    #[must_use]
    pub fn reads(
        &self,
        owner: Option<UserId>,
        is_public: bool,
        linked: Option<ResourceId>,
    ) -> bool {
        self.actor.sees_resource(is_public, owner) && linked.is_none_or(|id| self.opens(id))
    }
}
