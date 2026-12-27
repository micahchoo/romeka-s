//! A record says that a file is there only after the disk has it. A store that cannot wait for its
//! disk stands for that disk here: what is written after the wait must then be missing.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::import_site;

use std::sync::atomic::Ordering;
use std::time::Duration;

use import_site::{PNG, Site, jpeg, site};
use serde_json::{Value, json};

const BOUNDARY: &str = "romeka-file-boundary";

/// A multipart body of one JSON `data` field and the picture.
fn form(data: &Value, field: &str) -> Vec<u8> {
    let mut body = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"data\"\r\n\r\n{data}\r\n--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"a.png\"\r\nContent-Type: image/png\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(PNG);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    body
}

async fn send_form(site: &Site, path: &str, data: &Value, field: &str) -> u16 {
    let content_type = format!("multipart/form-data; boundary={BOUNDARY}");
    site.send_raw("POST", path, &content_type, &form(data, field))
        .await
        .status
}

/// How many media and assets there are.
async fn records(site: &Site) -> (i64, i64) {
    sqlx::query_as("SELECT (SELECT COUNT(*) FROM media), (SELECT COUNT(*) FROM asset)")
        .fetch_one(&site.pool)
        .await
        .unwrap()
}

async fn item(site: &Site) -> u64 {
    let made = site.send("POST", "/api/items", Some(json!({}))).await;
    assert_eq!(made.status, 200, "{}", made.body);
    made.json()["o:id"].as_u64().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_import_makes_no_record_of_a_file_that_the_disk_did_not_take() {
    let site = site().await;
    site.write_object("Letters/one.jpg", &jpeg());
    let id = site.draft(|_| {}).await;
    site.store.never_settles.store(true, Ordering::SeqCst);

    let ended = site.run(id).await;

    assert!(site.media().await.is_empty(), "a media row names the file");
    assert_ne!(ended.status.as_str(), "done");
}

/// The wait for the disk is long here: the worker says meanwhile that it is alive, and once another
/// one has the import it writes no record of the file it waited for.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_that_waits_for_the_disk_is_alive_and_writes_only_for_its_own_import() {
    const LONG_AGO: &str = "2000-01-01 00:00:00";
    let site = site().await;
    site.write_object("Letters/one.jpg", &jpeg());
    let id = site.draft(|_| {}).await;
    let gate = site.store.hold_settle();
    site.start(id).await;
    let release = tokio::task::spawn_blocking(move || {
        gate.reached.recv_timeout(Duration::from_secs(30)).unwrap();
        gate.release
    })
    .await
    .unwrap();
    assert!(site.media().await.is_empty(), "the row came first");

    sqlx::query("UPDATE romeka_import SET summary = json_set(summary, '$.heartbeat', ?)")
        .bind(LONG_AGO)
        .execute(&site.pool)
        .await
        .unwrap();
    let beat = async {
        while site.row(id).await.summary.unwrap()["heartbeat"] == LONG_AGO {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(60), beat)
        .await
        .expect("a heartbeat");

    sqlx::query("UPDATE romeka_import SET status = 'run_failed'")
        .execute(&site.pool)
        .await
        .unwrap();
    assert_eq!(site.run(id).await.status.as_str(), "done");
    release.send(()).unwrap();
    site.jobs_ended().await;

    let media = site.media().await;
    let [media] = &media[..] else {
        panic!("{} media of one file", media.len())
    };
    let stored = site.stored_files();
    let originals: Vec<_> = stored
        .iter()
        .filter(|path| path.starts_with("original/"))
        .collect();
    assert_eq!(originals.len(), 1, "{originals:?}");
    assert!(originals[0].contains(media.storage_id.as_deref().unwrap()));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upload_and_an_asset_make_no_record_of_a_file_that_the_disk_did_not_take() {
    let site = site().await;
    let media =
        json!({ "o:ingester": "upload", "file_index": 0, "o:item": { "o:id": item(&site).await } });
    let asset = json!({ "o:name": "Mark" });
    site.store.never_settles.store(true, Ordering::SeqCst);
    assert_ne!(send_form(&site, "/api/media", &media, "file[0]").await, 200);
    assert_ne!(send_form(&site, "/api/assets", &asset, "file").await, 200);
    assert_eq!(records(&site).await, (0, 0));

    site.store.never_settles.store(false, Ordering::SeqCst);
    assert_eq!(send_form(&site, "/api/media", &media, "file[0]").await, 200);
    assert_eq!(send_form(&site, "/api/assets", &asset, "file").await, 200);
    assert_eq!(records(&site).await, (1, 1));
}

/// The staged copy is the only other one, so it goes after the media row is on the disk.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_staged_upload_stays_while_the_disk_does_not_have_its_media() {
    let site = site().await;
    let item = item(&site).await;
    let tus = "application/offset+octet-stream\r\nTus-Resumable: 1.0.0";
    let whole = format!(
        "{tus}\r\nUpload-Length: {}\r\nUpload-Metadata: filename YS5wbmc=",
        PNG.len()
    );
    let made = site
        .send_raw("POST", "/api/romeka/uploads", &whole, b"")
        .await;
    assert_eq!(made.status, 201, "{}", made.body);
    let id: String = sqlx::query_scalar("SELECT id FROM romeka_user_upload")
        .fetch_one(&site.pool)
        .await
        .unwrap();
    let sent = site
        .send_raw(
            "PATCH",
            &format!("/api/romeka/uploads/{id}"),
            &format!("{tus}\r\nUpload-Offset: 0"),
            PNG,
        )
        .await;
    assert_eq!(sent.status, 204, "{}", sent.body);

    let _broken = site.log_cannot_settle().await;
    let media = json!({
        "o:ingester": "upload", "o:item": { "o:id": item }, "o-module-romeka:upload": id,
    });
    let answer = site.send("POST", "/api/media", Some(media)).await;
    assert_eq!(answer.status, 200, "{}", answer.body);
    let kept: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM romeka_user_upload")
        .fetch_one(&site.pool)
        .await
        .unwrap();
    assert_eq!(kept, 1, "the staged copy went first");
}
