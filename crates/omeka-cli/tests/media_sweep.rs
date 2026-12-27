//! `romeka media sweep` over a real store: referenced files stay, old orphans go,
//! young orphans and symlinks are left alone, and a second run removes nothing.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs::{self, File};
use std::path::Path;
use std::time::{Duration, SystemTime};

use omeka_cli::commands::install::{InstallOptions, run as install};
use omeka_cli::commands::sweep::{MIN_AGE, SweepOptions, SweepReport, run as sweep};
use omeka_db::ids::ItemId;
use omeka_db::repos::{AssetRepo, ItemRepo, MediaRepo};
use omeka_db::rows::{NewAsset, NewItem, NewMedia};
use tempfile::TempDir;

fn put(root: &Path, relative: &str, age: Duration) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"bytes").unwrap();
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(SystemTime::now() - age)
        .unwrap();
}

struct Fixture {
    dir: TempDir,
    outside: TempDir,
}

impl Fixture {
    fn database(&self) -> std::path::PathBuf {
        self.dir.path().join("romeka.db")
    }
    fn store(&self) -> std::path::PathBuf {
        self.dir.path().join("files")
    }
    fn exists(&self, relative: &str) -> bool {
        fs::symlink_metadata(self.store().join(relative)).is_ok()
    }
    async fn sweep(&self, delete: bool) -> SweepReport {
        sweep(&SweepOptions {
            database: self.database().into(),
            store: Some(self.store()),
            delete,
            force: false,
            min_age: MIN_AGE,
        })
        .await
        .unwrap()
    }
}

async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let database = dir.path().join("romeka.db");
    install(&InstallOptions {
        database: database.clone().into(),
        email: "admin@example.org".to_string(),
        name: "Admin".to_string(),
        password: "a long test password".to_string(),
        title: "Test".to_string(),
        time_zone: "UTC".to_string(),
        locale: "en".to_string(),
    })
    .await
    .unwrap();
    let pool = omeka_db::open_file(&database).await.unwrap();
    let item = ItemRepo::new(&pool)
        .create(&NewItem::default())
        .await
        .unwrap();
    MediaRepo::new(&pool)
        .create(&NewMedia {
            item_id: ItemId::from(item.resource.id.0),
            ingester: "upload".to_string(),
            renderer: "file".to_string(),
            storage_id: Some("kept".to_string()),
            extension: Some("png".to_string()),
            has_original: true,
            has_thumbnails: true,
            ..NewMedia::default()
        })
        .await
        .unwrap();
    AssetRepo::new(&pool)
        .create(&NewAsset {
            owner_id: None,
            name: "logo".to_string(),
            media_type: "image/png".to_string(),
            storage_id: "logo".to_string(),
            extension: Some("png".to_string()),
            alt_text: None,
        })
        .await
        .unwrap();

    let store = dir.path().join("files");
    let old = Duration::from_secs(3600);
    put(&store, "original/kept.png", old);
    for kind in ["large", "medium", "square"] {
        put(&store, &format!("{kind}/kept.jpg"), old);
    }
    put(&store, "asset/logo.png", old);
    // The copies a media's access rows name: one of each kind a worker may have
    // written, including a document's PDF copy.
    put(&store, "access/kept.pdf", old);
    put(&store, "access/kept.mp4", old);
    put(&store, "original/lost.png", old);
    // An access copy whose media is gone is an orphan like any other file.
    put(&store, "access/orphan.pdf", old);
    for kind in ["large", "medium", "square"] {
        put(&store, &format!("{kind}/lost.jpg"), old);
    }
    put(&store, "original/fresh.png", Duration::from_secs(30));
    // A symlinked file and a symlinked directory, both pointing outside the store.
    fs::write(outside.path().join("secret.png"), b"keep me").unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("secret.png"),
        store.join("original/link.png"),
    )
    .unwrap();
    fs::remove_dir_all(store.join("medium")).unwrap();
    std::os::unix::fs::symlink(outside.path(), store.join("medium")).unwrap();
    // Named by no row and old: it would be an orphan if the linked directory were followed.
    fs::write(outside.path().join("lost.jpg"), b"keep me too").unwrap();
    File::options()
        .write(true)
        .open(outside.path().join("lost.jpg"))
        .unwrap()
        .set_modified(SystemTime::now() - old)
        .unwrap();
    Fixture { dir, outside }
}

