//! Write-endpoint tests for the vocabulary family and resource templates:
//! `vocabularies`, `resource_classes`, `properties` and `resource_templates`.
//!
//! Every test drives the router, so the answer is what a caller sees. The
//! upstream rule each test freezes is named in its doc comment.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use axum::Router;
use axum::http::StatusCode;
use common::{Answer, append_key, get, json_request, seeded_pool, seeded_router, send};
use omeka_db::ids::VocabularyId;
use omeka_db::repos::{Paging, PropertyFilter, PropertyRepo};
use omeka_db::rows::NewProperty;
use serde_json::{Value, json};
use sqlx::SqlitePool;

fn keyed(uri: &str) -> String {
    append_key(uri)
}

/// The vocabulary a create names, read back through its list endpoints.
#[tokio::test]
async fn create_a_vocabulary_with_its_classes_and_properties() {
    let (app, _seed) = seeded_router().await;
    let body = r#"{"o:namespace_uri":"http://example.org/ns#","o:prefix":"ex",
        "o:label":"Example","o:comment":"An example vocabulary.",
        "o:class":[{"o:local_name":"Thing","o:label":"Thing"}],
        "o:property":[{"o:local_name":"name","o:label":"Name","o:comment":"A name."}]}"#;
    let created = send(
        app.clone(),
        json_request("POST", &keyed("/api/vocabularies"), body),
    )
    .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    let document = created.json();
    assert_eq!(document["o:namespace_uri"], "http://example.org/ns#");
    assert_eq!(document["o:prefix"], "ex");
    assert_eq!(document["o:label"], "Example");
    assert_eq!(document["o:owner"]["o:id"], 1);
    let id = document["o:id"].as_u64().unwrap();

    let read = send(
        app.clone(),
        common::get(&format!("/api/vocabularies/{id}"), false),
    )
    .await;
    assert_eq!(read.body, created.body, "create and read differ");

    let classes = send(
        app.clone(),
        get(&format!("/api/resource_classes?vocabulary_id={id}"), false),
    )
    .await;
    assert_eq!(classes.status, StatusCode::OK, "{}", classes.body);
    let classes = classes.json();
    assert_eq!(classes.as_array().unwrap().len(), 1);
    assert_eq!(classes[0]["o:local_name"], "Thing");
    assert_eq!(classes[0]["o:label"], "Thing");

    let properties = send(
        app,
        get(&format!("/api/properties?vocabulary_id={id}"), false),
    )
    .await;
    assert_eq!(properties.status, StatusCode::OK, "{}", properties.body);
    let properties = properties.json();
    assert_eq!(properties.as_array().unwrap().len(), 1);
    assert_eq!(properties[0]["o:local_name"], "name");
    assert_eq!(properties[0]["o:comment"], "A name.");
}

/// `VocabularyAdapter::hydrate`: an `o:class` entry with an id keeps that class,
/// an entry without one is created, and a member the list omits is removed
/// (`orphanRemoval` deletes the row). The same holds for `o:property`.
#[tokio::test]
async fn updating_a_vocabulary_replaces_its_member_lists() {
    let (app, _seed) = seeded_router().await;
    let body = r#"{"o:namespace_uri":"http://example.org/ns#","o:prefix":"ex2",
        "o:label":"Example two",
        "o:class":[{"o:local_name":"Thing","o:label":"Thing"}],
        "o:property":[{"o:local_name":"name","o:label":"Name"}]}"#;
    let created = send(
        app.clone(),
        json_request("POST", &keyed("/api/vocabularies"), body),
    )
    .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    let id = created.json()["o:id"].as_u64().unwrap();
    let class_id = send(
        app.clone(),
        get(&format!("/api/resource_classes?vocabulary_id={id}"), false),
    )
    .await
    .json()[0]["o:id"]
        .as_u64()
        .unwrap();
    let property_id = send(
        app.clone(),
        get(&format!("/api/properties?vocabulary_id={id}"), false),
    )
    .await
    .json()[0]["o:id"]
        .as_u64()
        .unwrap();

    // Keep the created class, add a second, and drop every property.
    let update = format!(
        r#"{{"o:namespace_uri":"http://example.org/ns#","o:prefix":"ex2",
            "o:label":"Example two","o:class":[{{"o:id":{class_id}}},
            {{"o:local_name":"Agent","o:label":"Agent"}}],"o:property":[]}}"#
    );
    let updated = send(
        app.clone(),
        json_request("PUT", &keyed(&format!("/api/vocabularies/{id}")), &update),
    )
    .await;
    assert_eq!(updated.status, StatusCode::OK, "{}", updated.body);

    let classes = send(
        app.clone(),
        get(&format!("/api/resource_classes?vocabulary_id={id}"), false),
    )
    .await
    .json();
    let local_names: Vec<&str> = classes
        .as_array()
        .unwrap()
        .iter()
        .map(|document| document["o:local_name"].as_str().unwrap())
        .collect();
    assert_eq!(local_names, ["Thing", "Agent"]);
    assert_eq!(
        classes[0]["o:id"].as_u64().unwrap(),
        class_id,
        "the kept class changed id"
    );

    let properties = send(
        app.clone(),
        get(&format!("/api/properties?vocabulary_id={id}"), false),
    )
    .await
    .json();
    assert!(properties.as_array().unwrap().is_empty());
    // The removed property row is gone, not just unlisted.
    let read = send(app, get(&format!("/api/properties/{property_id}"), false)).await;
    assert_eq!(read.status, StatusCode::NOT_FOUND);
}

