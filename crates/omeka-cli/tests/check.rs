//! `romeka check` and the record that `romeka backup` leaves for it.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::process::{Command, Output};

use omeka_db::open_file;
use omeka_db::repos::{ItemRepo, MediaRepo};
use omeka_db::rows::{NewItem, NewMedia};

fn romeka(args: &[&str], dir: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_romeka"))
        .args(args)
        .current_dir(dir)
        .env_remove("ROMEKA_DATABASE_URL")
        .output()
        .expect("run romeka")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backup_that_was_refused_is_said_until_one_is_made() {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    let account = [
        "--email",
        "a@example.org",
        "--name",
        "A",
        "--password",
        "made-up-password",
    ];
    let installed = romeka(
        &[&["install", "-d", "romeka.db"][..], &account[..]].concat(),
        at,
    );
    assert!(installed.status.success(), "{installed:?}");
    let pool = open_file(&at.join("romeka.db")).await.unwrap();
    let item = ItemRepo::new(&pool)
        .create(&NewItem::default())
        .await
        .unwrap()
        .id();
    MediaRepo::new(&pool)
        .create(&NewMedia {
            item_id: item,
            ingester: "upload".to_string(),
            renderer: "file".to_string(),
            storage_id: Some("lost".to_string()),
            extension: Some("txt".to_string()),
            has_original: true,
            ..NewMedia::default()
        })
        .await
        .unwrap();
    pool.close().await;
    std::fs::create_dir_all(at.join("files/original")).unwrap();
    let check = || {
        let output = romeka(&["check", "-d", "romeka.db", "--store", "files"], at);
        (
            output.status.code(),
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };
    let backup = |out: &str| {
        romeka(
            &[
                "backup",
                "-d",
                "romeka.db",
                "--store",
                "files",
                "--out",
                out,
            ],
            at,
        )
    };

    assert!(!backup("one.tar").status.success());
    let (code, out, err) = check();
    assert_eq!((code, out.as_str()), (Some(1), ""), "{err}");
    assert!(
        err.contains("original/lost.txt, which the store does not hold"),
        "{err}"
    );
    assert!(
        err.contains("1 of the 1 stored files looked at are missing"),
        "{err}"
    );

    std::fs::write(at.join("files/original/lost.txt"), b"found").unwrap();
    assert!(backup("two.tar").status.success());
    assert_eq!(check(), (Some(0), "ok\n".to_string(), String::new()));
}
