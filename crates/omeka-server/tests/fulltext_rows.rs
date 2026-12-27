//! The index rows of an item and its files after each kind of save: whole rows, so a text, a
//! title, a visibility or an owner taken from an older copy shows.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use axum::Router;
use axum::http::StatusCode;
use common::{append_key, caller, get, json_request, router, seeded_pool, send};
use omeka_db::ids::ItemId;
use omeka_db::repos::{FulltextRepo, MediaRepo};
use omeka_db::rows::NewMedia;
use omeka_media::store::FileStore;
use serde_json::{Value, json};
use sqlx::SqlitePool;

async fn write(app: &Router, method: &str, path: &str, body: Value) -> Value {
    let request = json_request(method, &append_key(path), &body.to_string());
    let answer = send(app.clone(), request).await;
    assert_eq!(
        answer.status,
        StatusCode::OK,
        "{method} {path}: {}",
        answer.body
    );
    answer.json()
}

fn title(text: &str) -> Value {
    json!([{ "property_id": "auto", "type": "literal", "@value": text }])
}

fn id(document: &Value) -> u64 {
    document["o:id"].as_u64().unwrap()
}

/// An index row as `(owner, is public, title, text)`.
type Indexed = (Option<u64>, bool, Option<String>, String);

async fn indexed(pool: &SqlitePool, resource: &str, id: u64) -> Option<Indexed> {
    let rows = FulltextRepo::new(pool).list().await.unwrap();
    rows.into_iter()
        .find(|row| row.resource == resource && row.id.0 == id)
        .map(|row| {
            (
                row.owner_id.map(|owner| owner.0),
                row.is_public,
                row.title,
                row.text.unwrap(),
            )
        })
}

fn row(owner: u64, is_public: bool, title: &str, text: &str) -> Option<Indexed> {
    Some((
        Some(owner),
        is_public,
        Some(title.to_string()),
        text.to_string(),
    ))
}

#[tokio::test]
async fn every_save_of_an_item_or_a_file_indexes_what_that_save_stored() {
    let (pool, seed) = seeded_pool().await;
    let other = caller(&pool, "author").await.id.0;
    let app = router(pool.clone());
    let me = seed.user.0;

    let html = |name: &str, body: &str| {
        json!({
            "o:ingester": "html", "html": format!("<p>{body} &amp; more</p>"),
            "dcterms:title": title(name),
        })
    };
    let created = write(
        &app,
        "POST",
        "/api/items",
        json!({
            "dcterms:title": title("Box"),
            "o:media": [html("Front", "one"), html("Back", "two")],
        }),
    )
    .await;
    let item = id(&created);
    let item_path = format!("/api/items/{item}");
    let front = id(&created["o:media"][0]);
    assert_eq!(
        indexed(&pool, "items", item).await,
        row(me, true, "Box", "Box\nFront\none & more\nBack\ntwo & more"),
        "created with two files"
    );
    assert_eq!(
        indexed(&pool, "media", front).await,
        row(me, true, "Front", "Front\none & more")
    );

    write(
        &app,
        "PATCH",
        &item_path,
        json!({
            "dcterms:title": title("Crate"), "o:is_public": false, "o:owner": { "o:id": other },
        }),
    )
    .await;
    assert_eq!(
        indexed(&pool, "items", item).await,
        row(
            other,
            false,
            "Crate",
            "Crate\nFront\none & more\nBack\ntwo & more"
        ),
        "title, visibility and owner in one save"
    );

    let mut side = html("Side", "three");
    side["o:item"] = json!({ "o:id": item });
    let side = id(&write(&app, "POST", "/api/media", side).await);
    assert_eq!(
        indexed(&pool, "items", item).await.unwrap().3,
        "Crate\nFront\none & more\nBack\ntwo & more\nSide\nthree & more",
        "a file added"
    );

    write(
        &app,
        "PATCH",
        &format!("/api/media/{front}"),
        json!({
            "position": 9, "dcterms:title": title("Lid"), "o:is_public": false,
            "o:owner": { "o:id": other },
        }),
    )
    .await;
    assert_eq!(
        indexed(&pool, "media", front).await,
        row(other, false, "Lid", "Lid\none & more"),
        "the file's own row"
    );
    assert_eq!(
        indexed(&pool, "items", item).await.unwrap().3,
        "Crate\nBack\ntwo & more\nSide\nthree & more\nLid\none & more",
        "a file moved to the end and renamed"
    );

    write(&app, "DELETE", &format!("/api/media/{side}"), json!({})).await;
    assert_eq!(indexed(&pool, "media", side).await, None);
    assert_eq!(
        indexed(&pool, "items", item).await,
        row(
            other,
            false,
            "Crate",
            "Crate\nBack\ntwo & more\nLid\none & more"
        ),
        "a file removed"
    );
}