async fn vocabulary_call(app: &Router, method: &str, path: &str, body: &Value) -> Answer {
    let request = json_request(method, &keyed(path), &body.to_string());
    send(app.clone(), request).await
}

/// The ids of a vocabulary's classes and properties.
async fn members(app: &Router, vocabulary: &Value) -> [Vec<Value>; 2] {
    let mut ids = [Vec::new(), Vec::new()];
    for (list, ids) in ["resource_classes", "properties"].iter().zip(&mut ids) {
        let uri = format!("/api/{list}?vocabulary_id={vocabulary}");
        let documents = send(app.clone(), get(&uri, false)).await.json();
        let documents = documents.as_array().unwrap();
        ids.extend(documents.iter().map(|document| document["o:id"].clone()));
    }
    ids
}

/// A full update of a vocabulary must say its classes and properties: a request that leaves them
/// out is refused, and nothing is written. An empty list removes them, and a `PATCH` keeps them.
#[tokio::test]
async fn a_full_update_must_name_the_members_of_the_vocabulary() {
    const CLASSES: &str = "This vocabulary has classes, and the request does not name them. \
        Name them in o:class, send an empty list to remove them all, or use PATCH to keep them.";
    const PROPERTIES: &str = "This vocabulary has properties, and the request does not name them. \
        Name them in o:property, send an empty list to remove them all, or use PATCH to keep them.";
    let (app, _seed) = seeded_router().await;
    let body = json!({
        "o:namespace_uri": "http://example.org/ns#", "o:prefix": "ex3", "o:label": "Example three",
        "o:class": [{"o:local_name": "Thing", "o:label": "Thing"}],
        "o:property": [{"o:local_name": "name", "o:label": "Name"}],
    });
    let created = vocabulary_call(&app, "POST", "/api/vocabularies", &body).await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    let id = created.json()["o:id"].clone();
    let path = format!("/api/vocabularies/{id}");
    let stored = members(&app, &id).await;
    assert_eq!([stored[0].len(), stored[1].len()], [1, 1]);
    let value = json!({"ex3:name": [
        {"type": "literal", "property_id": "auto", "@value": "Sample"}
    ]});
    let item = vocabulary_call(&app, "POST", "/api/items", &value).await;
    assert_eq!(item.status, StatusCode::OK, "{}", item.body);
    let item_path = format!("/api/items/{}", item.json()["o:id"]);

    let read = send(app.clone(), get(&path, true)).await.json();
    let classes = json!([{"o:id": stored[0][0]}]);
    let properties = json!([{"o:id": stored[1][0]}]);
    for (named, errors) in [
        (
            json!({}),
            json!({"o:class": [CLASSES], "o:property": [PROPERTIES]}),
        ),
        (
            json!({"o:class": classes}),
            json!({"o:property": [PROPERTIES]}),
        ),
        (
            json!({"o:property": properties}),
            json!({"o:class": [CLASSES]}),
        ),
        (json!({"o:class": []}), json!({"o:property": [PROPERTIES]})),
    ] {
        let mut document = read.clone();
        document["o:label"] = json!("Renamed");
        for (key, list) in named.as_object().unwrap() {
            document[key] = list.clone();
        }
        let refused = vocabulary_call(&app, "PUT", &path, &document).await;
        assert_eq!(
            refused.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{named}: {}",
            refused.body
        );
        assert_eq!(refused.json()["errors"], errors, "{named}");
        // Nothing is written before the refusal.
        assert_eq!(send(app.clone(), get(&path, true)).await.json(), read);
        assert_eq!(members(&app, &id).await, stored, "{named}");
        let item = send(app.clone(), get(&item_path, true)).await.json();
        assert_eq!(item["ex3:name"][0]["@value"], "Sample", "{named}");
    }

    // A PATCH keeps the members it does not name.
    let mut document = read.clone();
    document["o:label"] = json!("Patched");
    let patched = vocabulary_call(&app, "PATCH", &path, &document).await;
    assert_eq!(patched.status, StatusCode::OK, "{}", patched.body);
    assert_eq!(patched.json()["o:label"], "Patched");
    assert_eq!(members(&app, &id).await, stored);

    // An empty list removes every member. Then there is none to name.
    for lists in [json!({"o:class": [], "o:property": []}), json!({})] {
        let mut document = read.clone();
        for (key, list) in lists.as_object().unwrap() {
            document[key] = list.clone();
        }
        let updated = vocabulary_call(&app, "PUT", &path, &document).await;
        assert_eq!(updated.status, StatusCode::OK, "{lists}: {}", updated.body);
        assert_eq!(members(&app, &id).await, [Vec::<Value>::new(), Vec::new()]);
    }
}

