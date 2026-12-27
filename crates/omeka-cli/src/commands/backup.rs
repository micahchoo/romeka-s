//! `romeka backup`: one archive holding a consistent database copy and the store.
//!
//! The database copy comes from `DatabaseRepo::snapshot_into`, SQLite's
//! `VACUUM INTO`, which writes a complete SQLite file from a read transaction. It sees one point in time even while the server
//! writes, which a file copy of a write-ahead-log database does not: the copy
//! would miss the frames still in the `-wal`. `VACUUM INTO` also compacts, so the
//! archive holds no free pages.
//!
//! People work while a backup runs, and a record they delete takes its files with
//! it. So the long part comes first: the store is read, and a file that goes in the
//! meantime is left out. Then the database is copied, and the files that came since
//! are added. A server stores a file before it writes the row that names it, so the
//! copy names no file that came later. Only a record deleted in the short time
//! between the copy and the look at the store can leave a row without its file, and
//! then the database is copied again. An archive therefore never holds a media row
//! without its file. A file the store had lost before is refused, by name.
//!
//! The picture tiles under `iiif/` are left out: the server makes them again
//! from the originals.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::Duration;

use omeka_api::status::record_backup;
use omeka_db::repos::DatabaseRepo;
use omeka_db::{Location, open_file, with_db};
use sqlx::SqlitePool;

use crate::archive::{
    COMMIT, DATABASE_ENTRY, DatabaseEntry, FORMAT, FORMAT_VERSION, MANIFEST_ENTRY, Manifest,
    Staging, StoreFile, StoreSection, collect_backup_files, count_rows, missing_files, now_stamp,
    open_read_only, store_checksum, store_entry,
};
use crate::commands::install::VERSION;
use crate::error::CliError;
use crate::flush::flush_name;
use crate::tar::{TarError, TarWriter};

/// The database copy's name inside the staging directory.
const EXPORT_NAME: &str = "romeka.db";
/// How often a backup looks for a file that a row names, before it calls the file lost.
const LOOKS: usize = 5;
/// The wait before the next look: a delete takes a record's files first and its rows after.
const LOOK_EVERY: Duration = Duration::from_millis(if cfg!(test) { 250 } else { 1000 });
/// The half-written archive's name inside the staging directory.
const ARCHIVE_NAME: &str = "archive.tar";

/// Input for `romeka backup`.
#[derive(Debug, Clone)]
pub struct BackupOptions {
    /// The database. A server is refused: the server's own tools back it up.
    pub database: Location,
    /// Store root (`file_store.local.base_path`), the directory holding
    /// `original/` and the thumbnail types.
    pub store: PathBuf,
    /// The archive to write.
    pub out: PathBuf,
}

/// What a backup wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupReport {
    /// The archive path.
    pub archive: PathBuf,
    /// The archive's size in bytes.
    pub size: u64,
    /// The database copy's size in bytes.
    pub database_size: u64,
    /// How many store files the archive holds.
    pub store_files: usize,
    /// The sum of the store files' sizes.
    pub store_size: u64,
    /// The row counts the manifest records.
    pub counts: BTreeMap<String, i64>,
}

/// Write the archive for a database and a store.
///
/// # Errors
/// A [`CliError`] when the database or the store is missing, a media row names a
/// file the store lacks, the database cannot be exported, or the archive cannot
/// be written. A failed run leaves no archive at `out`.
pub async fn run(options: &BackupOptions) -> Result<BackupReport, CliError> {
    run_with(options, std::future::ready(())).await
}

/// [`run`], with `after_check` done between the check for lost files and the first copy of the
/// database: what it writes is what other people write while a backup runs.
async fn run_with(
    options: &BackupOptions,
    after_check: impl Future<Output = ()>,
) -> Result<BackupReport, CliError> {
    let database = match &options.database {
        Location::File(path) => path,
        Location::Url(_) => {
            let pool = options.database.open().await?;
            with_db!(&pool, |db| DatabaseRepo::new(db).snapshot_supported())?;
            // A server writes a snapshot on its own host, not beside this
            // archive, so even an engine that had one could not fill it.
            return Err(CliError::message(format!(
                "{} cannot be archived",
                options.database
            )));
        }
    };
    require_file(database, "database")?;
    let made = archive(database, options, after_check).await;
    note(&options.database, made.as_ref().err()).await;
    made
}

