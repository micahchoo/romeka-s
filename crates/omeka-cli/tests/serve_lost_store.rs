//! `romeka serve` over a store that has none of the files the database names.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use omeka_db::repos::{ItemRepo, MediaRepo};
use omeka_db::rows::{NewItem, NewMedia};
use omeka_db::{migrate, open_file};

async fn three_pictures(at: &Path) {
    let pool = open_file(&at.join("romeka.db")).await.unwrap();
    migrate(&pool).await.unwrap();
    for name in ["one", "two", "three"] {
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
                storage_id: Some(name.to_string()),
                extension: Some("jpg".to_string()),
                has_original: true,
                ..NewMedia::default()
            })
            .await
            .unwrap();
    }
    pool.close().await;
}

fn serve(at: &Path, more: &[&str]) -> (Child, u16) {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let child = Command::new(env!("CARGO_BIN_EXE_romeka"))
        .args(["serve", "-d", "romeka.db", "--store", "files", "--port"])
        .arg(port.to_string())
        .args(more)
        .current_dir(at)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    (child, port)
}

fn answers(child: &mut Child, port: u16) -> bool {
    let until = Instant::now() + Duration::from_secs(30);
    while Instant::now() < until && child.try_wait().unwrap().is_none() {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

#[tokio::test(flavor = "multi_thread")]
async fn a_store_with_none_of_the_files_is_served_only_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    three_pictures(at).await;
    std::fs::create_dir_all(at.join("files/original")).unwrap();

    let (mut lost, port) = serve(at, &[]);
    assert!(!answers(&mut lost, port), "it must not serve");
    let ended = lost.wait_with_output().unwrap();
    assert!(!ended.status.success());
    let said = String::from_utf8(ended.stderr).unwrap();
    assert!(said.contains("none of the 3 files looked for"), "{said}");

    let (mut asked, port) = serve(at, &["--without-files"]);
    assert!(answers(&mut asked, port));
    asked.kill().unwrap();
    asked.wait().unwrap();

    // One file that is there says that this is the store, and that the others are lost files.
    std::fs::write(at.join("files/original/two.jpg"), b"bytes").unwrap();
    let (mut some, port) = serve(at, &[]);
    assert!(answers(&mut some, port));
    some.kill().unwrap();
    some.wait().unwrap();
}