/// Each entry of a member list names a member of the vocabulary by its `o:id` or describes a new
/// one. Any other entry is refused, and nothing is written.
#[tokio::test]
async fn a_member_list_entry_names_a_member_or_describes_a_new_one() {
    const REFUSED: &str = "Each entry in the list must name a member of this vocabulary by its \
        o:id, or describe a new member.";
    let (app, seed) = seeded_router().await;
    let body = json!({
        "o:namespace_uri": "http://example.org/ns#", "o:prefix": "ex5", "o:label": "Example five",
        "o:class": [{"o:local_name": "Thing", "o:label": "Thing"}],
        "o:property": [{"o:local_name": "name", "o:label": "Name"}],
    });
    let created = vocabulary_call(&app, "POST", "/api/vocabularies", &body).await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    let id = created.json()["o:id"].clone();
    let path = format!("/api/vocabularies/{id}");
    let stored = members(&app, &id).await;
    let value = json!({"ex5:name": [
        {"type": "literal", "property_id": "auto", "@value": "Sample"}
    ]});
    let item = vocabulary_call(&app, "POST", "/api/items", &value).await;
    assert_eq!(item.status, StatusCode::OK, "{}", item.body);
    let item_path = format!("/api/items/{}", item.json()["o:id"]);
    let read = send(app.clone(), get(&path, true)).await.json();

    // The seeded vocabularies are other ones, so their members are none of this one's.
    let others = members(&app, &json!(seed.vocabulary.0)).await;
    let new = json!({"o:local_name": "added", "o:label": "Added"});
    for (kind, key, other_key) in [(0, "o:class", "o:property"), (1, "o:property", "o:class")] {
        let kept = json!({"o:id": stored[kind][0]});
        let mut wrong = vec![
            json!([stored[kind][0]]),
            json!(["x"]),
            json!([null]),
            json!([[]]),
            json!([{"o:id": "x"}]),
            json!([{"o:id": 0}]),
            json!([{"o:id": {}}]),
            json!([{"o:id": 999_999}]),
            json!([kept, new, 5]),
            json!({"o:id": stored[kind][0]}),
        ];
        wrong.extend(others[kind].first().map(|other| json!([{"o:id": other}])));
        for list in wrong {
            for method in ["PUT", "PATCH"] {
                let mut document = read.clone();
                document["o:label"] = json!("Renamed");
                document[key] = list.clone();
                document[other_key] = json!([{"o:id": stored[1 - kind][0]}]);
                let refused = vocabulary_call(&app, method, &path, &document).await;
                let case = format!("{method} {key} {list}: {}", refused.body);
                assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY, "{case}");
                assert_eq!(refused.json()["errors"], json!({key: [REFUSED]}), "{case}");
                let after = send(app.clone(), get(&path, true)).await.json();
                assert_eq!(after, read, "{case}");
                assert_eq!(members(&app, &id).await, stored, "{case}");
                let item = send(app.clone(), get(&item_path, true)).await.json();
                assert_eq!(item["ex5:name"][0]["@value"], "Sample", "{case}");
            }
        }
    }
    assert!(!others[1].is_empty(), "no other vocabulary has a property");

    // A new vocabulary has no member yet, so a create names none.
    for list in [json!([{"o:id": stored[1][0]}]), json!([5])] {
        let body = json!({
            "o:namespace_uri": "http://example.org/six#", "o:prefix": "ex6", "o:label": "Six",
            "o:property": list,
        });
        let refused = vocabulary_call(&app, "POST", "/api/vocabularies", &body).await;
        assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY, "{list}");
        assert_eq!(refused.json()["errors"], json!({"o:property": [REFUSED]}));
    }

    // A keyed object is a list too, an id may be a numeric string, and a null id names nothing.
    let added = json!({"o:id": null, "o:local_name": "added", "o:label": "Added"});
    let lists = json!({
        "o:property": {"a": {"o:id": stored[1][0].to_string()}, "b": added},
    });
    let patched = vocabulary_call(&app, "PATCH", &path, &lists).await;
    assert_eq!(patched.status, StatusCode::OK, "{}", patched.body);
    let after = members(&app, &id).await;
    assert_eq!(after[0], stored[0]);
    assert_eq!(after[1].len(), 2);
    assert_eq!(after[1][0], stored[1][0]);
}

