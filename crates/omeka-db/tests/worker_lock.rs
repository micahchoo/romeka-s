//! The lock a worker holds beside its database.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use omeka_db::{DbPool, LockAttempt};

/// A folder of the test's own, removed at its end.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("romeka-lock-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn open(path: &std::path::Path) -> DbPool {
    omeka_db::open_file(path).await.unwrap().into()
}

fn taken(attempt: LockAttempt) -> omeka_db::WorkerLock {
    match attempt {
        LockAttempt::Taken(lock) => lock,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn one_holder_at_a_time_for_each_name_and_the_file_stays() {
    let dir = Dir::new("one");
    let database = dir.join("romeka.db");
    let (one, two) = (open(&database).await, open(&database).await);

    let held = taken(one.try_worker_lock("film").unwrap());
    assert!(matches!(
        two.try_worker_lock("film").unwrap(),
        LockAttempt::Held
    ));
    taken(two.try_worker_lock("check").unwrap());

    drop(held);
    taken(two.try_worker_lock("film").unwrap());
    assert!(dir.join("romeka.db-film.lock").is_file());
}

/// A server that opens the database through a link and a command that opens the file itself.
#[cfg(unix)]
#[tokio::test]
async fn a_link_to_the_database_shares_its_lock() {
    let dir = Dir::new("link");
    let database = dir.join("romeka.db");
    let direct = open(&database).await;
    let link = dir.join("link.db");
    std::os::unix::fs::symlink(&database, &link).unwrap();
    let linked = open(&link).await;

    let _held = taken(direct.try_worker_lock("film").unwrap());
    assert!(matches!(
        linked.try_worker_lock("film").unwrap(),
        LockAttempt::Held
    ));
}

/// The rights are the database's, whatever the mask of the process that came first.
#[cfg(unix)]
#[tokio::test]
async fn the_lock_file_has_the_rights_of_the_database() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = Dir::new("rights");
    let database = dir.join("romeka.db");
    let pool = open(&database).await;
    std::fs::set_permissions(&database, std::fs::Permissions::from_mode(0o666)).unwrap();
    taken(pool.try_worker_lock("film").unwrap());
    let made = std::fs::metadata(dir.join("romeka.db-film.lock")).unwrap();
    assert_eq!(made.permissions().mode() & 0o777, 0o666);
}

#[tokio::test]
async fn a_database_in_memory_has_no_lock() {
    let pool: DbPool = omeka_db::open_memory().await.unwrap().into();
    assert!(matches!(
        pool.try_worker_lock("film").unwrap(),
        LockAttempt::Unsupported
    ));
}