/// `Renderer\Html` is the one renderer with text: an `html` member under another is not indexed.
#[tokio::test]
async fn only_the_html_renderer_gives_a_file_text() {
    let (pool, _) = seeded_pool().await;
    let app = router(pool.clone());
    let item = id(&write(
        &app,
        "POST",
        "/api/items",
        json!({ "dcterms:title": title("Box") }),
    )
    .await);
    let mut files = Vec::new();
    for (renderer, data) in [
        ("file", Some(json!({ "html": "<p>hidden</p>" }))),
        ("html", None),
        ("html", Some(json!({ "html": "<p>shown</p>" }))),
    ] {
        let media = MediaRepo::new(&pool)
            .create(&NewMedia {
                item_id: ItemId(item),
                ingester: renderer.to_string(),
                renderer: renderer.to_string(),
                data,
                ..NewMedia::default()
            })
            .await
            .unwrap();
        files.push(media.id().0);
    }

    // Saving the file writes its own row and then the row of its item.
    for (file, text) in files.into_iter().zip(["", "", "shown"]) {
        write(
            &app,
            "PATCH",
            &format!("/api/media/{file}"),
            json!({ "o:is_public": true }),
        )
        .await;
        assert_eq!(indexed(&pool, "media", file).await.unwrap().3, text);
    }
    assert_eq!(indexed(&pool, "items", item).await.unwrap().3, "Box\nshown");
}

/// The item's index row goes with the item. To write it after each file read the text of all the
/// files left, so the delete of an item with 1,600 files ran into the time limit half way.
#[tokio::test]
async fn deleting_an_item_does_not_index_it_for_each_of_its_files() {
    let (pool, _) = seeded_pool().await;
    let app = router(pool.clone());
    let file = |n: usize| json!({ "o:ingester": "html", "html": format!("<p>leaf{n}</p>") });
    let media: Vec<Value> = (0..5).map(file).collect();
    let item = write(&app, "POST", "/api/items", json!({ "o:media": media })).await["o:id"]
        .as_u64()
        .unwrap();
    let before = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM fulltext_search")
        .fetch_one(&pool)
        .await
        .unwrap();
    for sql in [
        "CREATE TABLE seen (id INTEGER)",
        "CREATE TRIGGER seen_update AFTER UPDATE ON fulltext_search
         BEGIN INSERT INTO seen VALUES (new.id); END",
    ] {
        sqlx::query(sql).execute(&pool).await.unwrap();
    }

    write(&app, "DELETE", &format!("/api/items/{item}"), json!({})).await;

    let count = async |sql: &str| -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    assert_eq!(
        count("SELECT COUNT(*) FROM seen").await,
        0,
        "rows written again"
    );
    assert_eq!(
        count("SELECT COUNT(*) FROM fulltext_search").await,
        before - 6
    );
    assert_eq!(indexed(&pool, "items", item).await, None);
}

/// An item with two files that have text and a third that the store cannot delete: a folder with
/// something in it is in the place of its original.
async fn item_with_a_stuck_file(pool: &SqlitePool, dir: &std::path::Path) -> (Router, u64) {
    let app = common::router_with_store(pool.clone(), FileStore::new(dir, "/files"));
    let html = |text: &str| json!({ "o:ingester": "html", "html": format!("<p>{text}</p>") });
    let body = json!({ "o:media": [html("gone"), html("also gone")] });
    let item = id(&write(&app, "POST", "/api/items", body).await);
    MediaRepo::new(pool)
        .create(&NewMedia {
            item_id: ItemId(item),
            ingester: "upload".to_string(),
            renderer: "file".to_string(),
            storage_id: Some("stuck".to_string()),
            extension: Some("jpg".to_string()),
            has_original: true,
            position: Some(3),
            ..NewMedia::default()
        })
        .await
        .unwrap();
    std::fs::create_dir_all(dir.join("original/stuck.jpg/x")).unwrap();
    (app, item)
}