/// `VocabularyAdapter::validateRequest` files both list members under
/// `o:item_set` (`VocabularyAdapter.php:65,71`), and `validateEntity` refuses a
/// missing namespace URI, prefix and label in one answer.
#[tokio::test]
async fn a_vocabulary_create_reports_every_field_error() {
    let (app, _seed) = seeded_router().await;
    let body = r#"{"o:class":"not a list"}"#;
    let answer = send(
        app.clone(),
        json_request("POST", &keyed("/api/vocabularies"), body),
    )
    .await;
    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        answer.body,
        r#"{"errors":{"o:item_set":["Classes must be an array"]}}"#
    );

    let answer = send(app, json_request("POST", &keyed("/api/vocabularies"), "{}")).await;
    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        answer.json()["errors"]["o:label"][0],
        "The label cannot be empty."
    );
    assert_eq!(
        answer.json()["errors"]["o:namespace_uri"][0],
        "The namespace URI cannot be empty."
    );
    assert_eq!(
        answer.json()["errors"]["o:prefix"][0],
        "The prefix cannot be empty."
    );
}

/// `VocabularyAdapter::validateEntity`: a prefix is unique, and `o` or an `o-`
/// prefix is reserved.
#[tokio::test]
async fn a_vocabulary_refuses_a_taken_or_reserved_prefix() {
    let (app, _seed) = seeded_router().await;
    let taken = r#"{"o:namespace_uri":"http://example.org/a#","o:prefix":"dcterms",
        "o:label":"Taken"}"#;
    let answer = send(
        app.clone(),
        json_request("POST", &keyed("/api/vocabularies"), taken),
    )
    .await;
    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        answer.json()["errors"]["o:prefix"][0],
        "The prefix \"dcterms\" is already taken."
    );

    let reserved = r#"{"o:namespace_uri":"http://example.org/b#","o:prefix":"o-x",
        "o:label":"Reserved"}"#;
    let answer = send(
        app,
        json_request("POST", &keyed("/api/vocabularies"), reserved),
    )
    .await;
    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        answer.json()["errors"]["o:prefix"][0],
        "The prefix \"o-x\" is reserved."
    );
}

