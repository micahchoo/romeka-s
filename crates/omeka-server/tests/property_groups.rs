//! `property` rows joined with `or` beside the other filters of a list.
//!
//! `AbstractResourceEntityAdapter::buildPropertyQuery` hands its rows to `andWhere` as one clause,
//! which Doctrine puts in brackets, and `buildQuery` hands `search` over as a second one. So an
//! `or` widens the rows and no other filter.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use axum::Router;
use axum::http::StatusCode;
use common::{append_key, get, json_request, request, seeded_engine_router, send};
use serde_json::{Value, json};

/// `dcterms:title` equals this text.
fn title(index: usize, joiner: &str, text: &str) -> String {
    let row = format!("&property[{index}]");
    format!("{row}[joiner]={joiner}{row}[property]=dcterms:title{row}[type]=eq{row}[text]={text}")
}

async fn list(app: &Router, path: &str) -> Vec<Value> {
    let path = append_key(&format!("{path}&sort_by=id&sort_order=asc"));
    let answer = send(app.clone(), request("GET", &path)).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    answer.json().as_array().unwrap().clone()
}

async fn post(app: &Router, path: &str, body: &Value) -> Value {
    let request = json_request("POST", &append_key(path), &body.to_string());
    let answer = send(app.clone(), request).await;
    assert!(answer.status.is_success(), "{}", answer.body);
    answer.json()
}

/// The titles of the items a query finds, in id order.
async fn titles(app: &Router, query: &str) -> Vec<String> {
    list(app, &format!("/api/items?{query}"))
        .await
        .iter()
        .map(|row| row["o:title"].as_str().unwrap().to_string())
        .collect()
}

/// `a` and `b` are in a set and public; `c` is in no set, and private. With them, the set's id.
async fn world() -> (Router, u64) {
    let (app, _seed) = seeded_engine_router().await;
    let property = list(&app, "/api/properties?term=dcterms:title").await[0]["o:id"].clone();
    let value = |text: &str| json!([{"type": "literal", "property_id": property, "@value": text}]);
    let set = json!({"dcterms:title": value("set")});
    let set = post(&app, "/api/item_sets", &set).await["o:id"]
        .as_u64()
        .unwrap();
    for (text, sets, public) in [
        ("a", json!([{"o:id": set}]), true),
        ("b", json!([{"o:id": set}]), true),
        ("c", json!([]), false),
    ] {
        let body = json!({"dcterms:title": value(text), "o:item_set": sets, "o:is_public": public});
        post(&app, "/api/items", &body).await;
    }
    (app, set)
}

#[tokio::test]
async fn an_or_row_stays_inside_the_other_filters() {
    let (app, set) = world().await;
    // Without the brackets one row escapes and the other does not, so both orders are asked.
    let a_or_c = title(0, "and", "a") + &title(1, "or", "c");
    let c_or_a = title(0, "and", "c") + &title(1, "or", "a");
    for (filter, wanted) in [
        (String::new(), vec!["a", "c"]),
        (format!("&item_set_id={set}"), vec!["a"]),
        (format!("&not_item_set_id={set}"), vec!["c"]),
        ("&is_public=1".to_string(), vec!["a"]),
        ("&is_public=0".to_string(), vec!["c"]),
        // `search` is a group of its own, not one more row.
        ("&search=c".to_string(), vec!["c"]),
    ] {
        for rows in [&a_or_c, &c_or_a] {
            let found = titles(&app, &format!("{rows}{filter}")).await;
            assert_eq!(found, wanted, "{rows}{filter}");
        }
    }
}

#[tokio::test]
async fn a_first_row_that_says_or_joins_nothing() {
    let (app, set) = world().await;
    let none: [&str; 0] = [];
    let in_set = |rows: String| format!("item_set_id={set}{rows}");
    assert_eq!(titles(&app, &in_set(title(0, "or", "c"))).await, none);
    // A row with no text is dropped, so the row after it is the first.
    let second = title(0, "and", "") + &title(1, "or", "c");
    assert_eq!(titles(&app, &in_set(second)).await, none);
    assert_eq!(titles(&app, &in_set(title(0, "or", ""))).await, ["a", "b"]);
}

#[tokio::test]
async fn an_or_row_stays_inside_the_filters_of_item_sets_and_media() {
    let (app, _set) = world().await;
    for (kind, first, second) in [
        ("item_sets", "ex", "nex"),
        ("item_sets", "nex", "ex"),
        ("media", "ex", "nex"),
        ("media", "nex", "ex"),
    ] {
        let any = format!(
            "&property[0][property]=&property[0][type]={first}\
             &property[1][joiner]=or&property[1][property]=&property[1][type]={second}"
        );
        assert!(!list(&app, &format!("/api/{kind}?{any}")).await.is_empty());
        let nobodys = list(&app, &format!("/api/{kind}?owner_id=999999{any}")).await;
        assert_eq!(nobodys.len(), 0, "{kind}, {first} or {second}");
    }
}

/// The same two rows as the JSON a pool and a bulk change store, in both orders.
fn rows_as_json() -> [Value; 2] {
    let rows = |first: &str, second: &str| {
        json!([
            {"joiner": "and", "property": "dcterms:title", "type": "eq", "text": first},
            {"joiner": "or", "property": "dcterms:title", "type": "eq", "text": second},
        ])
    };
    [rows("a", "c"), rows("c", "a")]
}

#[tokio::test]
async fn a_bulk_change_selects_only_what_the_other_filters_allow() {
    let (app, set) = world().await;
    for rows in rows_as_json() {
        for change in [
            json!({"kind": "edit", "isPublic": false}),
            json!({"kind": "delete"}),
        ] {
            let query = json!({"item_set_id": [set.to_string()], "property": rows});
            let body = json!({"query": query, "change": change});
            let preview = post(&app, "/api/romeka/bulk", &body).await;
            assert_eq!(preview["total"], 1, "{body}: {preview}");
        }
    }
}

#[tokio::test]
async fn a_site_takes_only_what_the_other_filters_of_its_query_allow() {
    let (app, set) = world().await;
    let site = json!({"o:title": "Site", "o:slug": "site", "o:theme": "default"});
    let site = post(&app, "/api/sites", &site).await["o:id"].clone();
    for rows in rows_as_json() {
        let query = json!({"item_set_id": [set.to_string()], "property": rows});
        let body = json!({"action": "replace", "query": query});
        post(&app, &format!("/api/sites/{site}/items"), &body).await;
        assert_eq!(titles(&app, &format!("site_id={site}")).await, ["a"]);
    }
    // The site's own browse page searches with the visitor's query beside its `site_id`: `b` has a
    // row that matches, and is not one of the site's items.
    for rows in [
        title(0, "and", "a") + &title(1, "or", "b"),
        title(0, "and", "b") + &title(1, "or", "a"),
    ] {
        let page = send(app.clone(), get(&format!("/s/site/item?{rows}"), false)).await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.body);
        assert!(page.body.contains(">a<"), "{}", page.body);
        assert!(!page.body.contains(">b<"), "{}", page.body);
    }
}
