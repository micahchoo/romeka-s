//! The Omeka backup archive: its layout, its manifest, and the rules that make
//! an archive restorable.
//!
//! The archive is a tar (see [`crate::tar`]) with three kinds of entry:
//!
//! ```text
//! romeka.db          a consistent SQLite copy, from `VACUUM INTO`
//! store/<path>      every file under the store root, at its store-relative path
//! manifest.json     the commit, the counts and the checksums
//! ```
//!
//! The store files keep their store-relative paths, so restore writes them back
//! where the local store keeps them.
//!
//! Consistency. People work while a backup runs, so the store is read first, then
//! the database is copied, then the files that came since are added. The copy is
//! kept only when [`missing_files`] finds the file of every media row in the
//! archive, so an archive never holds a media row without its file. It can hold a
//! file without a row: one whose record went while the backup ran.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{Timelike, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

use omeka_db::DbError;
use omeka_db::repos::{DatabaseRepo, MediaFilter, MediaRepo, Paging};
use omeka_media::file_render::ThumbnailType;
use omeka_media::iiif_image::TILES;
use omeka_media::store::{StorePrefix, is_unfinished, storage_path};
use omeka_media::thumbnailer::thumbnail_path;

use crate::error::CliError;
use crate::tar::hex_encode;

/// The manifest's `format` value.
pub const FORMAT: &str = "romeka-backup";
/// The manifest layout this build writes and reads.
pub const FORMAT_VERSION: u32 = 1;
/// The archive entry holding the database copy.
pub const DATABASE_ENTRY: &str = "romeka.db";
/// The archive directory holding the store.
pub const STORE_DIR: &str = "store";
/// The archive entry holding the manifest.
pub const MANIFEST_ENTRY: &str = "manifest.json";

/// The commit this binary was built from, or `unknown` outside a checkout.
/// `build.rs` runs `git rev-parse HEAD`.
pub const COMMIT: &str = env!("ROMEKA_COMMIT");

/// The tables whose row counts the manifest records, in the order it records
/// them. Upstream's resource graph, with the vocabulary tables and the sites.
pub const COUNTED_TABLES: &[&str] = &[
    "resource",
    "item",
    "item_set",
    "media",
    "value",
    "user",
    "vocabulary",
    "resource_class",
    "property",
    "resource_template",
    "asset",
    "site",
    "site_page",
    "site_page_block",
];

/// The archive manifest, written as `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// Always [`FORMAT`].
    pub format: String,
    /// The layout version, [`FORMAT_VERSION`].
    pub format_version: u32,
    /// When the archive was written, in the upstream datetime format.
    pub created: String,
    /// `Module::VERSION` of the port that wrote the archive.
    pub version: String,
    /// The git commit the binary was built from.
    pub commit: String,
    /// Row counts of [`COUNTED_TABLES`], taken from the archived copy.
    pub counts: BTreeMap<String, i64>,
    /// The database entry.
    pub database: DatabaseEntry,
    /// The store entries.
    pub store: StoreSection,
}

/// The database copy inside an archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatabaseEntry {
    /// The archive entry name, [`DATABASE_ENTRY`].
    pub entry: String,
    /// Size in bytes.
    pub size: u64,
    /// Lowercase hex SHA-256.
    pub sha256: String,
}

/// The store section of an archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreSection {
    /// Every store file, sorted by its store-relative path.
    pub files: Vec<StoreFile>,
    /// The sum of the files' sizes.
    pub size: u64,
    /// A SHA-256 over the `(path, sha256)` pairs, see [`store_checksum`].
    pub checksum: String,
}

/// One file under the store root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreFile {
    /// The path relative to the store root, with `/` separators.
    pub path: String,
    /// Size in bytes.
    pub size: u64,
    /// Lowercase hex SHA-256.
    pub sha256: String,
}

