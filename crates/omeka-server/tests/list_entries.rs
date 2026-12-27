//! A list that a write stores as a whole is refused when one of its entries cannot be read, and
//! then nothing is written.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use axum::Router;
use axum::http::StatusCode;
use common::{Answer, append_key, get, json_request, send, site_pool};
use serde_json::{Value, json};

const NOT_OBJECTS: &str = "This must be a list, and each entry in it must be an object.";
const NOT_REFERENCES: &str =
    "This must be a list, and each entry in it must be an object or an id.";
const NOT_A_PAGE: &str = "Each entry in the list must name a page of this site by its o:id.";
const NOT_A_SET: &str = "Each entry in the list must name a record in o:item_set, by its o:id.";
const NOT_A_FIELD: &str = "Each entry in the list must name a record in o:property, by its o:id.";
const NOT_A_USER: &str =
    "Each entry in the list must name a user in o:user, by its o:id, and a role in o:role.";

async fn call(app: &Router, method: &str, path: &str, body: &Value) -> Answer {
    let request = json_request(method, &append_key(path), &body.to_string());
    send(app.clone(), request).await
}

async fn read(app: &Router, path: &str) -> Value {
    let answer = send(app.clone(), get(path, true)).await;
    assert_eq!(answer.status, StatusCode::OK, "{path}: {}", answer.body);
    answer.json()
}

/// Send the document of `path` with `list` as its `key`, by `PUT` and by `PATCH`. Both answer the
/// 422 `message` under `error_key`, and the record stays as it was.
async fn refused(
    app: &Router,
    path: &str,
    (key, list): (&str, &Value),
    (error_key, message): (&str, &str),
) {
    let before = read(app, path).await;
    for method in ["PUT", "PATCH"] {
        let mut document = before.clone();
        document[key] = list.clone();
        let answer = call(app, method, path, &document).await;
        let case = format!("{method} {path} {key} {list}: {}", answer.body);
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY, "{case}");
        assert_eq!(
            answer.json()["errors"],
            json!({error_key: [message]}),
            "{case}"
        );
        assert_eq!(read(app, path).await, before, "{case}");
    }
}

/// The wrong forms of a list whose entries are objects. `good` is an entry that is right, so a
/// list is refused for one wrong entry too.
fn wrong_lists(good: &Value) -> Vec<Value> {
    vec![
        json!([1]),
        json!(["x"]),
        json!([null]),
        json!([[]]),
        json!([good, 1]),
        json!({"a": 1}),
        json!("x"),
        json!(5),
        json!(true),
    ]
}

/// A site with pages, a user and a set, a page with an attachment, and an item type with a field.
struct Records {
    app: Router,
    site: String,
    page: String,
    template: String,
    item: String,
    site_id: u64,
    set_id: u64,
}

async fn records() -> Records {
    let (pool, seed) = site_pool().await;
    let app = common::router(pool);
    let site = format!("/api/sites/{}", seed.site);
    let described = json!({
        "o:site_item_set": [{"o:item_set": {"o:id": seed.item_set.0}}],
        "o:site_permission": [{"o:user": {"o:id": seed.user.0}, "o:role": "admin"}],
    });
    let answer = call(&app, "PATCH", &site, &described).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let page = format!("/api/site_pages/{}", answer.json()["o:page"][0]["o:id"]);
    let blocks = json!({"o:block": [{
        "o:layout": "media", "o:data": {},
        "o:attachment": [{"o:item": {"o:id": seed.item.0}, "o:caption": "Sample"}],
    }]});
    let answer = call(&app, "PATCH", &page, &blocks).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    Records {
        app,
        site,
        page,
        template: format!("/api/resource_templates/{}", seed.template.0),
        item: format!("/api/items/{}", seed.item.0),
        site_id: seed.site,
        set_id: seed.item_set.0,
    }
}