/// Record how the backup ended, for the status an administrator reads. The archive counts, not the
/// note: a note that cannot be written is a warning.
async fn note(database: &Location, failed: Option<&CliError>) {
    let why = failed.map(ToString::to_string);
    let noted = async {
        let pool = database.open().await?;
        record_backup(&pool, why.as_deref()).await
    };
    if let Err(error) = noted.await {
        eprintln!("warning: how this backup ended was not recorded in the database: {error}");
    }
}

async fn archive(
    database: &Path,
    options: &BackupOptions,
    after_check: impl Future<Output = ()>,
) -> Result<BackupReport, CliError> {
    require_dir(&options.store, "store")?;
    let staging = Staging::new_beside(&options.out, "romeka-backup")?;
    let report = build(database, options, &staging, after_check).await?;
    std::fs::rename(staging.path(ARCHIVE_NAME), &options.out)?;
    flush_name(&options.out);
    staging.retire();
    Ok(report)
}

async fn build(
    database: &Path,
    options: &BackupOptions,
    staging: &Staging,
    after_check: impl Future<Output = ()>,
) -> Result<BackupReport, CliError> {
    let exported = staging.path(EXPORT_NAME);
    let pool = open_file(database).await?;
    refuse_lost_files(&pool, &options.store).await?;
    after_check.await;

    let file = File::create(staging.path(ARCHIVE_NAME))?;
    let mut writer = TarWriter::new(BufWriter::new(file));
    // Both without symlinks, so that the archive being written is known when `--out` is in the
    // store: it would be read into itself without end.
    let store = options.store.canonicalize()?;
    let own = staging.directory().canonicalize()?;
    let mut stored = BTreeMap::new();
    add_new_files(&mut writer, &store, &own, &mut stored)?;
    let mut lost_files: Option<BTreeMap<String, u64>> = None;
    let mut look = 1;
    let counts = loop {
        DatabaseRepo::new(&pool).snapshot_into(&exported).await?;
        // Twice: a file that moves out of the trash, or into it, while the folders are listed
        // can be in neither list.
        for _ in 0..2 {
            add_new_files(&mut writer, &store, &own, &mut stored)?;
        }
        let copy = open_read_only(&exported).await?;
        let missing = missing_files(&copy, |path, filled| {
            stored
                .get(path)
                .is_some_and(|file| file.size > 0 || !filled)
        })
        .await?;
        let counts = count_rows(&copy).await?;
        copy.close().await;
        if missing.is_empty() {
            break counts;
        }
        let lost_files = lost_files.get_or_insert_with(|| missing.clone());
        lost_files.retain(|path, _| missing.contains_key(path));
        if look == LOOKS {
            return Err(if lost_files.is_empty() {
                CliError::message(format!(
                    "records were deleted during each of {LOOKS} copies of the database; run the \
                     backup again"
                ))
            } else {
                lost(lost_files)
            });
        }
        look += 1;
        std::fs::remove_file(&exported)?;
        tokio::time::sleep(LOOK_EVERY).await;
    };
    pool.close().await;
    let database = writer.add_file(DATABASE_ENTRY, &exported)?;
    let store_files: Vec<StoreFile> = stored.into_values().collect();
    let store_size = store_files.iter().map(|file| file.size).sum();
    let manifest = Manifest {
        format: FORMAT.to_string(),
        format_version: FORMAT_VERSION,
        created: now_stamp(),
        version: VERSION.to_string(),
        commit: COMMIT.to_string(),
        counts: counts.clone(),
        database: DatabaseEntry {
            entry: DATABASE_ENTRY.to_string(),
            size: database.size,
            sha256: database.sha256,
        },
        store: StoreSection {
            checksum: store_checksum(&store_files),
            size: store_size,
            files: store_files,
        },
    };
    writer.add_bytes(MANIFEST_ENTRY, &manifest.to_json()?)?;
    let buffered = writer.finish()?;
    let file = buffered
        .into_inner()
        .map_err(|error| CliError::Io(error.into_error()))?;
    file.sync_all()?;

    Ok(BackupReport {
        archive: options.out.clone(),
        size: std::fs::metadata(staging.path(ARCHIVE_NAME))?.len(),
        database_size: database.size,
        store_files: manifest.store.files.len(),
        store_size,
        counts,
    })
}