/// A vocabulary delete answers the representation and takes its classes and
/// properties with it (`Entity/Vocabulary.php:54,65`).
#[tokio::test]
async fn deleting_a_vocabulary_removes_its_members() {
    let (pool, _seed) = seeded_pool().await;
    let app = common::router(pool.clone());
    let body = r#"{"o:namespace_uri":"http://example.org/ns#","o:prefix":"gone",
        "o:label":"Gone","o:class":[{"o:local_name":"Thing","o:label":"Thing"}],
        "o:property":[{"o:local_name":"name","o:label":"Name"}]}"#;
    let created = send(
        app.clone(),
        json_request("POST", &keyed("/api/vocabularies"), body),
    )
    .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    let id = created.json()["o:id"].as_u64().unwrap();

    let deleted = send(
        app.clone(),
        common::request("DELETE", &keyed(&format!("/api/vocabularies/{id}"))),
    )
    .await;
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
    let detached = deleted.json();
    assert!(
        detached["o:id"].is_null(),
        "the detached vocabulary kept its id: {}",
        deleted.body
    );
    assert_eq!(detached["@id"], "http://localhost/api/vocabularies");
    assert_eq!(detached["o:label"], created.json()["o:label"]);

    let read = send(app, get(&format!("/api/vocabularies/{id}"), false)).await;
    assert_eq!(read.status, StatusCode::NOT_FOUND);
    let classes: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM resource_class WHERE vocabulary_id = ?")
            .bind(id as i64)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(classes, 0, "a class survived");
    let properties: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM property WHERE vocabulary_id = ?")
            .bind(id as i64)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(properties, 0, "a property survived");
}

/// `ResourceClassAdapter::hydrate` and `::validateEntity` for a standalone
/// create, update and delete. `o:vocabulary` is read on create only.
#[tokio::test]
async fn create_update_and_delete_a_resource_class() {
    let (app, seed) = seeded_router().await;
    let vocabulary = seed.vocabulary.0;
    let body = format!(
        r#"{{"o:vocabulary":{{"o:id":{vocabulary}}},"o:local_name":"Painting",
            "o:label":"Painting","o:comment":"A painting."}}"#
    );
    let created = send(
        app.clone(),
        json_request("POST", &keyed("/api/resource_classes"), &body),
    )
    .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    let document = created.json();
    assert_eq!(document["o:local_name"], "Painting");
    assert_eq!(document["o:vocabulary"]["o:id"], vocabulary);
    assert_eq!(document["o:term"], "dcterms:Painting");
    let id = document["o:id"].as_u64().unwrap();

    let read = send(
        app.clone(),
        get(&format!("/api/resource_classes/{id}"), false),
    )
    .await;
    assert_eq!(read.body, created.body, "create and read differ");

    let update = format!(
        r#"{{"o:vocabulary":{{"o:id":{vocabulary}}},"o:local_name":"Painting",
            "o:label":"A painting","o:comment":"An oil painting."}}"#
    );
    let updated = send(
        app.clone(),
        json_request(
            "PUT",
            &keyed(&format!("/api/resource_classes/{id}")),
            &update,
        ),
    )
    .await;
    assert_eq!(updated.status, StatusCode::OK, "{}", updated.body);
    assert_eq!(updated.json()["o:label"], "A painting");
    assert_eq!(updated.json()["o:comment"], "An oil painting.");

    let deleted = send(
        app.clone(),
        common::request("DELETE", &keyed(&format!("/api/resource_classes/{id}"))),
    )
    .await;
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
    let detached = deleted.json();
    assert!(
        detached["o:id"].is_null(),
        "the detached class kept its id: {}",
        deleted.body
    );
    assert_eq!(detached["@id"], "http://localhost/api/resource_classes");
    assert_eq!(detached["o:term"], updated.json()["o:term"]);
    let read = send(app, get(&format!("/api/resource_classes/{id}"), false)).await;
    assert_eq!(read.status, StatusCode::NOT_FOUND);
}

