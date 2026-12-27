//! [`FileStore`], the local filesystem store (`File/Store/Local.php`).

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};

use super::{
    Access, ListedFile, Store, StoreError, checked_folder, checked_path, copy_out, random_hex,
};

/// How often [`Store::delete_folder`] starts again because another request wrote
/// into the folder meanwhile. On a busy machine a steady writer wins many times
/// in a row, and a folder nobody writes to takes one.
const FOLDER_ATTEMPTS: usize = 64;

/// How many files [`Store::settle`] waits for at once. The disk writes out together what is asked
/// for together, so a few files cost little more than one.
const SETTLED_AT_ONCE: usize = 8;

/// The copy buffer of [`Store::put_stream`]: the most of a stream held at once.
const STREAM_CHUNK: usize = 256 * 1024;

/// A local filesystem file store (`File/Store/Local.php`).
#[derive(Debug, Clone)]
pub struct FileStore {
    root: PathBuf,
    base_uri: String,
}

impl FileStore {
    /// Build a store rooted at `root` (upstream `file_store.local.base_path`)
    /// and served under `base_uri` (upstream `file_store.local.base_uri`).
    #[must_use]
    pub fn new(root: impl Into<PathBuf>, base_uri: impl Into<String>) -> Self {
        Self {
            root: root.into(),
            base_uri: base_uri.into(),
        }
    }

    /// The absolute local path for a storage path, matching `Local::getLocalPath`.
    ///
    /// An illegal path is an error, as upstream rejects a `..` component before
    /// touching the filesystem.
    pub fn local_path(&self, storage_path: &str) -> Result<PathBuf, StoreError> {
        Ok(self.root.join(checked_path(storage_path)?))
    }

    /// The directory of a folder, `None` when it does not exist. A symlink on
    /// the way to it, or in its place, counts as not there: what it points to
    /// is outside the store.
    fn directory(&self, folder: &str) -> Result<Option<PathBuf>, StoreError> {
        let mut dir = self.root.clone();
        for part in checked_folder(folder)?.split('/') {
            dir.push(part);
            match std::fs::symlink_metadata(&dir) {
                Ok(meta) if meta.file_type().is_dir() => {}
                Ok(_) => return Ok(None),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(io(&dir)(error)),
            }
        }
        Ok(Some(dir))
    }

    /// Write through a unique sibling and rename it into place, so the target
    /// is either missing, the old file, or complete. A run that stops between
    /// the two steps leaves only the sibling, which `romeka media sweep` finds.
    fn write_atomic<T>(
        &self,
        storage_path: &str,
        write: impl FnOnce(&mut File) -> std::io::Result<T>,
    ) -> Result<T, StoreError> {
        let path = self.local_path(storage_path)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(io(parent))?;
        }
        let temp = temp_sibling(&path)?;
        let written = File::create(&temp)
            .and_then(|mut file| write(&mut file))
            .and_then(|written| std::fs::rename(&temp, &path).map(|()| written));
        written.map_err(|source| {
            let _ = std::fs::remove_file(&temp);
            StoreError::Io { path, source }
        })
    }
}

impl Store for FileStore {
    fn put(
        &self,
        bytes: &[u8],
        storage_path: &str,
        _media_type: Option<&str>,
    ) -> Result<(), StoreError> {
        self.write_atomic(storage_path, |file| file.write_all(bytes))
    }