/// Refuse a store that lacks a file before the long part. The file of a record that somebody
/// deletes now is missing in one look; a lost file is missing in all of them.
async fn refuse_lost_files(pool: &SqlitePool, store: &Path) -> Result<(), CliError> {
    let holds = |path: &str, filled: bool| {
        std::fs::metadata(store.join(path))
            .is_ok_and(|found| found.is_file() && (found.len() > 0 || !filled))
    };
    let look = || missing_files(pool, holds);
    let mut missing = look().await?;
    for _ in 1..LOOKS {
        if missing.is_empty() {
            break;
        }
        tokio::time::sleep(LOOK_EVERY).await;
        let again = look().await?;
        missing.retain(|path, _| again.contains_key(path));
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(lost(&missing))
    }
}

/// The refusal of a backup: the first lost file, and how many more there are.
fn lost(missing: &BTreeMap<String, u64>) -> CliError {
    let first = missing
        .iter()
        .next()
        .map(|(path, media)| format!("media {media} references {path}"))
        .unwrap_or_default();
    let more = match missing.len() {
        0 | 1 => String::new(),
        count => format!(" ({} more files are missing)", count - 1),
    };
    CliError::message(format!(
        "{first}, which the store does not hold, or holds empty{more}"
    ))
}

/// Archive every store file that `stored` does not hold yet. A file that went since the store
/// was listed is left out, and so is `own`, the folder this backup writes in.
fn add_new_files(
    writer: &mut TarWriter<BufWriter<File>>,
    store: &Path,
    own: &Path,
    stored: &mut BTreeMap<String, StoreFile>,
) -> Result<(), CliError> {
    for found in collect_backup_files(store)? {
        if stored.contains_key(&found.relative) || found.path.starts_with(own) {
            continue;
        }
        let digest = match writer.add_file(&store_entry(&found.relative), &found.path) {
            Ok(digest) => digest,
            // `add_file` opens the file before it writes a byte of the entry.
            Err(TarError::Io(error)) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(CliError::message(format!(
                    "cannot archive {}: {error}",
                    found.relative
                )));
            }
        };
        let file = StoreFile {
            path: found.relative.clone(),
            size: digest.size,
            sha256: digest.sha256,
        };
        stored.insert(found.relative, file);
    }
    Ok(())
}

fn require_file(path: &Path, what: &str) -> Result<(), CliError> {
    if path.is_file() {
        Ok(())
    } else {
        Err(CliError::message(format!(
            "no {what} file at {}",
            path.display()
        )))
    }
}

