//! `romeka media sweep`: find, and optionally delete, store files no row names.
//!
//! An import stores an item's files and then commits its row. A crash between
//! the two leaves files that no `media` row names, and the undo job, which
//! works from rows, cannot see them. This command works from the store: it
//! lists the files under `original/`, `asset/` and the thumbnail directories
//! and reports those that neither a `media` row (the original, and a thumbnail
//! of every type, by `storage_id`) nor an `asset` row names, and that no record
//! in the trash names: a delete that stopped between its rows and its files
//! leaves the files at their own paths, and its undo needs them there.
//!
//! Deletion is irreversible, so the default is a dry run and `--delete` is
//! explicit. Four rules keep `--delete` safe. It only handles paths that
//! `Store::list` returns for the store's own folders, which are regular files
//! directly inside them and never a symlink. It skips a file modified in the
//! last [`MIN_AGE`], or since the job of a running import started, because its
//! row may still be to come. It reads the names before it lists the files, so a
//! file stored and committed after the read is young and skipped. And it asks
//! again for each file just before it deletes it, because a long list grows old.
//! A dry run asks the same questions, so it reports what `--delete` removes.
//!
//! `--delete` stops before the first file when the store holds no file that the database names,
//! because the two may not belong together, unless `--force` says that they do.
//!
//! It also lists the folders of picture tiles under `iiif/` whose storage id no
//! `media` row names: a delete the store refused leaves one. No age, import or
//! trash rule spares a tile, because the server makes it again when somebody
//! looks at the picture.
//!
//! And it lists the folders of `caption-undo/<media id>` whose media has no row
//! and is not in the trash. No age or import rule is needed: a media has its row
//! before its captions can be replaced, and its id is not given again.
//!
//! Idempotent: the decision for each file is derived from the rows and the
//! store as they are now, so a second `--delete` finds nothing left to remove.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use chrono::{NaiveDateTime, TimeDelta, Utc};
use omeka_api::annotation::{KEPT_EDITIONS, kept_folder};
use omeka_api::write::files::media_paths;
use omeka_db::ids::MediaId;
use omeka_db::repos::{AssetRepo, BulkRepo, ImportRepo, MediaRepo};
use omeka_db::{DbPool, Location, with_db};
use omeka_media::iiif_image::{TILES, TILES_VERSION};
use omeka_media::store::{ListedFile, Store, StorePrefix, storage_path};

use crate::error::CliError;

/// A file younger than this is never reported or removed.
pub const MIN_AGE: Duration = Duration::from_secs(10 * 60);

/// How far back the last look at a file reads the trash again. The first read knows every older
/// snapshot. The margin is for a worker whose clock runs behind; a long one would read the
/// snapshots of each recent delete again for every lost file.
const LOOK_BACK: TimeDelta = TimeDelta::minutes(1);

/// Why `--delete` stops before the first file.
const NOT_THIS_STORE: &str = "nothing was removed: the store holds no file that this database \
     names, so it can be the store of another installation. Check --database and --store. If they \
     are right and every file can go, add --force";

/// Input for `romeka media sweep`.
#[derive(Debug, Clone)]
pub struct SweepOptions {
    /// The database.
    pub database: Location,
    /// Store root. Defaults to `files` beside the database.
    pub store: Option<PathBuf>,
    /// Remove the orphans. Without it the run only reports them.
    pub delete: bool,
    /// Remove them also when the store holds no file that the database names.
    pub force: bool,
    /// Files modified more recently than this are left alone.
    pub min_age: Duration,
}