    fn put_stream(
        &self,
        reader: &mut dyn Read,
        _size_hint: Option<u64>,
        storage_path: &str,
        _media_type: Option<&str>,
    ) -> Result<u64, StoreError> {
        self.write_atomic(storage_path, |file| {
            let mut buffer = vec![0; STREAM_CHUNK];
            let mut written = 0;
            loop {
                let read = match reader.read(&mut buffer) {
                    Ok(0) => return Ok(written),
                    Ok(read) => read,
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error),
                };
                file.write_all(&buffer[..read])?;
                written += read as u64;
            }
        })
    }

    fn read(&self, storage_path: &str) -> Result<Vec<u8>, StoreError> {
        let path = self.local_path(storage_path)?;
        std::fs::read(&path).map_err(|source| StoreError::Io { path, source })
    }

    fn read_range(&self, storage_path: &str, range: Range<u64>) -> Result<Vec<u8>, StoreError> {
        let path = self.local_path(storage_path)?;
        let mut bytes = Vec::new();
        File::open(&path)
            .and_then(|mut file| {
                file.seek(SeekFrom::Start(range.start))?;
                file.take(range.end.saturating_sub(range.start))
                    .read_to_end(&mut bytes)
            })
            .map_err(|source| StoreError::Io { path, source })?;
        Ok(bytes)
    }

    fn delete(&self, storage_path: &str) -> Result<bool, StoreError> {
        let path = self.local_path(storage_path)?;
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(source) => Err(StoreError::Io { path, source }),
        }
    }

    /// A rename within the root, so the file is at one path or the other.
    fn copy(&self, from: &str, to: &str) -> Result<bool, StoreError> {
        let source = self.local_path(from)?;
        match std::fs::File::open(&source) {
            Ok(mut file) => self.put_stream(&mut file, None, to, None).map(|_| true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(StoreError::Io {
                path: source,
                source: error,
            }),
        }
    }

    fn rename(&self, from: &str, to: &str) -> Result<bool, StoreError> {
        let source = self.local_path(from)?;
        let target = self.local_path(to)?;
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(io(parent))?;
        }
        match std::fs::rename(&source, &target) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && !source.exists() => {
                Ok(false)
            }
            Err(source_error) => Err(StoreError::Io {
                path: source,
                source: source_error,
            }),
        }
    }

    /// The files have their names already: a write ends with the rename. A sync of a renamed file
    /// keeps the name with the bytes on ext4, XFS and Btrfs, so the folder needs none of its own.
    fn settle(&self, paths: &[String]) -> Result<(), StoreError> {
        let settle = |storage_path: &String| {
            let path = self.local_path(storage_path)?;
            File::open(&path)
                .and_then(|file| file.sync_all())
                .map_err(|source| StoreError::Io { path, source })
        };
        for together in paths.chunks(SETTLED_AT_ONCE) {
            let [only] = together else {
                std::thread::scope(|scope| {
                    let settling: Vec<_> = together
                        .iter()
                        .map(|path| scope.spawn(move || settle(path)))
                        .collect();
                    settling.into_iter().try_for_each(|one| match one.join() {
                        Ok(settled) => settled,
                        Err(panic) => std::panic::resume_unwind(panic),
                    })
                })?;
                continue;
            };
            settle(only)?;
        }
        Ok(())
    }

    /// One sync for each folder, however many files moved into it.
    fn settle_names(&self, paths: &[String]) -> Result<(), StoreError> {
        let mut folders = BTreeSet::new();
        for path in paths {
            folders.extend(self.local_path(path)?.parent().map(Path::to_path_buf));
        }
        for folder in folders {
            match File::open(&folder).and_then(|folder| folder.sync_all()) {
                // Nothing moved there.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                settled => settled.map_err(io(&folder))?,
            }
        }
        Ok(())
    }

    fn exists(&self, storage_path: &str) -> Result<bool, StoreError> {
        let path = self.local_path(storage_path)?;
        path.try_exists()
            .map_err(|source| StoreError::Io { path, source })
    }

    /// The file's metadata, so a page that links it prints its size without
    /// reading it.
    fn size(&self, storage_path: &str) -> Result<Option<u64>, StoreError> {
        let path = self.local_path(storage_path)?;
        match std::fs::metadata(&path) {
            Ok(metadata) => Ok(Some(metadata.len())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(StoreError::Io { path, source }),
        }
    }

    /// Symlinks are never followed and never listed: neither a linked folder
    /// nor a linked file is reported, so a caller that deletes what this
    /// returns cannot reach outside the root.
    fn list(&self, prefix: &str) -> Result<Vec<ListedFile>, StoreError> {
        let prefix = prefix.trim_end_matches('/');
        let dir = self.local_path(prefix)?;
        match std::fs::symlink_metadata(&dir) {
            Ok(meta) if meta.file_type().is_dir() => {}
            Ok(_) => return Ok(Vec::new()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(io(&dir)(error)),
        }
        let mut listed = Vec::new();
        for entry in std::fs::read_dir(&dir).map_err(io(&dir))? {
            let entry = entry.map_err(io(&dir))?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            // `DirEntry::metadata` does not follow a symlink.
            let meta = match entry.metadata() {
                Ok(meta) => meta,
                // Another request deleted or renamed it since the folder was read.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(io(&entry.path())(error)),
            };
            if !meta.is_file() {
                continue;
            }
            let modified = meta.modified().map_err(io(&entry.path()))?;
            listed.push(ListedFile {
                storage_path: format!("{prefix}/{name}"),
                modified,
            });
        }
        listed.sort_by(|a, b| a.storage_path.cmp(&b.storage_path));
        Ok(listed)
    }

    fn list_folders(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        let Some(dir) = self.directory(prefix)? else {
            return Ok(Vec::new());
        };
        let mut names = Vec::new();
        for entry in std::fs::read_dir(&dir).map_err(io(&dir))? {
            let entry = entry.map_err(io(&dir))?;
            // `DirEntry::file_type` does not follow a symlink.
            if entry.file_type().is_ok_and(|kind| kind.is_dir())
                && let Ok(name) = entry.file_name().into_string()
            {
                names.push(name);
            }
        }
        names.sort();
        Ok(names)
    }

    /// `remove_dir_all` removes a symlink it meets and never follows it.
    fn delete_folder(&self, folder: &str) -> Result<(), StoreError> {
        self.delete_folder_by(folder, |dir| std::fs::remove_dir_all(dir))
    }

    /// A symlink to the stored file, or a copy where no link can be made.
    fn place(&self, storage_path: &str, at: &Path) -> Result<(), StoreError> {
        #[cfg(unix)]
        {
            let path = self.local_path(storage_path)?;
            // The whole path: the store's may be relative, and a link is read from its own folder.
            let stored = std::fs::canonicalize(&path).map_err(io(&path))?;
            if std::os::unix::fs::symlink(stored, at).is_ok() {
                return Ok(());
            }
        }
        copy_out(self, storage_path, at)
    }

    /// `Local::getUri`. The local store cannot sign, so a signed URL is the
    /// public one; `/files` access control is the web server's.
    fn url(&self, storage_path: &str, _access: Access) -> String {
        format!("{}/{}", self.base_uri, storage_path)
    }
}

impl FileStore {
    /// Remove `folder` with `remove`, again while other requests write into it.
    fn delete_folder_by(
        &self,
        folder: &str,
        mut remove: impl FnMut(&Path) -> std::io::Result<()>,
    ) -> Result<(), StoreError> {
        let mut attempt = 1;
        loop {
            let Some(dir) = self.directory(folder)? else {
                return Ok(());
            };
            match remove(&dir) {
                Ok(()) => return Ok(()),
                // A file came into the folder, or another delete took a part of it.
                Err(error)
                    if attempt < FOLDER_ATTEMPTS
                        && matches!(
                            error.kind(),
                            std::io::ErrorKind::DirectoryNotEmpty | std::io::ErrorKind::NotFound
                        ) =>
                {
                    attempt += 1;
                }
                Err(error) => return Err(io(&dir)(error)),
            }
        }
    }
}

fn io(path: &Path) -> impl Fn(std::io::Error) -> StoreError {
    let path = path.to_path_buf();
    move |source| StoreError::Io {
        path: path.clone(),
        source,
    }
}

/// A unique temporary path beside `path`, on the same filesystem so the rename
/// into place is atomic. The name is random because two containers can write to
/// one store, and their process ids and counters can be equal.
fn temp_sibling(path: &Path) -> Result<PathBuf, StoreError> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    Ok(path.with_file_name(format!(".{name}.{}.tmp", random_hex::<8>()?)))
}