#[tokio::test]
async fn a_site_a_page_and_an_item_type_refuse_a_list_entry_that_is_no_object() {
    let records = records().await;
    let app = &records.app;
    for (path, key) in [
        (&records.site, "o:page"),
        (&records.site, "o:site_item_set"),
        (&records.site, "o:site_permission"),
        (&records.page, "o:block"),
        (&records.template, "o:resource_template_property"),
    ] {
        let stored = read(app, path).await[key].clone();
        let good = stored[0].clone();
        assert!(good.is_object(), "{path} stores no {key}");
        for list in wrong_lists(&good) {
            // A member that is no list leaves these two as they are, as upstream does.
            let kept = ["o:site_permission", "o:resource_template_property"].contains(&key);
            if kept && !list.is_array() && !list.is_object() {
                let mut document = read(app, path).await;
                document[key] = list.clone();
                let answer = call(app, "PUT", path, &document).await;
                assert_eq!(answer.status, StatusCode::OK, "{key} {list}");
                assert_eq!(read(app, path).await[key], stored, "{key} {list}");
                continue;
            }
            refused(app, path, (key, &list), (key, NOT_OBJECTS)).await;
        }
    }

    // The attachments of a block are a list inside the list.
    let mut blocks = read(app, &records.page).await["o:block"].clone();
    let media = |block: &Value| block["o:layout"] == "media";
    let at = blocks.as_array().unwrap().iter().position(media).unwrap();
    let good = blocks[at]["o:attachment"][0].clone();
    for list in wrong_lists(&good) {
        blocks[at]["o:attachment"] = list;
        let sent = ("o:block", &blocks);
        refused(app, &records.page, sent, ("o:attachment", NOT_OBJECTS)).await;
    }
}

#[tokio::test]
async fn a_create_refuses_a_list_entry_that_is_no_object() {
    let records = records().await;
    let app = &records.app;
    let site = json!({"o:title": "Second", "o:slug": "second", "o:theme": "default"});
    let page = json!({"o:title": "Second", "o:site": {"o:id": records.site_id}});
    let template = json!({"o:label": "Second"});
    for (path, body, key) in [
        ("/api/sites", &site, "o:page"),
        ("/api/sites", &site, "o:site_item_set"),
        ("/api/sites", &site, "o:site_permission"),
        ("/api/site_pages", &page, "o:block"),
        (
            "/api/resource_templates",
            &template,
            "o:resource_template_property",
        ),
    ] {
        let before = read(app, path).await;
        let mut body = body.clone();
        body[key] = json!([1]);
        let answer = call(app, "POST", path, &body).await;
        let case = format!("{path} {key}: {}", answer.body);
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY, "{case}");
        assert_eq!(answer.json()["errors"], json!({key: [NOT_OBJECTS]}));
        assert_eq!(read(app, path).await, before, "{case}");
    }
}

/// PHP decodes a list and a keyed object as one kind of array, so both name the entries.
#[tokio::test]
async fn a_keyed_object_is_a_list_and_an_empty_list_clears() {
    let records = records().await;
    let app = &records.app;
    for (path, key) in [
        (&records.site, "o:site_item_set"),
        (&records.site, "o:site_permission"),
        (&records.page, "o:block"),
        (&records.template, "o:resource_template_property"),
        (&records.site, "o:page"),
    ] {
        let before = read(app, path).await;
        let stored = before[key].as_array().unwrap();
        let keyed: serde_json::Map<String, Value> = stored
            .iter()
            .enumerate()
            .map(|(at, entry)| (format!("k{at}"), entry.clone()))
            .collect();
        for (list, left) in [(Value::Object(keyed), stored.len()), (json!([]), 0)] {
            let mut document = read(app, path).await;
            document[key] = list.clone();
            let answer = call(app, "PUT", path, &document).await;
            let case = format!("{path} {key} {list}: {}", answer.body);
            assert_eq!(answer.status, StatusCode::OK, "{case}");
            let after = read(app, path).await[key].as_array().unwrap().len();
            assert_eq!(after, left, "{case}");
        }
    }
}

