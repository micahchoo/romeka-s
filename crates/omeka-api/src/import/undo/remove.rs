//! Deleting what an import made, with the API's own rights, so a media's files
//! leave the store and the index rows go with the rows.
//!
//! What nobody touched goes only while it still is as the undo judged it
//! ([`Seen`]); what `force` names goes through the API's delete paths.

use std::future::Future;
use std::pin::Pin;

use omeka_db::repos::{Deletion, ImportTouchRepo, Seen};
use omeka_db::rows::ImportTarget;
use omeka_db::with_db;

use crate::errors::ApiError;
use crate::read::{Api, db_error};
use crate::write::{item_sets, items, media, templates, vocab};

/// What a delete found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Removed {
    Removed,
    /// Nothing had the id any more.
    AlreadyGone,
    /// It is not as it was seen, so it is still there with all it holds.
    Changed,
}

/// The deletes undo makes. The API delete paths read through the SQLite-only
/// read layer, so the caller supplies them, as a run's caller supplies
/// [`SiteSync`](crate::import::run::SiteSync).
pub trait Removal: Send + Sync {
    /// Delete `target`: whatever it is now, or, with `seen`, only when it still is as seen. An item
    /// goes with its files. The future yields between two stored files, so the caller can go on
    /// saying that it is alive.
    fn remove<'a>(
        &'a self,
        target: ImportTarget,
        seen: Option<&'a Seen>,
    ) -> Pin<Box<dyn Future<Output = Result<Removed, String>> + Send + 'a>>;
}

/// The API's delete paths. `api` must carry the store, or a media's files
/// stay behind.
pub struct ApiRemoval<'a> {
    pub api: &'a Api<'a>,
}

impl Removal for ApiRemoval<'_> {
    fn remove<'a>(
        &'a self,
        target: ImportTarget,
        seen: Option<&'a Seen>,
    ) -> Pin<Box<dyn Future<Output = Result<Removed, String>> + Send + 'a>> {
        Box::pin(async move {
            let api = self.api;
            if let Some(seen) = seen {
                return match as_seen(api, target, seen).await {
                    Ok(Deletion::Deleted) => Ok(Removed::Removed),
                    Ok(Deletion::Changed) => Ok(Removed::Changed),
                    Ok(Deletion::Gone) | Err(ApiError::NotFound { .. }) => Ok(Removed::AlreadyGone),
                    Err(error) => Err(error.to_string()),
                };
            }
            let done = match target {
                ImportTarget::Item(id) => items::remove(api, &id.0.to_string())
                    .await
                    .and_then(|(_, files)| files),
                ImportTarget::Media(id) => media::remove(api, &id.0.to_string())
                    .await
                    .and_then(|(_, files)| files),
                ImportTarget::ItemSet(id) => {
                    item_sets::delete(api, &id.0.to_string()).await.map(drop)
                }
                ImportTarget::ResourceTemplate(id) => {
                    templates::delete(api, &id.0.to_string()).await.map(drop)
                }
                ImportTarget::Property(id) => vocab::delete_property(api, &id.0.to_string())
                    .await
                    .map(drop),
            };
            match done {
                Ok(()) => Ok(Removed::Removed),
                Err(ApiError::NotFound { .. }) => Ok(Removed::AlreadyGone),
                Err(error) => Err(error.to_string()),
            }
        })
    }
}

/// Delete `target` when it still is as `seen`, with the rights the API's delete asks for.
async fn as_seen(api: &Api<'_>, target: ImportTarget, seen: &Seen) -> Result<Deletion, ApiError> {
    match target {
        ImportTarget::Media(id) => return media::delete_as_seen(api, id, seen).await,
        ImportTarget::Item(id) => return items::delete_as_seen(api, id, seen).await,
        ImportTarget::ItemSet(id) => drop(item_sets::deletable(api, &id.0.to_string()).await?),
        ImportTarget::ResourceTemplate(id) => {
            drop(templates::deletable(api, &id.0.to_string()).await?);
        }
        ImportTarget::Property(id) => vocab::deletable_property(api, &id.0.to_string()).await?,
    }
    let stamp = items::edit_stamp(api);
    with_db!(api.pool(), |db| ImportTouchRepo::new(db)
        .delete_as_seen(target, seen, &stamp)
        .await)
    .map_err(db_error)
}
