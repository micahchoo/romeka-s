//! A lock a worker holds while it works, which the kernel frees however the worker ends.
//!
//! A process id says nothing about a process in another container, and after a restart another
//! process can have it. A lock on a file beside the database says it: every process that opens this
//! SQLite file runs on one kernel (its write-ahead log needs shared memory), so they all see it.
//!
//! The file is never the database itself: closing a second descriptor on that drops SQLite's own
//! locks. It is never deleted: a process that made it again would lock another file.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

use crate::{DbError, DbPool};

/// Held until dropped, or until the process ends.
#[derive(Debug)]
pub struct WorkerLock {
    file: File,
}

impl Drop for WorkerLock {
    /// To close the file is not enough: a program that this process starts at the same moment holds
    /// a copy of it until its own code runs, and the lock would last as long as the copy.
    fn drop(&mut self) {
        // If this fails, the lock goes when the last copy closes.
        let _ = self.file.unlock();
    }
}

/// What one try for a lock found.
#[derive(Debug)]
pub enum LockAttempt {
    /// Nobody held it, so no worker is alive while the caller keeps it.
    Taken(WorkerLock),
    /// Somebody holds it: a worker that runs, one that has just ended its row, or a caller that
    /// takes back what a dead one left.
    Held,
    /// This database has no place for one: it is in memory, or on a MySQL or MariaDB server.
    Unsupported,
}

impl DbPool {
    /// Try once for the lock `name` of this database.
    ///
    /// # Errors
    /// The lock file cannot be opened or locked.
    pub fn try_worker_lock(&self, name: &str) -> Result<LockAttempt, DbError> {
        #[cfg_attr(not(feature = "mysql"), allow(irrefutable_let_patterns))]
        let Self::Sqlite(pool) = self else {
            return Ok(LockAttempt::Unsupported);
        };
        try_lock(pool.connect_options().get_filename(), name)
            .map_err(|error| DbError::from(sqlx::Error::Io(error)))
    }
}

fn try_lock(database: &Path, name: &str) -> io::Result<LockAttempt> {
    // A link to the database and the database are one install.
    let database = match database.canonicalize() {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(LockAttempt::Unsupported);
        }
        Err(error) => return Err(error),
    };
    let file = open(&database, name)?;
    match file.try_lock() {
        Ok(()) => Ok(LockAttempt::Taken(WorkerLock { file })),
        Err(TryLockError::WouldBlock) => Ok(LockAttempt::Held),
        // A file system without locks.
        Err(TryLockError::Error(error)) if error.kind() == io::ErrorKind::Unsupported => {
            Ok(LockAttempt::Unsupported)
        }
        Err(TryLockError::Error(error)) => Err(error),
    }
}

/// Open the lock file, made on first use. A lock needs no right to write, so a file that exists is
/// opened to read.
fn open(database: &Path, name: &str) -> io::Result<File> {
    let mut path = database.as_os_str().to_os_string();
    path.push(format!("-{name}.lock"));
    let path = PathBuf::from(path);
    match File::open(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        opened => return opened,
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)?;
    share(&file, database);
    Ok(file)
}

/// Give a new lock file the owner and the rights of the database, as SQLite gives its own side
/// files: a command run as root must not leave one the server cannot open. A process that may not
/// change the owner made the file as itself, which is the owner wanted.
fn share(file: &File, database: &Path) {
    let Ok(like) = database.metadata() else {
        return;
    };
    let _ = file.set_permissions(like.permissions());
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, fchown};
        let _ = fchown(file, Some(like.uid()), Some(like.gid()));
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_dropped_lock_is_free_while_a_started_program_holds_a_copy_of_its_file() {
        let path = std::env::temp_dir().join(format!("romeka-lock-copy-{}", std::process::id()));
        let file = File::create(&path).unwrap();
        file.try_lock().unwrap();
        let lock = WorkerLock { file };
        let copy = lock.file.try_clone().unwrap();
        let other = File::open(&path).unwrap();
        assert!(matches!(other.try_lock(), Err(TryLockError::WouldBlock)));

        drop(lock);

        let free = other.try_lock();
        drop(copy);
        std::fs::remove_file(&path).unwrap();
        assert!(free.is_ok(), "{free:?}");
    }
}