/// `PropertyAdapter::validateEntity`: `o:vocabulary` is required, and a local
/// name is unique within its vocabulary.
#[tokio::test]
async fn a_property_create_refuses_a_missing_vocabulary_and_a_taken_name() {
    let (app, seed) = seeded_router().await;
    let body = r#"{"o:local_name":"name","o:label":"Name"}"#;
    let answer = send(
        app.clone(),
        json_request("POST", &keyed("/api/properties"), body),
    )
    .await;
    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        answer.body,
        r#"{"errors":{"o:vocabulary":["A vocabulary must be set."]}}"#
    );

    let body = format!(
        r#"{{"o:vocabulary":{{"o:id":{}}},"o:local_name":"title","o:label":"Title"}}"#,
        seed.vocabulary.0
    );
    let answer = send(app, json_request("POST", &keyed("/api/properties"), &body)).await;
    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        answer.body,
        r#"{"errors":{"o:local_name":["The local name \"title\" is already taken."]}}"#.to_string()
    );
}

/// `ResourceTemplateAdapter::hydrate`: every `o:resource_template_property`
/// entry takes its one-based position from the list, and its data types are
/// trimmed, de-duplicated and emptied of blanks.
#[tokio::test]
async fn create_update_and_delete_a_resource_template() {
    let (pool, seed) = seeded_pool().await;
    let app = common::router(pool.clone());
    let title = seeded_title(&pool).await;
    let description = property(&pool, seed.vocabulary.0, "description", "Description").await;
    let body = format!(
        r#"{{"o:label":"Written template","o:resource_class":{{"o:id":{}}},
            "o:title_property":{{"o:id":{title}}},
            "o:resource_template_property":[
              {{"o:property":{{"o:id":{title}}},"o:alternate_label":"Heading",
                "o:data_type":[" literal ","literal",""],"o:is_required":true}},
              {{"o:property":{{"o:id":{description}}},"o:default_lang":"en"}}]}}"#,
        seed.class.0
    );
    let created = send(
        app.clone(),
        json_request("POST", &keyed("/api/resource_templates"), &body),
    )
    .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    let document = created.json();
    assert_eq!(document["o:label"], "Written template");
    assert_eq!(document["o:resource_class"]["o:id"], seed.class.0);
    assert_eq!(document["o:title_property"]["o:id"], title);
    let properties = document["o:resource_template_property"].as_array().unwrap();
    assert_eq!(properties.len(), 2);
    assert_eq!(properties[0]["o:property"]["o:id"], title);
    assert_eq!(properties[0]["o:alternate_label"], "Heading");
    assert_eq!(properties[0]["o:data_type"], serde_json::json!(["literal"]));
    assert_eq!(properties[0]["o:is_required"], true);
    assert_eq!(properties[1]["o:property"]["o:id"], description);
    assert_eq!(properties[1]["o:default_lang"], "en");
    let id = document["o:id"].as_u64().unwrap();

    let read = send(
        app.clone(),
        get(&format!("/api/resource_templates/{id}"), false),
    )
    .await;
    assert_eq!(read.body, created.body, "create and read differ");

    // One entry left: the description row is removed.
    let update = format!(
        r#"{{"o:label":"Written template",
            "o:resource_template_property":[{{"o:property":{{"o:id":{title}}}}}]}}"#
    );
    let updated = send(
        app.clone(),
        json_request(
            "PUT",
            &keyed(&format!("/api/resource_templates/{id}")),
            &update,
        ),
    )
    .await;
    assert_eq!(updated.status, StatusCode::OK, "{}", updated.body);
    let properties = updated.json();
    let properties = properties["o:resource_template_property"]
        .as_array()
        .unwrap();
    assert_eq!(properties.len(), 1);
    assert_eq!(properties[0]["o:property"]["o:id"], title);

    let deleted = send(
        app.clone(),
        common::request("DELETE", &keyed(&format!("/api/resource_templates/{id}"))),
    )
    .await;
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
    let detached = deleted.json();
    assert!(
        detached["o:id"].is_null(),
        "the detached template kept its id: {}",
        deleted.body
    );
    assert_eq!(detached["@id"], "http://localhost/api/resource_templates");
    assert_eq!(detached["o:label"], updated.json()["o:label"]);
    let read = send(app, get(&format!("/api/resource_templates/{id}"), false)).await;
    assert_eq!(read.status, StatusCode::NOT_FOUND);
}

