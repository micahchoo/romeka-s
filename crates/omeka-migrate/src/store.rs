//! The asset file copy: the bytes behind an `asset` row.
//!
//! An upstream `asset` row names a file under `files/asset/<storage_id>[.<extension>]`
//! (`File/TempFile.php::storeAsset`, `File/Store/Local.php`). The row moves through
//! `AssetRepo::create`; this module moves the file, from the source install's `files` directory
//! into the target store, so a migrated thumbnail points at a file the port serves.

use std::path::{Path, PathBuf};

use omeka_db::rows::AssetRow;
use omeka_media::store::{FileStore, Store, StorePrefix, storage_path};

use crate::error::MigrateError;

/// Copy every asset row's stored file from the source store into the target store.
///
/// The storage path is `asset/<storage_id>[.<extension>]`, which [`storage_path`]
/// builds. A source asset whose file is not in the source store stops the run by name, because a
/// silent miss would leave a migrated thumbnail pointing at nothing. It answers once the files are on
/// the disk, so the rows that name them can follow.
pub(crate) fn copy_asset_files(
    assets: &[AssetRow],
    source_root: &Path,
    target_root: &Path,
) -> Result<(), MigrateError> {
    let source = FileStore::new(source_root, "/files");
    copy_into(assets, &source, &FileStore::new(target_root, "/files"))
}

fn copy_into(
    assets: &[AssetRow],
    source: &FileStore,
    target: &dyn Store,
) -> Result<(), MigrateError> {
    let mut copied = Vec::with_capacity(assets.len());
    for asset in assets {
        let storage_path = storage_path(
            StorePrefix::Asset,
            &asset.storage_id,
            asset.extension.as_deref(),
        );
        if !source.exists(&storage_path)? {
            return Err(MigrateError::MissingAssetFile {
                storage_id: asset.storage_id.clone(),
                path: source.local_path(&storage_path)?,
            });
        }
        target.put(
            &source.read(&storage_path)?,
            &storage_path,
            Some(&asset.media_type),
        )?;
        copied.push(storage_path);
    }
    target.settle(&copied)?;
    Ok(())
}

/// The target store root: `target_files` when the caller names one, else `files` beside the target
/// database, the same default `romeka import media` uses.
pub(crate) fn target_store_root(target_path: &Path, target_files: Option<&Path>) -> PathBuf {
    match target_files {
        Some(root) => root.to_path_buf(),
        None => target_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .join("files"),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::Mutex;

    use super::*;
    use omeka_db::ids::{AssetId, UserId};
    use omeka_media::store::{Access, ListedFile, StoreError};

    fn asset(id: u64, storage_id: &str) -> AssetRow {
        AssetRow {
            id: AssetId(id),
            owner_id: Some(UserId(2)),
            name: "logo.png".to_string(),
            media_type: "image/png".to_string(),
            storage_id: storage_id.to_string(),
            extension: Some("png".to_string()),
            alt_text: None,
        }
    }

    fn temp_root(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        std::env::temp_dir().join(format!(
            "romeka-migrate-{}-{tag}-{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn asset_files_copy_from_the_source_store_into_the_target_store() {
        let root = temp_root("assets");
        let source = root.join("source");
        let target = root.join("target");
        let storage = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
        std::fs::create_dir_all(source.join("asset")).expect("create the source store");
        std::fs::write(source.join(format!("asset/{storage}.png")), b"png bytes")
            .expect("write the source asset");

        copy_asset_files(&[asset(77, storage)], &source, &target).expect("copy the asset files");

        assert_eq!(
            std::fs::read(target.join(format!("asset/{storage}.png"))).expect("read the copy"),
            b"png bytes",
            "the asset file is byte-for-byte in the target store"
        );
        std::fs::remove_dir_all(root).expect("clean up");
    }

    #[test]
    fn a_missing_asset_file_names_the_asset_it_could_not_find() {
        let root = temp_root("missing-asset");
        let storage = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";

        let error = copy_asset_files(
            &[asset(77, storage)],
            &root.join("source"),
            &root.join("target"),
        )
        .expect_err("a missing source file stops the copy");

        assert!(
            matches!(error, MigrateError::MissingAssetFile { ref storage_id, .. } if storage_id == storage),
            "the error names the asset: {error:?}"
        );
        assert!(
            !root.join("target").exists(),
            "the target store was not created"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// Lists what it stored and what it was then told to wait for. The disk refuses.
    #[derive(Debug, Default)]
    struct BrokenDisk {
        put: Mutex<Vec<String>>,
        settled: Mutex<Vec<String>>,
    }

    impl Store for BrokenDisk {
        fn put(&self, _: &[u8], path: &str, _: Option<&str>) -> Result<(), StoreError> {
            self.put.lock().unwrap().push(path.to_string());
            Ok(())
        }
        fn settle(&self, paths: &[String]) -> Result<(), StoreError> {
            self.settled.lock().unwrap().extend_from_slice(paths);
            Err(StoreError::Remote {
                path: paths.join(" "),
                message: "the disk is broken".to_string(),
            })
        }
        fn put_stream(
            &self,
            _: &mut dyn std::io::Read,
            _: Option<u64>,
            _: &str,
            _: Option<&str>,
        ) -> Result<u64, StoreError> {
            unimplemented!()
        }
        fn read(&self, _: &str) -> Result<Vec<u8>, StoreError> {
            unimplemented!()
        }
        fn read_range(&self, _: &str, _: std::ops::Range<u64>) -> Result<Vec<u8>, StoreError> {
            unimplemented!()
        }
        fn delete(&self, _: &str) -> Result<bool, StoreError> {
            unimplemented!()
        }
        fn exists(&self, _: &str) -> Result<bool, StoreError> {
            unimplemented!()
        }
        fn size(&self, _: &str) -> Result<Option<u64>, StoreError> {
            unimplemented!()
        }
        fn list(&self, _: &str) -> Result<Vec<ListedFile>, StoreError> {
            unimplemented!()
        }
        fn list_folders(&self, _: &str) -> Result<Vec<String>, StoreError> {
            unimplemented!()
        }
        fn delete_folder(&self, _: &str) -> Result<(), StoreError> {
            unimplemented!()
        }
        fn url(&self, _: &str, _: Access) -> String {
            unimplemented!()
        }
    }

    /// The rows are written only after a copy that ended well.
    #[test]
    fn a_file_the_disk_did_not_take_stops_the_copy() {
        let root = temp_root("broken-disk");
        std::fs::create_dir_all(root.join("asset")).expect("create the source store");
        for name in ["one", "two"] {
            std::fs::write(root.join(format!("asset/{name}.png")), b"png bytes")
                .expect("write the source asset");
        }
        let target = BrokenDisk::default();

        let copied = copy_into(
            &[asset(77, "one"), asset(78, "two")],
            &FileStore::new(&root, "/files"),
            &target,
        );

        assert!(matches!(copied, Err(MigrateError::Store(_))), "{copied:?}");
        let put = target.put.into_inner().unwrap();
        assert_eq!(put.len(), 2);
        assert_eq!(target.settled.into_inner().unwrap(), put);
        std::fs::remove_dir_all(root).expect("clean up");
    }
}