/// An update keeps the pages its list names, so each entry has to name one of them.
#[tokio::test]
async fn a_site_update_refuses_an_entry_that_names_no_page_of_the_site() {
    let records = records().await;
    let app = &records.app;
    let second = json!({"o:title": "Second", "o:slug": "second", "o:theme": "default"});
    let second = call(app, "POST", "/api/sites", &second).await;
    assert_eq!(second.status, StatusCode::OK, "{}", second.body);
    let other = second.json()["o:page"][0].clone();
    let own = read(app, &records.site).await["o:page"][0].clone();
    for list in [
        json!([{}]),
        json!([{"o:id": null}]),
        json!([{"o:slug": "welcome"}]),
        json!([other]),
        json!([own, other]),
        json!([own, {}]),
    ] {
        let sent = ("o:page", &list);
        refused(app, &records.site, sent, ("o:page", NOT_A_PAGE)).await;
    }

    // An id that names no page at all is not found, as upstream answers.
    let before = read(app, &records.site).await;
    let answer = call(
        app,
        "PATCH",
        &records.site,
        &json!({"o:page": [{"o:id": 999_999}]}),
    )
    .await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND, "{}", answer.body);
    assert_eq!(read(app, &records.site).await, before);

    // A create keeps no page, so a copy may carry the list of the site it was made from.
    let mut copy = before.clone();
    copy["o:slug"] = json!("copy");
    let copied = call(app, "POST", "/api/sites", &copy).await;
    assert_eq!(copied.status, StatusCode::OK, "{}", copied.body);
    assert_eq!(read(app, &records.site).await, before);
}

/// An update keeps the sets, users and fields its list names, so each entry has to name one.
#[tokio::test]
async fn an_update_refuses_an_entry_that_names_no_set_user_or_field() {
    let records = records().await;
    let app = &records.app;
    let user = read(app, &records.site).await["o:site_permission"][0]["o:user"].clone();
    for (path, key, message, wrong) in [
        (
            &records.site,
            "o:site_item_set",
            NOT_A_SET,
            vec![
                json!({}),
                json!({"o:id": records.set_id}),
                json!({"o:item_set": null}),
                json!({"o:item_set": records.set_id}),
                json!({"o:item_set": {"o:id": null}}),
            ],
        ),
        (
            &records.site,
            "o:site_permission",
            NOT_A_USER,
            vec![
                json!({}),
                json!({"o:user": user}),
                json!({"o:user": user, "o:role": null}),
                json!({"o:user": user, "o:role": 1}),
                json!({"o:role": "admin"}),
                json!({"o:user": {"o:id": null}, "o:role": "admin"}),
            ],
        ),
        (
            &records.template,
            "o:resource_template_property",
            NOT_A_FIELD,
            vec![
                json!({}),
                json!({"o:id": 1}),
                json!({"o:alternate_label": "Sample"}),
                json!({"o:property": {}}),
                json!({"o:property": {"o:id": null}}),
                json!({"o:property": {"o:id": ""}}),
                json!({"o:property": {"o:id": 0}}),
            ],
        ),
    ] {
        let good = read(app, path).await[key][0].clone();
        for entry in wrong {
            for list in [json!([entry]), json!([good, entry])] {
                refused(app, path, (key, &list), (key, message)).await;
            }
        }
    }
}