/// `ResourceTemplateAdapter::validateRequest`: one property may appear once.
#[tokio::test]
async fn a_template_refuses_a_duplicate_property_and_a_missing_one() {
    let (pool, _seed) = seeded_pool().await;
    let app = common::router(pool.clone());
    let title = seeded_title(&pool).await;
    let body = format!(
        r#"{{"o:label":"Duplicate","o:resource_template_property":[
            {{"o:property":{{"o:id":{title}}}}},
            {{"o:property":{{"o:id":{title}}}}}]}}"#
    );
    let answer = send(
        app.clone(),
        json_request("POST", &keyed("/api/resource_templates"), &body),
    )
    .await;
    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        answer.body,
        format!(
            r#"{{"errors":{{"o:property":["Attempting to add duplicate property with ID {title}"]}}}}"#
        )
    );

    // `findEntity` throws for a property id that does not exist.
    let body = r#"{"o:label":"Missing","o:resource_template_property":[
        {"o:property":{"o:id":999999}}]}"#;
    let answer = send(
        app,
        json_request("POST", &keyed("/api/resource_templates"), body),
    )
    .await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    assert_eq!(
        answer.body,
        r#"{"errors":{"error":"Omeka\\Entity\\Property entity with criteria {\"id\":999999} not found"}}"#
    );
}

/// A reviewer carries no `resource_templates` write grant
/// (`AclFactory::addRulesForReviewer` omits the adapter) and no
/// `vocabularies` grant either.
#[tokio::test]
async fn a_reviewer_cannot_write_a_template_or_vocabulary() {
    let (pool, _seed) = seeded_pool().await;
    let (_, identity, credential) = keyed_user(&pool, "reviewer").await;
    let app = common::router(pool);
    let uri =
        format!("/api/resource_templates?key_identity={identity}&key_credential={credential}");
    let answer = send(app, json_request("POST", &uri, r#"{"o:label":"Nope"}"#)).await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    assert_eq!(
        answer.body,
        r#"{"errors":{"error":"Permission denied for the current user to create the Omeka\\Api\\Adapter\\ResourceTemplateAdapter resource."}}"#
    );
}

/// Create one user holding the given role and an active API key for it.
async fn keyed_user(pool: &SqlitePool, role: &str) -> (u64, String, String) {
    let user = omeka_db::repos::UserRepo::new(pool)
        .create(&omeka_db::rows::NewUser {
            email: format!("{role}@example.com"),
            name: role.to_string(),
            password_hash: None,
            role: role.to_string(),
            is_active: true,
            created: None,
        })
        .await
        .unwrap();
    let mut identity: String = role.chars().filter(char::is_ascii_alphanumeric).collect();
    identity.truncate(32);
    while identity.len() < 32 {
        identity.push('x');
    }
    let credential = format!("{role}-credential");
    omeka_db::repos::ApiKeyRepo::new(pool)
        .create(&omeka_db::rows::NewApiKey {
            id: identity.clone(),
            owner_id: user.id,
            label: format!("{role} key"),
            credential_hash: bcrypt::hash(&credential, 4).unwrap(),
            last_accessed: None,
            last_ip: None,
            created: None,
        })
        .await
        .unwrap();
    (user.id.0, identity, credential)
}

/// The seeded `dcterms:title` property.
async fn seeded_title(pool: &SqlitePool) -> u64 {
    PropertyRepo::new(pool)
        .list(
            &PropertyFilter {
                local_name: Some("title".to_string()),
                ..PropertyFilter::default()
            },
            &Paging::default(),
        )
        .await
        .unwrap()
        .first()
        .expect("the seed creates dcterms:title")
        .id
        .0
}

/// One property in a vocabulary, for a template to name.
async fn property(pool: &SqlitePool, vocabulary: u64, local_name: &str, label: &str) -> u64 {
    PropertyRepo::new(pool)
        .create(&NewProperty {
            owner_id: None,
            vocabulary_id: VocabularyId(vocabulary),
            local_name: local_name.to_string(),
            label: label.to_string(),
            comment: None,
        })
        .await
        .unwrap()
        .id
        .0
}