/// The outcome of a sweep.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SweepReport {
    /// Old orphans, as storage paths. Under `--delete` these were removed
    /// unless they are also in `failed`.
    pub orphans: Vec<String>,
    /// Orphans left alone for being younger than the minimum age.
    pub young: usize,
    /// Older orphans left alone because a running import may still name them.
    pub importing: usize,
    /// Folders of picture tiles no media row names, as storage paths. Under
    /// `--delete` these were removed unless they are also in `failed`.
    pub tile_folders: Vec<String>,
    /// Folders of caption editions kept for an undo whose media is neither a
    /// row nor in the trash, as storage paths. As `tile_folders` under `--delete`.
    pub caption_folders: Vec<String>,
    /// Orphans and folders `--delete` could not remove, with the reason.
    pub failed: Vec<(String, String)>,
}

/// List, and with `delete` remove, the store files nothing names.
///
/// # Errors
/// A [`CliError`] when the database cannot be opened or read, the store cannot
/// be listed, or the store looks like another installation's. A file that cannot
/// be removed is in the report.
pub async fn run(options: &SweepOptions) -> Result<SweepReport, CliError> {
    let pool = options.database.open().await?;
    let store =
        crate::commands::file_store::open_store(&options.database, options.store.as_deref())?;
    sweep(
        &pool,
        store.as_ref(),
        options.delete,
        options.force,
        options.min_age,
    )
    .await
}

/// [`run`] on an open database and store.
///
/// # Errors
/// As [`run`].
pub async fn sweep(
    pool: &DbPool,
    store: &dyn Store,
    delete: bool,
    force: bool,
    min_age: Duration,
) -> Result<SweepReport, CliError> {
    let since = Utc::now().naive_utc() - LOOK_BACK;
    // Before the rows: a file of an import that ends after this is still spared.
    let importing = with_db!(pool, |db| ImportRepo::new(db).storing_since().await)?
        .map(|started| SystemTime::from(started.and_utc()) - min_age);
    let named = named_paths(pool).await?;

    let now = SystemTime::now();
    let mut report = SweepReport::default();
    let mut listed = Vec::new();
    for prefix in StorePrefix::ALL {
        listed.extend(store.list(prefix.as_str())?);
    }
    listed.sort_by(|a, b| a.storage_path.cmp(&b.storage_path));
    let is_named = |file: &ListedFile| named.paths.contains(&file.storage_path);
    let doubtful = delete && !force && !listed.iter().any(is_named);
    for file in listed {
        if named.paths.contains(&file.storage_path) {
            continue;
        }
        // A modification time in the future counts as young.
        let age = now.duration_since(file.modified).unwrap_or_default();
        if age < min_age {
            report.young += 1;
            continue;
        }
        if importing.is_some_and(|started| file.modified >= started) {
            report.importing += 1;
            continue;
        }
        if is_named_now(pool, &file.storage_path, since).await? {
            continue;
        }
        if doubtful {
            return Err(CliError::message(NOT_THIS_STORE));
        }
        if delete && let Err(error) = store.delete(&file.storage_path) {
            report
                .failed
                .push((file.storage_path.clone(), error.to_string()));
        }
        report.orphans.push(file.storage_path);
    }
    for (storage_id, folder) in tile_folders(store)? {
        if named.pictures.contains(&storage_id)
            || with_db!(pool, |db| BulkRepo::new(db)
                .storage_in_use(&storage_id)
                .await)?
        {
            continue;
        }
        if delete && let Err(error) = store.delete_folder(&folder) {
            report.failed.push((folder.clone(), error.to_string()));
        }
        report.tile_folders.push(folder);
    }
    for media in lost_captions(pool, store).await? {
        // Again: a record can have come back from the trash.
        if has_row(pool, media).await? {
            continue;
        }
        let folder = kept_folder(media);
        if delete && let Err(error) = store.delete_folder(&folder) {
            report.failed.push((folder.clone(), error.to_string()));
        }
        report.caption_folders.push(folder);
    }
    Ok(report)
}