impl Manifest {
    /// The manifest as the bytes of its `manifest.json` entry, with a trailing
    /// newline.
    ///
    /// # Errors
    /// A [`serde_json::Error`] if it cannot be serialized, which is a bug.
    pub fn to_json(&self) -> Result<Vec<u8>, serde_json::Error> {
        let mut bytes = serde_json::to_vec_pretty(self)?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    /// Parse a `manifest.json` entry.
    ///
    /// # Errors
    /// A [`serde_json::Error`] when the bytes are not a manifest.
    pub fn from_json(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }

    /// Check the format fields a restore must trust.
    ///
    /// # Errors
    /// A message naming the field that does not match this build.
    pub fn validate(&self) -> Result<(), String> {
        if self.format != FORMAT {
            return Err(format!(
                "the archive is a \"{}\", not a \"{FORMAT}\"",
                self.format
            ));
        }
        if self.format_version != FORMAT_VERSION {
            return Err(format!(
                "the archive layout is version {}, this build reads version {FORMAT_VERSION}",
                self.format_version
            ));
        }
        if self.database.entry != DATABASE_ENTRY {
            return Err(format!(
                "the archive names its database \"{}\", expected \"{DATABASE_ENTRY}\"",
                self.database.entry
            ));
        }
        Ok(())
    }
}

/// The store-relative path of an archive entry, or `None` when the entry is not
/// under `store/`.
#[must_use]
pub fn store_relative(entry: &str) -> Option<&str> {
    entry
        .strip_prefix(STORE_DIR)
        .and_then(|rest| rest.strip_prefix('/'))
        .filter(|rest| !rest.is_empty())
}

/// The archive entry name for a store-relative path.
#[must_use]
pub fn store_entry(relative: &str) -> String {
    format!("{STORE_DIR}/{relative}")
}

/// A SHA-256 over the `(path, sha256)` pairs in order, one pair per line as
/// `path\0sha256\n`. The list is sorted, so the value is stable.
#[must_use]
pub fn store_checksum(files: &[StoreFile]) -> String {
    let mut hasher = Sha256::new();
    for file in files {
        hasher.update(file.path.as_bytes());
        hasher.update([0u8]);
        hasher.update(file.sha256.as_bytes());
        hasher.update(b"\n");
    }
    hex_encode(&hasher.finalize())
}

/// A file found under a store root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreFileRef {
    /// The path relative to the root, with `/` separators.
    pub relative: String,
    /// The absolute path on disk.
    pub path: PathBuf,
}

/// Every regular file under `root`, sorted by store-relative path. A missing
/// root yields an empty list; a path that is not UTF-8 is an error, because the
/// archive names files by their UTF-8 path. A symlink to a file is followed and
/// archived; a symlink to a directory is not walked, so a link loop cannot hang
/// the walk.
///
/// # Errors
/// A [`CliError`] when a directory cannot be read or a path is not UTF-8.
pub fn collect_store_files(root: &Path) -> Result<Vec<StoreFileRef>, CliError> {
    collect(root, false)
}

/// [`collect_store_files`] without the picture tiles, which the server makes
/// again, and without the files still being written. The folder of the tiles is
/// not read at all, because a tile may go at any moment.
///
/// # Errors
/// As [`collect_store_files`].
pub fn collect_backup_files(root: &Path) -> Result<Vec<StoreFileRef>, CliError> {
    collect(root, true)
}

fn collect(root: &Path, backup: bool) -> Result<Vec<StoreFileRef>, CliError> {
    let mut files = Vec::new();
    if root.is_dir() {
        walk(root, root, backup, &mut files)?;
    }
    files.sort_by(|left, right| left.relative.cmp(&right.relative));
    Ok(files)
}

fn walk(
    root: &Path,
    dir: &Path,
    backup: bool,
    out: &mut Vec<StoreFileRef>,
) -> Result<(), CliError> {
    let read = std::fs::read_dir(dir).and_then(Iterator::collect::<std::io::Result<Vec<_>>>);
    let mut entries = match read {
        Ok(entries) => entries,
        // The server removed the folder since its parent was read.
        Err(error) if error.kind() == ErrorKind::NotFound && dir != root => return Ok(()),
        Err(error) => return Err(cannot_read(dir, &error)),
    };
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        if backup
            && (path == root.join(TILES) || entry.file_name().to_str().is_some_and(is_unfinished))
        {
            continue;
        }
        let kind = match entry.file_type() {
            Ok(kind) => kind,
            // Some file systems tell the type only of an entry that is still there.
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(cannot_read(&path, &error)),
        };
        if kind.is_dir() {
            walk(root, &path, backup, out)?;
        } else if path.is_file() {
            let relative = path.strip_prefix(root).map_err(|error| {
                CliError::message(format!(
                    "cannot make {} relative to {}: {error}",
                    path.display(),
                    root.display()
                ))
            })?;
            let relative = relative.to_str().ok_or_else(|| {
                CliError::message(format!(
                    "the store holds a path that is not UTF-8: {}",
                    relative.display()
                ))
            })?;
            out.push(StoreFileRef {
                relative: relative.replace(std::path::MAIN_SEPARATOR, "/"),
                path,
            });
        }
    }
    Ok(())
}

fn cannot_read(path: &Path, error: &std::io::Error) -> CliError {
    CliError::message(format!("cannot read {}: {error}", path.display()))
}

