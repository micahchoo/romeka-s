//! An import and its undo while other people save the same records.
//!
//! MySQL and MariaDB end one of two writes that wait for each other. Each test makes that happen
//! to the run: another write holds the search row of a record, and asks for the record once the
//! run has it. SQLite has one writer at a time, so these run only when `ROMEKA_MYSQL_URL` names a
//! server (no database); they print `SKIP` otherwise.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::import_site;
use crate::mysql_site;

use std::time::{Duration, Instant};

use import_site::{jpeg, write};
use mysql_site::Site;
use serde_json::{Value, json};

/// Start a job at `path` and let its write of `item` meet another one that it loses to.
async fn loses(site: &Site, item: u64, path: &str, body: Value) {
    let mut other = site.pool.begin().await.unwrap();
    // The server ends the write that has changed the fewest rows.
    for row in 0..300 {
        sqlx::query("INSERT INTO session (id, modified, data) VALUES (?, 0, '')")
            .bind(format!("{path} {row}"))
            .execute(&mut *other)
            .await
            .unwrap();
    }
    let search = "SELECT id FROM fulltext_search WHERE id = ? AND resource = 'items' FOR UPDATE";
    let held = sqlx::query(search).bind(item).fetch_all(&mut *other).await;
    assert_eq!(held.unwrap().len(), 1);
    site.send("POST", path, body).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    let free = "SELECT id FROM resource WHERE id = ? FOR UPDATE SKIP LOCKED";
    while let [_] = &sqlx::query(free)
        .bind(item)
        .fetch_all(&site.pool)
        .await
        .unwrap()[..]
    {
        assert!(Instant::now() < deadline, "the run never took the item");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    sqlx::query("SELECT id FROM resource WHERE id = ? FOR UPDATE")
        .bind(item)
        .execute(&mut *other)
        .await
        .expect("the run is the one that loses");
    other.commit().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_import_and_its_undo_go_on() {
    let Some(site) = Site::new("import").await else {
        return;
    };
    write(&site.archive, "Letters/letter-1_front.jpg", &jpeg());
    let (id, go) = site.draft(None, "First").await;
    let path = format!("/api/romeka/imports/{id}");
    site.send("POST", &format!("{path}/run"), go).await;
    let made = site.settled(&path).await;
    assert_eq!(made["status"], "done", "{made}");
    let item = site.get("/api/items").await[0]["o:id"].as_u64().unwrap();
    assert_eq!(site.title(item).await, "First");

    let (id, go) = site.draft(Some("update"), "Second").await;
    let path = format!("/api/romeka/imports/{id}");
    loses(&site, item, &format!("{path}/run"), go).await;
    let updated = site.settled(&path).await;
    assert_eq!(updated["status"], "done", "{updated}");
    assert_eq!(updated["summary"]["failures"], json!([]), "{updated}");
    assert_eq!(site.title(item).await, "Second");

    loses(
        &site,
        item,
        &format!("{path}/undo"),
        json!({ "force": "all" }),
    )
    .await;
    let undone = site.settled(&path).await;
    assert_eq!(undone["status"], "undone", "{undone}");
    assert_eq!(site.title(item).await, "First");
    site.drop().await;
}