/// The answer to a delete that must fail.
async fn failed_delete(app: Router, item: u64) -> Value {
    let path = append_key(&format!("/api/items/{item}"));
    let answer = send(app, json_request("DELETE", &path, "{}")).await;
    assert_eq!(answer.status, StatusCode::INTERNAL_SERVER_ERROR);
    answer.json()
}

/// A stored file that cannot be deleted ends the delete with the item and the files not yet
/// reached in place. The item's index row then holds the text of those files only.
#[tokio::test]
async fn a_delete_that_stops_half_way_leaves_the_index_row_of_what_is_left() {
    let (pool, _) = seeded_pool().await;
    let dir = tempfile::tempdir().unwrap();
    let (app, item) = item_with_a_stuck_file(&pool, dir.path()).await;
    let before = indexed(&pool, "items", item).await.unwrap().3;
    assert_eq!(before, "gone\nalso gone");

    failed_delete(app, item).await;

    assert_eq!(indexed(&pool, "items", item).await.unwrap().3, "");
}

/// The files are gone but the row of the item does not go: the same holds.
#[tokio::test]
async fn a_delete_that_stops_at_the_item_leaves_the_index_row_of_what_is_left() {
    let (pool, _) = seeded_pool().await;
    let app = router(pool.clone());
    let body = json!({
        "dcterms:title": title("Box"),
        "o:media": [{ "o:ingester": "html", "html": "<p>gone</p>" }],
    });
    let item = id(&write(&app, "POST", "/api/items", body).await);
    assert_eq!(indexed(&pool, "items", item).await.unwrap().3, "Box\ngone");
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE TRIGGER stay BEFORE DELETE ON resource WHEN old.id = {item}
         BEGIN SELECT RAISE(ABORT, 'the item stays'); END"
    )))
    .execute(&pool)
    .await
    .unwrap();

    failed_delete(app, item).await;

    let text = indexed(&pool, "items", item).await.unwrap().3;
    assert!(!text.contains("gone"), "{text}");
}

/// When the index row cannot be written either, the answer still names what stopped the delete.
#[tokio::test]
async fn a_failed_index_write_does_not_hide_why_the_delete_stopped() {
    let mut answers = Vec::new();
    for index_fails in [false, true] {
        let (pool, _) = seeded_pool().await;
        let dir = tempfile::tempdir().unwrap();
        let (app, item) = item_with_a_stuck_file(&pool, dir.path()).await;
        if index_fails {
            sqlx::query(
                "CREATE TRIGGER broken BEFORE UPDATE ON fulltext_search
                 BEGIN SELECT RAISE(ABORT, 'the index is broken'); END",
            )
            .execute(&pool)
            .await
            .unwrap();
        }
        let answer = failed_delete(app, item).await.to_string();
        answers.push(answer.replace(&dir.path().display().to_string(), "STORE"));
        let text = indexed(&pool, "items", item).await.unwrap().3;
        assert_eq!(text.is_empty(), !index_fails, "{text}");
    }
    assert_eq!(answers[0], answers[1]);
    assert!(!answers[1].contains("the index is broken"));
}

/// A record and its search entry are stored together.
#[tokio::test]
async fn a_save_whose_index_row_is_refused_stores_nothing() {
    let (pool, seed) = seeded_pool().await;
    let app = router(pool.clone());
    sqlx::query(
        "CREATE TRIGGER refuse BEFORE INSERT ON fulltext_search
         BEGIN SELECT RAISE(ABORT, 'refused'); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    for path in [
        format!("/api/items/{}", seed.item.0),
        format!("/api/item_sets/{}", seed.item_set.0),
        format!("/api/media/{}", seed.media.0),
    ] {
        let read = async || {
            let answer = send(app.clone(), get(&append_key(&path), false)).await;
            answer.json()
        };
        let before = read().await;
        let body = json!({ "o:is_public": false });
        let patch = json_request("PATCH", &append_key(&path), &body.to_string());
        let answer = send(app.clone(), patch).await;
        assert_eq!(answer.status, StatusCode::INTERNAL_SERVER_ERROR, "{path}");
        assert_eq!(read().await, before, "{path}");
    }
}