fn sorted(mut paths: Vec<String>) -> Vec<String> {
    paths.sort();
    paths
}

#[tokio::test]
async fn the_dry_run_lists_exactly_the_old_orphans_and_removes_nothing() {
    let f = fixture().await;
    let report = f.sweep(false).await;
    assert_eq!(
        sorted(report.orphans),
        [
            "access/orphan.pdf",
            "large/lost.jpg",
            "original/lost.png",
            "square/lost.jpg",
        ]
    );
    assert_eq!(report.young, 1);
    assert!(f.exists("original/lost.png"));
}

#[tokio::test]
async fn delete_removes_exactly_the_old_orphans_and_a_second_run_removes_nothing() {
    let f = fixture().await;
    let report = f.sweep(true).await;
    assert_eq!(
        sorted(report.orphans),
        [
            "access/orphan.pdf",
            "large/lost.jpg",
            "original/lost.png",
            "square/lost.jpg",
        ]
    );
    assert!(report.failed.is_empty());
    for gone in [
        "access/orphan.pdf",
        "original/lost.png",
        "large/lost.jpg",
        "square/lost.jpg",
    ] {
        assert!(!f.exists(gone), "{gone} should be gone");
    }
    for kept in [
        "original/kept.png",
        "large/kept.jpg",
        "square/kept.jpg",
        "asset/logo.png",
        "original/fresh.png",
        "original/link.png",
        "access/kept.pdf",
        "access/kept.mp4",
    ] {
        assert!(f.exists(kept), "{kept} should remain");
    }
    let again = f.sweep(true).await;
    assert!(again.orphans.is_empty());
    assert_eq!(again.young, 1);
}

#[tokio::test]
async fn nothing_outside_the_store_is_touched() {
    let f = fixture().await;
    f.sweep(true).await;
    f.sweep(true).await;
    assert_eq!(
        fs::read(f.outside.path().join("secret.png")).unwrap(),
        b"keep me"
    );
    assert_eq!(
        fs::read(f.outside.path().join("lost.jpg")).unwrap(),
        b"keep me too"
    );
    assert!(
        fs::symlink_metadata(f.store().join("medium"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

/// A write that was cut off leaves its temporary file, `.<name>.<random>.tmp` beside the target. The
/// sweep takes an old one away, though its name holds a kept media's, and leaves one still written.
#[tokio::test]
async fn an_old_temporary_file_is_swept_and_a_young_one_stays() {
    let fixture = fixture().await;
    let (old, young) = (
        "access/.kept.mp4.0123456789abcdef.tmp",
        "access/.kept.mp4.fedcba9876543210.tmp",
    );
    put(&fixture.store(), old, Duration::from_secs(3600));
    put(&fixture.store(), young, Duration::from_secs(30));

    let report = fixture.sweep(true).await;

    assert!(report.orphans.contains(&old.to_string()), "{report:?}");
    assert!(!fixture.exists(old));
    assert!(fixture.exists(young));
    assert!(fixture.exists("access/kept.mp4"));
}

/// The store holds no file that this database names, so `--delete` asks for `--force`.
#[tokio::test]
async fn the_database_of_another_installation_removes_nothing_without_force() {
    let f = fixture().await;
    let other = fixture().await;
    let pool = omeka_db::open_file(other.database()).await.unwrap();
    for table in ["media", "asset"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE {table} SET storage_id = 'other-' || storage_id"
        )))
        .execute(&pool)
        .await
        .unwrap();
    }
    pool.close().await;
    let mut wrong = SweepOptions {
        database: other.database().into(),
        store: Some(f.store()),
        delete: true,
        force: false,
        min_age: MIN_AGE,
    };

    let refused = sweep(&wrong).await.expect_err("another store");

    assert!(refused.to_string().contains("--force"), "{refused}");
    for file in ["original/kept.png", "asset/logo.png", "original/lost.png"] {
        assert!(f.exists(file), "{file}");
    }

    // The dry run still lists, and a person who is sure still can.
    wrong.delete = false;
    let listed = sweep(&wrong).await.unwrap().orphans;
    assert!(listed.contains(&"original/kept.png".to_string()));
    (wrong.delete, wrong.force) = (true, true);
    assert_eq!(sweep(&wrong).await.unwrap().orphans, listed);
    assert!(!f.exists("original/kept.png"));
}