fn require_dir(path: &Path, what: &str) -> Result<(), CliError> {
    if path.is_dir() {
        Ok(())
    } else {
        Err(CliError::message(format!(
            "no {what} directory at {}",
            path.display()
        )))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use omeka_db::ids::{ItemId, ItemSetId, MediaId};
    use omeka_db::repos::{
        ItemFilter, ItemRepo, ItemSetRepo, MediaFilter, MediaRepo, Paging, ValueRepo,
    };
    use omeka_db::rows::{NewItem, NewItemSet, NewMedia, NewResource, NewValue};
    use omeka_media::file_render::ThumbnailType;
    use omeka_media::store::{FileStore, Store, StorePrefix, sha256_hex, storage_path};
    use omeka_media::thumbnailer::thumbnail_path;

    use crate::archive::collect_store_files;
    use crate::commands::restore::{self, RestoreOptions};
    use crate::testing::{TempDb, png_rgb, seeded_db};

    /// One item set with one item carrying a title and an identifier.
    async fn seed_item(db: &TempDb) -> (ItemSetId, ItemId, String) {
        let set = ItemSetRepo::new(&db.pool)
            .create(&NewItemSet::default())
            .await
            .expect("item set")
            .id();
        let items = ItemRepo::new(&db.pool);
        let item = items.create(&NewItem::default()).await.expect("item").id();
        items.add_to_item_set(item, set).await.expect("attach");
        let title = "Round Trip Title".to_string();
        let property = crate::terms::resolve_property(&db.db_pool, "dcterms:title")
            .await
            .expect("title property");
        ValueRepo::new(&db.pool)
            .create(&NewValue {
                resource_id: item.as_resource(),
                property_id: property,
                value_resource_id: None,
                value_annotation_id: None,
                r#type: "literal".to_string(),
                lang: None,
                value: Some(title.clone()),
                uri: None,
                is_public: true,
            })
            .await
            .expect("title value");
        (set, item, title)
    }

    /// One media row with its bytes in the store, as `import media` writes them.
    async fn seed_media(
        db: &TempDb,
        item: ItemId,
        store: &Path,
        name: &str,
        bytes: &[u8],
    ) -> String {
        let file_store = FileStore::new(store, "/files");
        let storage_id = omeka_media::store::new_storage_id().expect("storage id");
        let extension = name.rsplit_once('.').map(|(_, extension)| extension);
        let path = storage_path(StorePrefix::Original, &storage_id, extension);
        file_store.put(bytes, &path, None).expect("store bytes");
        let thumbnails = bytes.starts_with(&[0x89, b'P', b'N', b'G']);
        if thumbnails {
            for kind in ThumbnailType::ALL {
                file_store
                    .put(b"thumb", &thumbnail_path(&storage_id, kind), None)
                    .expect("store thumbnail");
            }
        }
        MediaRepo::new(&db.pool)
            .create(&NewMedia {
                resource: NewResource::default(),
                item_id: item,
                ingester: "upload".to_string(),
                renderer: "file".to_string(),
                data: None,
                source: Some(name.to_string()),
                media_type: Some(if thumbnails {
                    "image/png".to_string()
                } else {
                    "application/pdf".to_string()
                }),
                storage_id: Some(storage_id.clone()),
                extension: extension.map(str::to_string),
                sha256: Some(sha256_hex(bytes)),
                size: Some(bytes.len() as i64),
                has_original: true,
                has_thumbnails: thumbnails,
                position: None,
                lang: None,
                alt_text: None,
            })
            .await
            .expect("media row");
        storage_id
    }

    fn options(db: &TempDb, store: &Path, out: &Path) -> BackupOptions {
        BackupOptions {
            database: db.path.clone().into(),
            store: store.to_path_buf(),
            out: out.to_path_buf(),
        }
    }

    fn count_files(root: &Path) -> usize {
        collect_store_files(root).expect("collect").len()
    }

    /// A seeded database and a store with an original and three thumbnails round
    /// trip: the row counts match, the title survives, the store files come back
    /// byte for byte, and a second restore without `--force` is refused.
    #[tokio::test]
    async fn backup_and_restore_round_trip_the_database_and_the_store() {
        let db = seeded_db().await;
        let (_set, item, title) = seed_item(&db).await;
        let store = tempfile::tempdir().expect("store dir");
        let storage_id = seed_media(&db, item, store.path(), "photo.png", &png_rgb(64, 48)).await;
        seed_media(&db, item, store.path(), "doc.pdf", b"%PDF-1.4 body").await;

        let archive_dir = tempfile::tempdir().expect("archive dir");
        let archive = archive_dir.path().join("backup.tar");
        let report = run(&options(&db, store.path(), &archive))
            .await
            .expect("backup");

        assert!(archive.is_file());
        assert!(report.size > 0);
        assert_eq!(
            report.store_files, 5,
            "one original and three thumbnails, plus a pdf"
        );
        assert_eq!(report.counts["item"], 1);
        assert_eq!(report.counts["media"], 2);

        let target = tempfile::tempdir().expect("target dir");
        let target_db = target.path().join("romeka.db");
        let target_store = target.path().join("files");
        let restore_options = RestoreOptions {
            database: target_db.clone(),
            store: target_store.clone(),
            input: archive.clone(),
            force: false,
        };
        let restored = restore::run(&restore_options).await.expect("restore");

        assert_eq!(restored.counts, report.counts);
        assert_eq!(restored.store_files, report.store_files);
        let expected = count_files(store.path());
        assert_eq!(count_files(&target_store), expected);

        let pool = open_file(&target_db).await.expect("open restored");
        let db = omeka_db::DbPool::from(pool.clone());
        let items = ItemRepo::new(&pool)
            .list(&ItemFilter::default(), &Paging::default())
            .await
            .expect("list items");
        assert_eq!(items.len(), 1);
        let property = crate::terms::resolve_property(&db, "dcterms:title")
            .await
            .expect("title property");
        let values = ValueRepo::new(&pool)
            .list_for_property(items[0].resource.id, property)
            .await
            .expect("list values");
        assert_eq!(values[0].value.as_deref(), Some(title.as_str()));
        assert_eq!(
            MediaRepo::new(&pool)
                .list(&MediaFilter::default(), &Paging::default())
                .await
                .expect("list media")
                .len(),
            2
        );
        pool.close().await;

        let original = storage_path(StorePrefix::Original, &storage_id, Some("png"));
        let stored = std::fs::read(store.path().join(&original)).expect("source bytes");
        assert_eq!(
            std::fs::read(target_store.join(&original)).expect("restored bytes"),
            stored
        );

        let refused = restore::run(&restore_options)
            .await
            .expect_err("a second restore is refused");
        assert!(refused.to_string().contains("--force"), "got {refused}");

        let forced = RestoreOptions {
            force: true,
            ..restore_options.clone()
        };
        restore::run(&forced).await.expect("forced restore");
    }

    /// `--force` mirrors the store: a file the archive does not hold is removed.
    #[tokio::test]
    async fn a_forced_restore_removes_store_files_the_archive_lacks() {
        let db = seeded_db().await;
        let (_set, item, _title) = seed_item(&db).await;
        let store = tempfile::tempdir().expect("store dir");
        seed_media(&db, item, store.path(), "doc.pdf", b"%PDF-1.4 body").await;

        let archive_dir = tempfile::tempdir().expect("archive dir");
        let archive = archive_dir.path().join("backup.tar");
        run(&options(&db, store.path(), &archive))
            .await
            .expect("backup");

        let target = tempfile::tempdir().expect("target dir");
        let target_store = target.path().join("files");
        std::fs::create_dir_all(target_store.join("original")).expect("create store");
        std::fs::write(target_store.join("original/orphan.jpg"), b"orphan").expect("orphan");
        std::fs::write(target_store.join("stale.txt"), b"stale").expect("stale");

        restore::run(&RestoreOptions {
            database: target.path().join("romeka.db"),
            store: target_store.clone(),
            input: archive,
            force: true,
        })
        .await
        .expect("restore");

        assert!(!target_store.join("original/orphan.jpg").exists());
        assert!(!target_store.join("stale.txt").exists());
        let files = collect_store_files(&target_store).expect("collect");
        assert_eq!(files.len(), 1);
    }

    /// The server makes picture tiles again, so an archive holds none. Any other
    /// file under the store is archived, whatever its folder is called.
    #[tokio::test]
    async fn an_archive_holds_no_picture_tiles() {
        let db = seeded_db().await;
        let (_set, item, _title) = seed_item(&db).await;
        let store = tempfile::tempdir().expect("store dir");
        let id = seed_media(&db, item, store.path(), "photo.png", &png_rgb(64, 48)).await;
        let files = FileStore::new(store.path(), "/files");
        for path in [
            format!("iiif/v2/{id}/full/max/0/default.jpg"),
            format!("iiif/{id}/full/max/0/default.jpg"),
            "iiif-notes/kept.txt".to_string(),
            "asset/iiif/kept.txt".to_string(),
        ] {
            files.put(b"bytes", &path, None).expect("put");
        }

        let archive_dir = tempfile::tempdir().expect("archive dir");
        let archive = archive_dir.path().join("backup.tar");
        run(&options(&db, store.path(), &archive))
            .await
            .expect("backup");

        let target = tempfile::tempdir().expect("target dir");
        let restored = target.path().join("files");
        restore::run(&RestoreOptions {
            database: target.path().join("romeka.db"),
            store: restored.clone(),
            input: archive,
            force: false,
        })
        .await
        .expect("restore");
        assert!(!restored.join("iiif").exists());
        assert!(restored.join("iiif-notes/kept.txt").exists());
        assert!(restored.join("asset/iiif/kept.txt").exists());
        assert_eq!(count_files(&restored), 6, "with a picture's own four");
    }

    /// A media row whose file is absent stops the backup, and no archive is left
    /// behind.
    #[tokio::test]
    async fn a_missing_store_file_refuses_the_backup() {
        let db = seeded_db().await;
        let (_set, item, _title) = seed_item(&db).await;
        let store = tempfile::tempdir().expect("store dir");
        let storage_id = seed_media(&db, item, store.path(), "doc.pdf", b"body").await;
        let original = storage_path(StorePrefix::Original, &storage_id, Some("pdf"));
        std::fs::remove_file(store.path().join(&original)).expect("remove original");

        let archive_dir = tempfile::tempdir().expect("archive dir");
        let archive = archive_dir.path().join("backup.tar");
        let error = run(&options(&db, store.path(), &archive))
            .await
            .expect_err("the backup refuses");

        assert!(error.to_string().contains(&original), "got {error}");
        assert!(!archive.exists(), "no archive on a failed run");
        assert_eq!(
            std::fs::read_dir(archive_dir.path())
                .expect("read dir")
                .count(),
            0,
            "the staging directory is removed"
        );
    }

    /// A store of `count` media, each with an original of its own.
    async fn many_media(db: &TempDb, store: &Path, count: usize) -> Vec<(MediaId, PathBuf)> {
        let (_set, item, _title) = seed_item(db).await;
        for _ in 0..count {
            seed_media(db, item, store, "doc.pdf", &[7; 200_000]).await;
        }
        MediaRepo::new(&db.pool)
            .list(&MediaFilter::default(), &Paging::default())
            .await
            .expect("list media")
            .iter()
            .map(|row| {
                let id = row.storage_id.as_deref().expect("storage id");
                let path = storage_path(StorePrefix::Original, id, row.extension.as_deref());
                (row.id(), store.join(path))
            })
            .collect()
    }

    /// Wait until the backup into `folder` has begun to write `name`.
    async fn begun(folder: &Path, name: &str) {
        loop {
            let staged = std::fs::read_dir(folder).expect("list").next();
            if staged.is_some_and(|entry| entry.expect("entry").path().join(name).exists()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// A media whose file goes to a store that the backup does not read.
    async fn media_without_file(db: &TempDb) -> (MediaId, String) {
        let elsewhere = tempfile::tempdir().expect("other store");
        let item = ItemRepo::new(&db.pool)
            .create(&NewItem::default())
            .await
            .expect("item")
            .id();
        let storage_id = seed_media(db, item, elsewhere.path(), "late.pdf", b"late").await;
        let last = MediaRepo::new(&db.pool)
            .list(&MediaFilter::default(), &Paging::default())
            .await
            .expect("list media")
            .iter()
            .find(|row| row.storage_id.as_deref() == Some(&storage_id))
            .expect("the row")
            .id();
        let path = storage_path(StorePrefix::Original, &storage_id, Some("pdf"));
        (last, path)
    }

    /// The first copy of the database names a file that is gone, as it does when a delete is half
    /// done. The row goes too, and the next copy is kept.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_copy_that_names_a_file_the_archive_lacks_is_taken_again() {
        let db = Arc::new(seeded_db().await);
        let store = tempfile::tempdir().expect("store dir");
        many_media(&db, store.path(), 100).await;
        let archive_dir = tempfile::tempdir().expect("archive dir");
        let options = options(&db, store.path(), &archive_dir.path().join("backup.tar"));
        let (folder, rows) = (archive_dir.path().to_path_buf(), Arc::clone(&db));
        let mut deleting = None;
        let report = run_with(&options, async {
            let (id, _path) = media_without_file(&db).await;
            deleting = Some(tokio::spawn(async move {
                begun(&folder, EXPORT_NAME).await;
                // The copy holds the row by now, and the next copy is a quarter of a second away.
                tokio::time::sleep(Duration::from_millis(50)).await;
                MediaRepo::new(&rows.pool).delete(id).await.expect("delete");
            }));
        })
        .await;
        deleting.expect("the row came").await.expect("the delete");
        assert_eq!(report.expect("backup").counts["media"], 100);
    }

    /// A row that names a lost file and comes after the first look is refused by the last one.
    #[tokio::test]
    async fn a_file_missing_in_every_copy_refuses_the_backup() {
        let db = seeded_db().await;
        let store = tempfile::tempdir().expect("store dir");
        many_media(&db, store.path(), 1).await;
        let archive_dir = tempfile::tempdir().expect("archive dir");
        let archive = archive_dir.path().join("backup.tar");
        let mut path = String::new();
        let report = run_with(&options(&db, store.path(), &archive), async {
            path = media_without_file(&db).await.1;
        })
        .await;
        let error = report.expect_err("the backup refuses").to_string();
        assert!(!path.is_empty() && error.contains(&path), "got {error}");
        assert!(!archive.exists());
    }

    /// An original must hold something, unless its row says that it was empty.
    #[tokio::test]
    async fn an_empty_original_refuses_the_backup() {
        let db = seeded_db().await;
        let store = tempfile::tempdir().expect("store dir");
        let (_, file) = many_media(&db, store.path(), 1).await.remove(0);
        std::fs::write(&file, b"").expect("empty the file");
        let archive_dir = tempfile::tempdir().expect("archive dir");
        let archive = archive_dir.path().join("backup.tar");
        let options = options(&db, store.path(), &archive);

        let error = run(&options).await.expect_err("the backup refuses");
        let name = file.file_name().and_then(|name| name.to_str());
        assert!(error.to_string().contains(name.expect("a name")), "{error}");

        sqlx::query("UPDATE media SET size = 0")
            .execute(&db.pool)
            .await
            .expect("a media of an empty file");
        run(&options).await.expect("backup");
    }

    /// Somebody deletes media for as long as the backup runs, the files first and then the row,
    /// as the server does. The archive comes out, and its restore misses nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_backup_while_records_are_deleted_restores_whole() {
        let db = seeded_db().await;
        let store = tempfile::tempdir().expect("store dir");
        // The backup reads in the order of the names, so the last names go while it reads.
        let mut media = many_media(&db, store.path(), 300).await;
        media.sort_by(|left, right| left.1.cmp(&right.1));
        let archive_dir = tempfile::tempdir().expect("archive dir");
        let archive = archive_dir.path().join("backup.tar");
        let folder = archive_dir.path().to_path_buf();
        let pool = db.pool.clone();
        let done = Arc::new(AtomicBool::new(false));
        let ended = Arc::clone(&done);
        let deleting = tokio::spawn(async move {
            begun(&folder, ARCHIVE_NAME).await;
            let mut deleted = 0;
            while let Some((id, file)) = media.pop() {
                if ended.load(Ordering::Relaxed) || media.len() < 20 {
                    break;
                }
                std::fs::remove_file(file).expect("delete the file");
                MediaRepo::new(&pool)
                    .delete(id)
                    .await
                    .expect("delete the row");
                deleted += 1;
            }
            deleted
        });

        let report = run(&options(&db, store.path(), &archive)).await;
        done.store(true, Ordering::Relaxed);
        assert!(deleting.await.expect("deletes") > 0);
        let report = report.expect("backup");

        let target = tempfile::tempdir().expect("target dir");
        let restored = restore::run(&RestoreOptions {
            database: target.path().join("romeka.db"),
            store: target.path().join("files"),
            input: archive,
            force: false,
        })
        .await
        .expect("restore");
        assert_eq!(restored.missing, Vec::<String>::new());
        assert_eq!(restored.counts, report.counts);
    }

    /// A file still being written has no row yet, and its size changes while it is read.
    #[tokio::test]
    async fn an_archive_holds_no_file_still_being_written() {
        let db = seeded_db().await;
        let store = tempfile::tempdir().expect("store dir");
        many_media(&db, store.path(), 1).await;
        let half = store.path().join("original/.new.jpg.0123456789abcdef.tmp");
        std::fs::write(half, b"half").expect("half a file");

        let archive_dir = tempfile::tempdir().expect("archive dir");
        let archive = archive_dir.path().join("backup.tar");
        let report = run(&options(&db, store.path(), &archive))
            .await
            .expect("backup");
        assert_eq!(report.store_files, 1);
    }

    /// The archive is written beside `--out`, so it can lie in the store that it reads.
    #[tokio::test]
    async fn an_archive_written_into_the_store_does_not_hold_itself() {
        let db = seeded_db().await;
        let store = tempfile::tempdir().expect("store dir");
        many_media(&db, store.path(), 1).await;
        let archive = store.path().join("backup.tar");
        let report = run(&options(&db, store.path(), &archive))
            .await
            .expect("backup");
        assert_eq!(report.store_files, 1);
    }

    /// An archive of an older version can lack a file. The restore puts the rest in place and
    /// names it.
    #[tokio::test]
    async fn a_restore_names_a_file_the_archive_lacks() {
        let db = seeded_db().await;
        let store = tempfile::tempdir().expect("store dir");
        let media = many_media(&db, store.path(), 1).await;
        let copy_dir = tempfile::tempdir().expect("copy dir");
        let copy = copy_dir.path().join("romeka.db");
        DatabaseRepo::new(&db.pool)
            .snapshot_into(&copy)
            .await
            .expect("snapshot");
        let archive = copy_dir.path().join("backup.tar");
        let mut writer = TarWriter::new(File::create(&archive).expect("archive"));
        let database = writer.add_file(DATABASE_ENTRY, &copy).expect("database");
        let manifest = Manifest {
            format: FORMAT.to_string(),
            format_version: FORMAT_VERSION,
            created: now_stamp(),
            version: VERSION.to_string(),
            commit: COMMIT.to_string(),
            counts: BTreeMap::new(),
            database: DatabaseEntry {
                entry: DATABASE_ENTRY.to_string(),
                size: database.size,
                sha256: database.sha256,
            },
            store: StoreSection {
                files: Vec::new(),
                size: 0,
                checksum: store_checksum(&[]),
            },
        };
        writer
            .add_bytes(MANIFEST_ENTRY, &manifest.to_json().expect("json"))
            .expect("manifest");
        writer.finish().expect("finish");

        let target = tempfile::tempdir().expect("target dir");
        let restored = restore::run(&RestoreOptions {
            database: target.path().join("romeka.db"),
            store: target.path().join("files"),
            input: archive,
            force: false,
        })
        .await
        .expect("restore");
        let lost = media[0]
            .1
            .strip_prefix(store.path())
            .expect("under the store");
        assert_eq!(restored.missing, [lost.to_str().expect("text")]);
        assert_eq!(restored.counts["media"], 1);
    }

    /// The manifest names the commit, and the counts are the exported copy's.
    #[tokio::test]
    async fn the_manifest_names_the_commit_the_counts_and_the_checksums() {
        let db = seeded_db().await;
        let store = tempfile::tempdir().expect("store dir");
        let archive_dir = tempfile::tempdir().expect("archive dir");
        let archive = archive_dir.path().join("backup.tar");
        run(&options(&db, store.path(), &archive))
            .await
            .expect("backup");

        let manifest = read_manifest(&archive);
        assert_eq!(manifest.format, FORMAT);
        assert_eq!(manifest.format_version, FORMAT_VERSION);
        assert_eq!(manifest.version, VERSION);
        assert!(!manifest.commit.is_empty(), "the manifest names the commit");
        assert_eq!(manifest.counts["vocabulary"], 4);
        assert_eq!(manifest.counts["item"], 0);
        assert_eq!(manifest.database.sha256.len(), 64);
        assert_eq!(manifest.store.files.len(), 0);
        assert_eq!(manifest.store.checksum, store_checksum(&[]));
        assert!(manifest.validate().is_ok());
    }

    /// Read the manifest back out of an archive with the archive reader.
    fn read_manifest(archive: &Path) -> Manifest {
        let file = File::open(archive).expect("open archive");
        let mut reader = crate::tar::TarReader::new(std::io::BufReader::new(file));
        while let Some(entry) = reader.next_entry().expect("next entry") {
            let mut bytes = Vec::new();
            reader.copy_entry(&mut bytes).expect("copy entry");
            if entry.name == MANIFEST_ENTRY {
                return Manifest::from_json(&bytes).expect("parse manifest");
            }
        }
        panic!("the archive holds no manifest");
    }

    /// An extension-less media row still names a file the check finds.
    #[tokio::test]
    async fn a_store_file_without_an_extension_is_referenced() {
        let db = seeded_db().await;
        let (_set, item, _title) = seed_item(&db).await;
        let store = tempfile::tempdir().expect("store dir");
        let row = MediaRepo::new(&db.pool)
            .list(&MediaFilter::default(), &Paging::default())
            .await
            .expect("list");
        assert!(row.is_empty());
        let storage_id = "a".repeat(40);
        FileStore::new(store.path(), "/files")
            .put(
                b"raw",
                &storage_path(StorePrefix::Original, &storage_id, None),
                None,
            )
            .expect("store bytes");
        MediaRepo::new(&db.pool)
            .create(&NewMedia {
                resource: NewResource::default(),
                item_id: item,
                ingester: "upload".to_string(),
                renderer: "file".to_string(),
                data: None,
                source: Some("raw".to_string()),
                media_type: None,
                storage_id: Some(storage_id),
                extension: None,
                sha256: None,
                size: None,
                has_original: true,
                has_thumbnails: false,
                position: None,
                lang: None,
                alt_text: None,
            })
            .await
            .expect("media row");

        let archive_dir = tempfile::tempdir().expect("archive dir");
        let archive = archive_dir.path().join("backup.tar");
        let report = run(&options(&db, store.path(), &archive))
            .await
            .expect("backup");
        assert_eq!(report.store_files, 1);
    }
}
