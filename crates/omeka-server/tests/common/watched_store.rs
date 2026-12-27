//! A local store that tells a test about each read and each write.

use std::io::Read;
use std::ops::Range;

use omeka_media::store::{Access, FileStore, ListedFile, Store, StoreError};

/// Runs `on_read` with the storage path before each [`Store::read`], and
/// `on_range` before each [`Store::read_range`]. They run on the reading thread,
/// so they may wait there, or panic.
pub struct WatchedStore<F> {
    pub inner: FileStore,
    pub on_read: F,
    pub on_range: fn(&str),
    /// Runs with the storage path and the byte count after each write, on the
    /// writing thread, so it may wait there.
    pub on_write: Option<OnWrite>,
    /// Runs with the storage path before each delete, on the deleting thread. The
    /// store refuses when it answers false.
    pub on_delete: Option<OnDelete>,
}

pub type OnWrite = Box<dyn Fn(&str, u64) + Send + Sync>;
pub type OnDelete = Box<dyn Fn(&str) -> bool + Send + Sync>;

impl<F> WatchedStore<F> {
    fn wrote(&self, path: &str, bytes: u64) {
        if let Some(on_write) = &self.on_write {
            on_write(path, bytes);
        }
    }
}

impl<F> std::fmt::Debug for WatchedStore<F> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.inner.fmt(formatter)
    }
}

impl<F: Fn(&str) + Send + Sync> Store for WatchedStore<F> {
    fn put(&self, bytes: &[u8], path: &str, media_type: Option<&str>) -> Result<(), StoreError> {
        self.inner.put(bytes, path, media_type)?;
        self.wrote(path, bytes.len() as u64);
        Ok(())
    }

    fn put_stream(
        &self,
        reader: &mut dyn Read,
        size_hint: Option<u64>,
        path: &str,
        media_type: Option<&str>,
    ) -> Result<u64, StoreError> {
        let bytes = self.inner.put_stream(reader, size_hint, path, media_type)?;
        self.wrote(path, bytes);
        Ok(bytes)
    }

    fn read(&self, path: &str) -> Result<Vec<u8>, StoreError> {
        (self.on_read)(path);
        self.inner.read(path)
    }

    fn read_range(&self, path: &str, range: Range<u64>) -> Result<Vec<u8>, StoreError> {
        (self.on_range)(path);
        self.inner.read_range(path, range)
    }

    fn delete(&self, path: &str) -> Result<bool, StoreError> {
        if self.on_delete.as_ref().is_some_and(|may| !may(path)) {
            return Err(StoreError::Io {
                path: path.into(),
                source: std::io::Error::other("refused"),
            });
        }
        self.inner.delete(path)
    }

    fn exists(&self, path: &str) -> Result<bool, StoreError> {
        self.inner.exists(path)
    }

    fn size(&self, path: &str) -> Result<Option<u64>, StoreError> {
        self.inner.size(path)
    }

    fn list(&self, prefix: &str) -> Result<Vec<ListedFile>, StoreError> {
        self.inner.list(prefix)
    }

    fn list_folders(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        self.inner.list_folders(prefix)
    }

    fn delete_folder(&self, folder: &str) -> Result<(), StoreError> {
        self.inner.delete_folder(folder)
    }

    fn url(&self, path: &str, access: Access) -> String {
        self.inner.url(path, access)
    }
}
