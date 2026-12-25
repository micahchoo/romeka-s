//! The index rows of an item and its files after each kind of save: whole rows, so a text, a
//! title, a visibility or an owner taken from an older copy shows.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use axum::Router;
use axum::http::StatusCode;
use common::{append_key, caller, json_request, router, seeded_pool, send};
use omeka_db::ids::ItemId;
use omeka_db::repos::{FulltextRepo, MediaRepo};
use omeka_db::rows::NewMedia;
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