/// Whether `name` is one [`FileStore`] writes a file under until it is whole. No row names such a
/// file: it gets its own name in the end, or it is what a stopped write left.
#[must_use]
pub fn is_unfinished(name: &str) -> bool {
    name.strip_prefix('.')
        .and_then(|rest| rest.strip_suffix(".tmp"))
        .and_then(|rest| rest.rsplit_once('.'))
        .is_some_and(|(_, random)| {
            random.len() == 16 && random.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::file_render::ThumbnailType;
    use crate::store::{StorePrefix, storage_path};

    /// `Local::getLocalPath` and `Local::getUri`: the path relative to the
    /// Omeka root is `files/<prefix>/<name>.<ext>` and the URI is
    /// `/files/<prefix>/<name>.<ext>`.
    #[test]
    fn local_path_and_url_match_upstream_local_store() {
        let store = FileStore::new("/srv/romeka/files", "/files");
        let path = storage_path(StorePrefix::Original, "abc123", Some("jpg"));
        assert_eq!(
            store.local_path(&path).expect("path"),
            PathBuf::from("/srv/romeka/files/original/abc123.jpg")
        );
        assert_eq!(
            store.url(&path, Access::Public),
            "/files/original/abc123.jpg"
        );
    }

    /// A store given by a relative path, or whose folder is a link to another disk.
    #[cfg(unix)]
    #[test]
    fn a_file_is_placed_from_a_relative_store_and_from_a_linked_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let real = dir.path().join("real");
        FileStore::new(&real, "/files")
            .put(b"film", "original/a.mp4", None)
            .expect("put");
        let linked = dir.path().join("linked");
        std::os::unix::fs::symlink("real", &linked).expect("link");
        let here = std::env::current_dir().expect("current folder");
        let up: PathBuf = here.components().skip(1).map(|_| "..").collect();
        let relative = up.join(real.strip_prefix("/").expect("absolute"));
        // Deeper than this process's folder, so the relative path leads elsewhere from there.
        let deep = dir.path().join(up.iter().map(|_| "d").collect::<PathBuf>());
        std::fs::create_dir_all(&deep).expect("folders");
        for (name, root) in [("relative", relative), ("linked", linked)] {
            let at = deep.join(format!("{name}.mp4"));
            let store = FileStore::new(root, "/files");
            store.place("original/a.mp4", &at).expect("place");
            assert_eq!(std::fs::read(&at).expect("read"), b"film", "{name}");
        }
    }

    /// A put leaves the target complete and no temporary sibling, so an
    /// existence check on the target never sees a partial write.
    #[test]
    fn put_writes_the_target_and_no_temporary_file() {
        let root = tempfile::tempdir().expect("tempdir");
        let store = FileStore::new(root.path(), "/files");
        let path = storage_path(
            StorePrefix::Thumbnail(ThumbnailType::Large),
            "abc123",
            Some("jpg"),
        );
        store.put(b"thumb", &path, None).expect("put");
        assert_eq!(store.read(&path).expect("read"), b"thumb");
        let names: Vec<String> = std::fs::read_dir(root.path().join("large"))
            .expect("directory")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names, vec!["abc123.jpg".to_string()]);
    }

    /// Two containers on one store can have the same process id, so a name made from it is not
    /// unique: a write that took another's temporary file would mix the two files' bytes.
    #[test]
    fn a_put_leaves_alone_the_temporary_file_of_a_process_with_the_same_pid() {
        let root = tempfile::tempdir().expect("tempdir");
        let store = FileStore::new(root.path(), "/files");
        store.put(b"old", "access/film.mp4", None).expect("put");
        let other = |serial: u32| {
            root.path().join(format!(
                "access/.film.mp4.{}.{serial}.tmp",
                std::process::id()
            ))
        };
        for serial in 0..3_000 {
            std::fs::write(other(serial), b"half of another copy").expect("another's file");
        }
        store.put(b"new", "access/film.mp4", None).expect("put");
        assert_eq!(store.read("access/film.mp4").expect("read"), b"new");
        for serial in 0..3_000 {
            assert!(other(serial).exists(), "{serial} was taken");
        }
    }

    /// A reader that fails part way leaves nothing at the target.
    #[test]
    fn a_failed_stream_leaves_no_file() {
        struct Failing(bool);
        impl Read for Failing {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                if std::mem::replace(&mut self.0, true) {
                    return Err(std::io::Error::other("source went away"));
                }
                buffer[0] = b'x';
                Ok(1)
            }
        }
        let root = tempfile::tempdir().expect("tempdir");
        let store = FileStore::new(root.path(), "/files");
        let result = store.put_stream(&mut Failing(false), None, "original/partial.bin", None);
        assert!(matches!(result, Err(StoreError::Io { .. })), "{result:?}");
        assert!(!store.exists("original/partial.bin").expect("exists"));
        assert_eq!(
            std::fs::read_dir(root.path().join("original"))
                .expect("directory")
                .count(),
            0,
            "no temporary sibling is left"
        );
    }

    #[test]
    fn an_unfinished_file_is_known_by_its_name() {
        let temp = temp_sibling(Path::new("original/abc.jpg")).expect("name");
        let name = temp.file_name().and_then(|name| name.to_str());
        assert!(is_unfinished(name.expect("text")));
        for kept in [
            "abc.jpg",
            ".hidden.tmp",
            ".abc.jpg.notes.tmp",
            "a.0123456789abcdef.tmp",
        ] {
            assert!(!is_unfinished(kept), "{kept}");
        }
    }

    /// A symlinked file or folder under a prefix is never listed.
    #[cfg(unix)]
    #[test]
    fn list_skips_symlinks() {
        let root = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("outside");
        std::fs::write(outside.path().join("secret"), b"x").expect("secret");
        let store = FileStore::new(root.path(), "/files");
        store.put(b"x", "original/real.jpg", None).expect("put");
        let original = root.path().join("original");
        std::os::unix::fs::symlink(outside.path().join("secret"), original.join("link.jpg"))
            .expect("file link");
        std::os::unix::fs::symlink(outside.path(), root.path().join("asset")).expect("dir link");
        let listed: Vec<String> = store
            .list("original")
            .expect("list")
            .into_iter()
            .map(|file| file.storage_path)
            .collect();
        assert_eq!(listed, ["original/real.jpg"]);
        assert!(store.list("asset").expect("list asset").is_empty());
    }

    /// Neither a linked folder, nor a folder behind a link, nor what a link in a
    /// folder points to is touched.
    #[cfg(unix)]
    #[test]
    fn a_folder_delete_follows_no_symlink() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("outside");
        let secret = outside.path().join("inner/secret");
        std::fs::create_dir(outside.path().join("inner")).expect("inner");
        std::fs::write(&secret, b"x").expect("secret");
        let store = FileStore::new(root.path(), "/files");
        store.put(b"x", "tiles/real/tile.jpg", None).expect("put");
        let tiles = root.path().join("tiles");
        symlink(outside.path(), root.path().join("linked")).expect("parent link");
        symlink(outside.path(), tiles.join("link")).expect("folder link");
        symlink(outside.path(), tiles.join("real/link")).expect("nested link");

        assert_eq!(store.list_folders("tiles").expect("list"), ["real"]);
        assert!(store.list_folders("linked").expect("list").is_empty());
        for folder in ["linked/inner", "tiles/link", "tiles/real"] {
            store.delete_folder(folder).expect("delete");
        }
        assert!(secret.exists());
        assert!(tiles.join("link").exists());
        assert!(!tiles.join("real").exists());
    }

    /// A folder removal in which a tile lands after the folder was emptied, which is where the
    /// system refuses it, for the first `times` removals.
    fn remove_while_tiles_land(
        store: &FileStore,
        times: usize,
    ) -> impl FnMut(&Path) -> std::io::Result<()> {
        let mut landed = 0;
        move |dir| {
            if landed == times {
                return std::fs::remove_dir_all(dir);
            }
            landed += 1;
            std::fs::remove_dir_all(dir)?;
            let tile = format!("tiles/abc/{landed}/tile.jpg");
            store.put(b"x", &tile, None).expect("put a tile");
            std::fs::remove_dir(dir)
        }
    }

    #[test]
    fn a_folder_delete_goes_on_when_files_land_in_it() {
        let root = tempfile::tempdir().expect("tempdir");
        let store = FileStore::new(root.path(), "/files");
        store.put(b"x", "tiles/abc/0/tile.jpg", None).expect("put");
        let last = FOLDER_ATTEMPTS - 1;
        store
            .delete_folder_by("tiles/abc", remove_while_tiles_land(&store, last))
            .expect("delete");
        assert!(store.list_folders("tiles").expect("list").is_empty());
    }

    #[test]
    fn a_folder_delete_goes_on_when_another_one_takes_a_part_of_it() {
        let root = tempfile::tempdir().expect("tempdir");
        let store = FileStore::new(root.path(), "/files");
        store.put(b"x", "tiles/abc/0/tile.jpg", None).expect("put");
        let mut others = 0;
        store
            .delete_folder_by("tiles/abc", |dir| {
                others += 1;
                if others == 1 {
                    return std::fs::remove_dir(dir.join("gone"));
                }
                std::fs::remove_dir_all(dir)
            })
            .expect("delete");
        assert_eq!(others, 2);
        assert!(store.list_folders("tiles").expect("list").is_empty());
    }

    #[test]
    fn a_folder_delete_ends_when_files_never_stop_to_land_in_it() {
        let root = tempfile::tempdir().expect("tempdir");
        let store = FileStore::new(root.path(), "/files");
        store.put(b"x", "tiles/abc/0/tile.jpg", None).expect("put");
        store
            .delete_folder_by("tiles/abc", remove_while_tiles_land(&store, usize::MAX))
            .expect_err("the last attempt says what refused it");
    }

    /// Two uploads share one parts folder, so one request lists it while
    /// another removes its part. The file that went is left out of the list,
    /// and the list does not fail.
    #[test]
    fn list_leaves_out_a_file_deleted_while_it_lists() {
        let root = tempfile::tempdir().expect("tempdir");
        let store = FileStore::new(root.path(), "/files");
        store.put(b"x", "parts/kept", None).expect("put");
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            let other = scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    for at in 0..50 {
                        store
                            .put(b"x", &format!("parts/{at}"), None)
                            .expect("put a part");
                    }
                    for at in 0..50 {
                        store.delete(&format!("parts/{at}")).expect("delete a part");
                    }
                }
            });
            let lists: Vec<_> = (0..2_000).map(|_| store.list("parts")).collect();
            done.store(true, Ordering::Relaxed);
            other.join().expect("the other upload");
            for listed in lists {
                let listed = listed.expect("list");
                assert!(listed.iter().any(|file| file.storage_path == "parts/kept"));
            }
        });
    }
}