/// The media that have a folder of kept caption editions, but no row and no
/// place in the trash. The row first: a media deleted between the two reads is
/// in one of them.
async fn lost_captions(pool: &DbPool, store: &dyn Store) -> Result<Vec<MediaId>, CliError> {
    let mut lost = Vec::new();
    for name in store.list_folders(KEPT_EDITIONS)? {
        // Any other name is not a folder this server made.
        let Some(media) = name.parse().ok().map(MediaId) else {
            continue;
        };
        if kept_folder(media).ends_with(&format!("/{name}")) && !has_row(pool, media).await? {
            lost.push(media);
        }
    }
    if !lost.is_empty() {
        let trashed = with_db!(pool, |db| BulkRepo::new(db).trashed_media().await)?;
        lost.retain(|media| !trashed.contains(media));
    }
    Ok(lost)
}

async fn has_row(pool: &DbPool, media: MediaId) -> Result<bool, CliError> {
    Ok(with_db!(pool, |db| MediaRepo::new(db).get(media).await)?.is_some())
}

/// The storage id and the path of every folder of tiles. The first servers that
/// made tiles kept them in `iiif/<storage id>`, with no folder for the version.
fn tile_folders(store: &dyn Store) -> Result<Vec<(String, String)>, CliError> {
    let versioned = format!("{TILES}/{TILES_VERSION}");
    let mut folders = Vec::new();
    for parent in [TILES, versioned.as_str()] {
        for name in store.list_folders(parent)? {
            let folder = format!("{parent}/{name}");
            if folder != versioned {
                folders.push((name, folder));
            }
        }
    }
    Ok(folders)
}

/// What the rows name.
struct Named {
    /// The storage paths, those of the records in the trash with them.
    paths: BTreeSet<String>,
    /// The first folder of each media's storage id, which is the whole id but
    /// for an adopted one with a slash in it.
    pictures: BTreeSet<String>,
}

/// Every path a media row, a record in the trash or an asset row names.
async fn named_paths(pool: &DbPool) -> Result<Named, CliError> {
    // The rows before the trash: a record deleted between the two reads is in one of them.
    let mut media = with_db!(pool, |db| MediaRepo::new(db).stored_names().await)?;
    let pictures = media
        .iter()
        .filter_map(|(storage_id, _)| storage_id.split('/').next())
        .map(str::to_string)
        .collect();
    media.extend(with_db!(pool, |db| BulkRepo::new(db)
        .trashed_names()
        .await)?);
    let assets = with_db!(pool, |db| AssetRepo::new(db).stored_names().await)?;
    let mut paths: BTreeSet<String> = media.iter().flat_map(paths_of).collect();
    paths.extend(assets.iter().map(asset_path));
    Ok(Named { paths, pictures })
}

/// Whether a row or the trash names `path` at this moment.
async fn is_named_now(pool: &DbPool, path: &str, since: NaiveDateTime) -> Result<bool, CliError> {
    let Some((folder, file)) = path.split_once('/') else {
        return Ok(false);
    };
    // The storage id is the file name, or the part of it before one of its dots.
    let ids: Vec<String> = file
        .match_indices('.')
        .map(|(dot, _)| &file[..dot])
        .chain([file])
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .collect();
    if folder == StorePrefix::Asset.as_str() {
        for id in &ids {
            let held = with_db!(pool, |db| AssetRepo::new(db).stored_name(id).await)?;
            if held.is_some_and(|name| asset_path(&name) == path) {
                return Ok(true);
            }
        }
        return Ok(false);
    }
    let held = with_db!(pool, |db| BulkRepo::new(db).names_now(&ids, since).await)?;
    Ok(held.iter().flat_map(paths_of).any(|named| named == path))
}

/// The original, every thumbnail and every access copy of a media, whichever of them exist.
fn paths_of((storage_id, extension): &(String, Option<String>)) -> Vec<String> {
    media_paths(Some(storage_id), extension.as_deref(), true, true)
}

fn asset_path((storage_id, extension): &(String, Option<String>)) -> String {
    storage_path(StorePrefix::Asset, storage_id, extension.as_deref())
}