/// No site document has such an entry, so the create of a site refuses it too. An item type is
/// created without the fields that name no property: upstream imports a type that way.
#[tokio::test]
async fn a_create_of_a_site_refuses_an_entry_that_names_no_set_or_user() {
    let records = records().await;
    let app = &records.app;
    let before = read(app, "/api/sites").await;
    for (key, message) in [
        ("o:site_item_set", NOT_A_SET),
        ("o:site_permission", NOT_A_USER),
    ] {
        let mut body = json!({"o:title": "Second", "o:slug": "second", "o:theme": "default"});
        body[key] = json!([{}]);
        let answer = call(app, "POST", "/api/sites", &body).await;
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY, "{key}");
        assert_eq!(answer.json()["errors"], json!({key: [message]}));
        assert_eq!(read(app, "/api/sites").await, before, "{key}");
    }

    let good = read(app, &records.template).await["o:resource_template_property"][0].clone();
    let body = json!({"o:label": "Second", "o:resource_template_property": [{}, good]});
    let answer = call(app, "POST", "/api/resource_templates", &body).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    let fields = answer.json()["o:resource_template_property"].clone();
    assert_eq!(fields.as_array().unwrap().len(), 1);
}

/// The sets and sites of an item may be named by a bare id too.
#[tokio::test]
async fn an_item_refuses_a_set_or_site_entry_that_is_no_object_and_no_id() {
    let records = records().await;
    let (app, item) = (&records.app, &records.item);
    let joined = json!({"o:site": [{"o:id": records.site_id}]});
    let answer = call(app, "PATCH", item, &joined).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    for (key, id) in [("o:item_set", records.set_id), ("o:site", records.site_id)] {
        let stored = read(app, item).await[key].clone();
        assert_eq!(stored.as_array().unwrap().len(), 1, "{key}");
        for list in [
            json!(["x"]),
            json!([null]),
            json!([true]),
            json!([[]]),
            json!([{"o:id": id}, "x"]),
        ] {
            refused(app, item, (key, &list), (key, NOT_REFERENCES)).await;
            let create = call(app, "POST", "/api/items", &json!({key: list})).await;
            assert_eq!(create.status, StatusCode::UNPROCESSABLE_ENTITY, "{list}");
        }
        for list in [json!([id]), json!([id.to_string()]), json!([{"o:id": id}])] {
            let answer = call(app, "PATCH", item, &json!({key: list})).await;
            assert_eq!(answer.status, StatusCode::OK, "{list}: {}", answer.body);
            assert_eq!(answer.json()[key], stored, "{list}");
        }
    }

    // `o:site` is checked as a list here alone; `o:item_set` has upstream's own refusal.
    for list in [json!("x"), json!(5)] {
        refused(app, item, ("o:site", &list), ("o:site", NOT_REFERENCES)).await;
    }
    let mut document = read(app, item).await;
    document["o:site"] = json!({"a": {"o:id": records.site_id}});
    let answer = call(app, "PUT", item, &document).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(answer.json()["o:site"].as_array().unwrap().len(), 1);
}

/// A value is an object that names its type and content; text alone states no value.
#[tokio::test]
async fn a_record_refuses_a_value_that_is_no_object() {
    let records = records().await;
    let app = &records.app;
    let (item, set) = (&records.item, format!("/api/item_sets/{}", records.set_id));
    let good = json!({"type": "literal", "property_id": "auto", "@value": "Sample"});
    for path in [item, &set] {
        let named = call(app, "PATCH", path, &json!({"dcterms:title": [good]})).await;
        assert_eq!(named.status, StatusCode::OK, "{}", named.body);
        for list in wrong_lists(&good) {
            let sent = ("dcterms:title", &list);
            refused(app, path, sent, ("dcterms:title", NOT_OBJECTS)).await;
        }
        // A value set down without its list.
        refused(
            app,
            path,
            ("dcterms:title", &good),
            ("dcterms:title", NOT_OBJECTS),
        )
        .await;
    }
    let body = json!({"dcterms:title": ["Sample"]});
    let answer = call(app, "POST", "/api/items", &body).await;
    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);

    // The values of a note are values too.
    let noted = json!({"dcterms:title": [{
        "type": "literal", "property_id": "auto", "@value": "Sample",
        "@annotation": {"dcterms:title": ["note"]},
    }]});
    let answer = call(app, "PATCH", item, &noted).await;
    assert_eq!(
        answer.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        answer.body
    );
}
