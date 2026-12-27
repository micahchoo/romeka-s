//! `POST /api/romeka/fields`: one field for one label, in any script, under a local name that
//! Omeka S reads (`Vocabulary::TERM_REGEX`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use axum::Router;
use axum::http::StatusCode;
use serde_json::{Value, json};

use common::{Answer, append_key, caller, get, json_request, router, seeded_pool, send};

async fn field_as(app: &Router, uri: &str, label: &str) -> Answer {
    let body = json!({ "o:label": label }).to_string();
    send(app.clone(), json_request("POST", uri, &body)).await
}

/// The id and the term of the field with `label`.
async fn field(app: &Router, label: &str) -> (Value, Value) {
    let answer = field_as(app, &append_key("/api/romeka/fields"), label).await;
    assert_eq!(answer.status, StatusCode::OK, "{label}: {}", answer.body);
    let field = answer.json();
    (field["o:id"].clone(), field["o:term"].clone())
}

#[tokio::test]
async fn each_label_gets_a_field_of_its_own_and_finds_it_again() {
    let (pool, _) = seeded_pool().await;
    let app = router(pool);

    let author = field(&app, "लेखक").await;
    let place = field(&app, "स्थान").await;
    let kannada = field(&app, "ಸ್ಥಳ").await;
    assert_eq!(author.1, "local:field");
    assert_eq!(place.1, "local:field2");
    assert_eq!(kannada.1, "local:field3");
    assert_eq!(field(&app, "Shelf mark").await.1, "local:shelfMark");
    assert_eq!(field(&app, "Edition").await.1, "local:edition");
    assert_eq!(field(&app, "Édition").await.1, "local:edition2");

    assert_eq!(field(&app, " स्थान ").await, place);
    assert_eq!(field(&app, "shelf-mark").await.1, "local:shelfMark");

    // The name is a term upstream reads, so the filter by term finds the field.
    let found = send(app, get("/api/properties?term=local:field2", false)).await;
    assert_eq!(found.json()[0]["o:label"], "स्थान", "{}", found.body);
}

#[tokio::test]
async fn labels_sent_at_the_same_time_get_different_names() {
    let (pool, _) = seeded_pool().await;
    let app = router(pool);
    let (a, b, c) = tokio::join!(field(&app, "लेखक"), field(&app, "स्थान"), field(&app, "रंग"));
    let mut terms = [a.1.to_string(), b.1.to_string(), c.1.to_string()];
    terms.sort();
    assert_eq!(
        terms,
        ["\"local:field\"", "\"local:field2\"", "\"local:field3\""]
    );
}

#[tokio::test]
async fn a_field_with_another_name_is_found_by_its_label() {
    let (pool, _) = seeded_pool().await;
    let app = router(pool);
    let vocabulary = send(
        app.clone(),
        json_request(
            "POST",
            &append_key("/api/vocabularies"),
            &json!({ "o:namespace_uri": "urn:romeka:local#", "o:prefix": "local", "o:label": "Local",
                "o:property": [{ "o:local_name": "सथान", "o:label": "स्थान" }] })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(vocabulary.status, StatusCode::OK, "{}", vocabulary.body);
    assert_eq!(field(&app, "स्थान").await.1, "local:सथान");
}

#[tokio::test]
async fn a_label_is_required_and_a_new_field_needs_the_right_to_make_one() {
    let (pool, _) = seeded_pool().await;
    let editor = caller(&pool, "editor").await;
    let app = router(pool);
    let empty = field_as(&app, &append_key("/api/romeka/fields"), "  ").await;
    assert_eq!(empty.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        empty.json()["errors"]["o:label"].is_array(),
        "{}",
        empty.body
    );

    let uri = editor.uri("/api/romeka/fields");
    let refused = field_as(&app, &uri, "लेखक").await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    let made = field(&app, "लेखक").await;
    let found = field_as(&app, &uri, "लेखक").await;
    assert_eq!(found.json()["o:id"], made.0, "{}", found.body);
}