/// The row counts of [`COUNTED_TABLES`], read from a migrated database.
///
/// # Errors
/// A [`DbError`] when a count query fails.
pub async fn count_rows(pool: &SqlitePool) -> Result<BTreeMap<String, i64>, DbError> {
    let database = DatabaseRepo::new(pool);
    let mut counts = BTreeMap::new();
    for table in COUNTED_TABLES {
        counts.insert((*table).to_string(), database.count_rows(table).await?);
    }
    Ok(counts)
}

/// A one-connection read-only pool, so counting rows cannot write a journal
/// beside a finished database copy.
///
/// # Errors
/// A [`DbError`] when the file cannot be opened.
pub async fn open_read_only(path: &Path) -> Result<SqlitePool, DbError> {
    let options = SqliteConnectOptions::new().filename(path).read_only(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?;
    Ok(pool)
}

/// Every file the media rows name and `holds` does not know, by store-relative
/// path, with the id of its media. `holds` is also told whether the file must hold something: an
/// original whose row does not say that it is empty.
///
/// # Errors
/// A [`DbError`] when the rows cannot be listed, or a [`CliError`] for a row with
/// `has_original` or `has_thumbnails` but no storage id.
pub async fn missing_files(
    pool: &SqlitePool,
    holds: impl Fn(&str, bool) -> bool,
) -> Result<BTreeMap<String, u64>, CliError> {
    let rows = MediaRepo::new(pool)
        .list(&MediaFilter::default(), &Paging::default())
        .await?;
    let mut missing = BTreeMap::new();
    for row in &rows {
        if !row.has_original && !row.has_thumbnails {
            continue;
        }
        let Some(storage_id) = row.storage_id.as_deref() else {
            return Err(CliError::message(format!(
                "media {} claims a stored file but has no storage_id",
                row.id().0
            )));
        };
        let original = row
            .has_original
            .then(|| storage_path(StorePrefix::Original, storage_id, row.extension.as_deref()));
        let thumbnails = ThumbnailType::ALL
            .into_iter()
            .filter(|_| row.has_thumbnails)
            .map(|kind| thumbnail_path(storage_id, kind));
        let original = original.map(|path| (path, row.size != Some(0)));
        let thumbnails = thumbnails.map(|path| (path, false));
        for (path, filled) in original.into_iter().chain(thumbnails) {
            if !holds(&path, filled) {
                missing.insert(path, row.id().0);
            }
        }
    }
    Ok(missing)
}

/// The current time in the upstream datetime format, used for the manifest's
/// `created` field.
#[must_use]
pub fn now_stamp() -> String {
    let now = Utc::now().naive_utc();
    let now = now.with_nanosecond(0).unwrap_or(now);
    now.format("%Y-%m-%d %H:%M:%S").to_string()
}

/// A private directory beside a target path.
///
/// Staging keeps a half-written archive or a half-extracted restore out of the
/// target, and placing it beside the target keeps a later `rename` on one
/// filesystem. The directory is removed when the value is dropped, or at once by
/// [`Staging::retire`].
pub struct Staging {
    directory: PathBuf,
    retired: bool,
}

impl Staging {
    /// Create a staging directory beside `reference`. The reference's parent
    /// must exist, so a typo in the target path fails before any work.
    ///
    /// # Errors
    /// A [`CliError`] when the parent is missing or the directory cannot be
    /// created.
    pub fn new_beside(reference: &Path, tag: &str) -> Result<Self, CliError> {
        let parent = reference
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if !parent.is_dir() {
            return Err(CliError::message(format!(
                "the directory {} does not exist",
                parent.display()
            )));
        }
        let directory = parent.join(format!(
            ".{tag}-{}-{}-{}",
            std::process::id(),
            serial(),
            nano_stamp()
        ));
        std::fs::create_dir(&directory)?;
        Ok(Self {
            directory,
            retired: false,
        })
    }

    /// The staging directory.
    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// A path inside the staging directory.
    #[must_use]
    pub fn path(&self, name: &str) -> PathBuf {
        self.directory.join(name)
    }

    /// Remove the staging directory now.
    pub fn retire(mut self) {
        self.retired = true;
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if !self.retired {
            let _ = std::fs::remove_dir_all(&self.directory);
        }
    }
}

fn serial() -> u64 {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    SERIAL.fetch_add(1, Ordering::Relaxed)
}

fn nano_stamp() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;

    #[test]
    fn a_manifest_survives_a_json_round_trip() {
        let manifest = Manifest {
            format: FORMAT.to_string(),
            format_version: FORMAT_VERSION,
            created: "2026-10-17 10:00:00".to_string(),
            version: "4.3.0-alpha".to_string(),
            commit: "abc".to_string(),
            counts: BTreeMap::from([("item".to_string(), 3)]),
            database: DatabaseEntry {
                entry: DATABASE_ENTRY.to_string(),
                size: 4096,
                sha256: "aa".to_string(),
            },
            store: StoreSection {
                files: vec![StoreFile {
                    path: "original/a.jpg".to_string(),
                    size: 2,
                    sha256: "bb".to_string(),
                }],
                size: 2,
                checksum: "cc".to_string(),
            },
        };
        let bytes = manifest.to_json().expect("serialize");
        let parsed = Manifest::from_json(&bytes).expect("parse");
        assert_eq!(parsed, manifest);
    }

    #[test]
    fn validate_rejects_a_foreign_or_newer_archive() {
        let mut manifest = Manifest {
            format: "zip".to_string(),
            format_version: FORMAT_VERSION,
            created: String::new(),
            version: String::new(),
            commit: String::new(),
            counts: BTreeMap::new(),
            database: DatabaseEntry {
                entry: DATABASE_ENTRY.to_string(),
                size: 0,
                sha256: String::new(),
            },
            store: StoreSection {
                files: Vec::new(),
                size: 0,
                checksum: String::new(),
            },
        };
        assert!(manifest.validate().expect_err("format").contains("zip"));
        manifest.format = FORMAT.to_string();
        manifest.format_version = 99;
        assert!(manifest.validate().expect_err("version").contains("99"));
        manifest.format_version = FORMAT_VERSION;
        manifest.database.entry = "db.sqlite".to_string();
        assert!(
            manifest
                .validate()
                .expect_err("entry")
                .contains("db.sqlite")
        );
        manifest.database.entry = DATABASE_ENTRY.to_string();
        assert!(manifest.validate().is_ok());
    }

    #[test]
    fn the_store_checksum_covers_paths_and_hashes_in_order() {
        let files = vec![
            StoreFile {
                path: "a".to_string(),
                size: 1,
                sha256: "11".to_string(),
            },
            StoreFile {
                path: "b".to_string(),
                size: 1,
                sha256: "22".to_string(),
            },
        ];
        let checksum = store_checksum(&files);
        assert_eq!(checksum.len(), 64);
        let mut swapped = files.clone();
        swapped.swap(0, 1);
        assert_ne!(store_checksum(&swapped), checksum);
        let mut renamed = files.clone();
        renamed[0].path = "c".to_string();
        assert_ne!(store_checksum(&renamed), checksum);
    }

    #[test]
    fn store_entry_names_stay_inside_the_store_directory() {
        assert_eq!(
            store_relative("store/original/a.jpg"),
            Some("original/a.jpg")
        );
        assert_eq!(store_relative("store"), None);
        assert_eq!(store_relative("store/"), None);
        assert_eq!(store_relative("manifest.json"), None);
        assert_eq!(store_entry("original/a.jpg"), "store/original/a.jpg");
    }

    /// The server removes the folders of tiles, captions and trash while a backup lists the store.
    #[test]
    fn a_folder_that_goes_while_the_store_is_listed_is_skipped() {
        let root = tempfile::tempdir().expect("store dir");
        let kept = root.path().join("original/a.png");
        std::fs::create_dir(root.path().join("original")).expect("folder");
        std::fs::write(kept, b"a").expect("write");
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    for at in 0..50 {
                        std::fs::create_dir_all(root.path().join(format!("gone/{at}")))
                            .expect("make");
                    }
                    std::fs::remove_dir_all(root.path().join("gone")).expect("remove");
                }
            });
            let listed: Vec<_> = (0..500)
                .map(|_| collect_backup_files(root.path()))
                .collect();
            done.store(true, Ordering::Relaxed);
            for files in listed {
                assert_eq!(files.expect("list").len(), 1);
            }
        });
    }

    #[test]
    fn collect_store_files_is_sorted_and_path_relative() {
        let directory = std::env::temp_dir().join(format!("romeka-archive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(directory.join("original")).expect("create");
        std::fs::create_dir_all(directory.join("square")).expect("create");
        std::fs::write(directory.join("original/b.png"), b"b").expect("write");
        std::fs::write(directory.join("original/a.png"), b"a").expect("write");
        std::fs::write(directory.join("square/a.jpg"), b"s").expect("write");

        let files = collect_store_files(&directory).expect("collect");
        let names: Vec<&str> = files.iter().map(|file| file.relative.as_str()).collect();
        assert_eq!(names, ["original/a.png", "original/b.png", "square/a.jpg"]);
        let _ = std::fs::remove_dir_all(&directory);
    }
}
