//! The fields an import makes for the columns no standard names: a name Omeka S can read whatever
//! script the header is in, and one field for one header over every import.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::import_site;

use import_site::{Site, col, rule, sheet_plan, site};
use omeka_db::repos::{Paging, PropertyFilter, PropertyRepo, VocabularyRepo};
use omeka_db::rows::{ImportStatus, NewProperty, NewVocabulary};
use serde_json::{Value, json};

const HEADERS: [&str; 4] = ["Title", "लेखक", "स्थान", "क्रम"];
const LIST: &str = "Title,लेखक,स्थान,क्रम\nGodan,प्रेमचंद,वाराणसी,1\nChitra,ठाकुर,कोलकाता,2\n";

/// The Simple pass's plan when each Hindi column goes into "a new field".
fn new_fields(plan: &mut Value) {
    plan["sheets"] = json!([sheet_plan("books", &HEADERS)]);
    plan["slots"]["item"]["dcterms:title"] = rule(json!([col("books", 0, "Title")]), "first");
    plan["newTerms"] = json!([]);
    for (index, header) in (1..).zip(&HEADERS[1..]) {
        plan["newTerms"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "label": header }));
        plan["slots"]["item"][format!("local:{header}")] =
            rule(json!([col("books", index, header)]), "first");
    }
}

async fn local_fields(site: &Site) -> Vec<(String, String)> {
    let vocabulary = VocabularyRepo::new(&site.pool)
        .get_by_prefix("local")
        .await
        .unwrap()
        .unwrap();
    let filter = PropertyFilter {
        vocabulary_id: Some(vocabulary.id),
        ..PropertyFilter::default()
    };
    PropertyRepo::new(&site.pool)
        .list(&filter, &Paging::default())
        .await
        .unwrap()
        .into_iter()
        .map(|row| (row.local_name, row.label))
        .collect()
}

fn pairs(of: &[(&str, &str)]) -> Vec<(String, String)> {
    of.iter()
        .map(|(name, label)| ((*name).to_string(), (*label).to_string()))
        .collect()
}

async fn shown(site: &Site, title: &str) -> Value {
    let id = site.item(title).await.id().0;
    site.send("GET", &format!("/api/items/{id}"), None)
        .await
        .json()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_import_of_the_same_headers_fills_the_same_fields() {
    let site = site().await;
    site.write("books.csv", LIST.as_bytes());
    let first = site.draft(new_fields).await;
    let done = site.run(first).await;
    assert_eq!(done.status, ImportStatus::Done, "{:?}", done.summary);
    let made = pairs(&[("field", "लेखक"), ("field2", "स्थान"), ("field3", "क्रम")]);
    assert_eq!(local_fields(&site).await, made);
    let item = shown(&site, "Godan").await;
    assert_eq!(item["local:field"][0]["@value"], "प्रेमचंद", "{item}");
    assert_eq!(item["local:field2"][0]["@value"], "वाराणसी", "{item}");

    // The second list is matched on a new field's values, which the first import wrote.
    let text = LIST.replace("वाराणसी", "काशी");
    site.write("books.csv", text.as_bytes());
    let second = site
        .draft(|plan| {
            new_fields(plan);
            plan["action"]["action"] = json!("update");
            plan["action"]["match"]["item"]["key"] = json!("local:क्रम");
            plan["action"]["match"]["item"]["scope"] = json!("all");
        })
        .await;
    let done = site.run(second).await;
    assert_eq!(done.status, ImportStatus::Done, "{:?}", done.summary);
    assert_eq!(local_fields(&site).await, made);
    assert_eq!(site.items().await.len(), 2, "matched, not made again");
    let item = shown(&site, "Godan").await;
    assert_eq!(item["local:field2"].as_array().unwrap().len(), 1, "{item}");
    assert_eq!(item["local:field2"][0]["@value"], "काशी", "{item}");
}

/// The fields the check step lists as new.
async fn listed(site: &Site, id: u64) -> Vec<String> {
    site.check(id).await["newFields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|field| field["label"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_check_lists_as_new_the_fields_the_run_makes_and_no_other() {
    let site = site().await;
    let plan_of = |headers: &'static [&'static str]| {
        move |plan: &mut Value| {
            plan["sheets"] = json!([sheet_plan("books", headers)]);
            plan["slots"]["item"]["dcterms:title"] =
                rule(json!([col("books", 0, headers[0])]), "first");
            plan["newTerms"] = headers[1..]
                .iter()
                .map(|label| json!({ "label": label }))
                .collect();
        }
    };
    site.write(
        "books.csv",
        "Title,Shelf mark,लेखक\nGodan,A1,प्रेमचंद\n".as_bytes(),
    );
    let first = site.draft(plan_of(&["Title", "Shelf mark", "लेखक"])).await;
    assert_eq!(listed(&site, first).await, ["Shelf mark", "लेखक"]);
    let done = site.run(first).await;
    assert_eq!(done.status, ImportStatus::Done, "{:?}", done.summary);
    let made = local_fields(&site).await;
    assert_eq!(made.len(), 2, "{made:?}");

    // The same two headers typed another way, one with a joiner, and one header twice.
    site.write(
        "books.csv",
        "Title,SHELF  mark,ले\u{200d}खक,Binding,Bin\u{200d}ding\nChitra,A2,ठाकुर,Cloth,Red\n"
            .as_bytes(),
    );
    let second = site
        .draft(plan_of(&[
            "Title",
            "SHELF  mark",
            "ले\u{200d}खक",
            "Binding",
            "Bin\u{200d}ding",
        ]))
        .await;
    let new = listed(&site, second).await;
    let done = site.run(second).await;
    assert_eq!(done.status, ImportStatus::Done, "{:?}", done.summary);
    let made: Vec<String> = local_fields(&site)
        .await
        .into_iter()
        .skip(made.len())
        .map(|(_, label)| label)
        .collect();
    assert_eq!(made, ["Binding"]);
    assert_eq!(new, made);

    // A delete makes no field.
    let delete = site
        .draft(|plan| {
            plan_of(&["Title", "Colour"])(plan);
            plan["slots"]["item"] = json!({});
            plan["action"]["action"] = json!("delete");
        })
        .await;
    assert_eq!(listed(&site, delete).await, [""; 0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_field_with_another_name_is_found_by_its_label_and_filled() {
    let site = site().await;
    let vocabulary = VocabularyRepo::new(&site.pool)
        .create(&NewVocabulary {
            owner_id: None,
            namespace_uri: "urn:romeka:local#".into(),
            prefix: "local".into(),
            label: "Local".into(),
            comment: None,
        })
        .await
        .unwrap();
    // The label finds a field, whatever its stored name is.
    for (name, label) in [("सथान", "स्थान"), ("field", "Field of work")] {
        PropertyRepo::new(&site.pool)
            .create(&NewProperty {
                owner_id: None,
                vocabulary_id: vocabulary.id,
                local_name: name.into(),
                label: label.into(),
                comment: None,
            })
            .await
            .unwrap();
    }
    site.write("books.csv", LIST.as_bytes());
    let id = site.draft(new_fields).await;
    let done = site.run(id).await;
    assert_eq!(done.status, ImportStatus::Done, "{:?}", done.summary);
    assert_eq!(
        local_fields(&site).await,
        pairs(&[
            ("सथान", "स्थान"),
            ("field", "Field of work"),
            ("field2", "लेखक"),
            ("field3", "क्रम")
        ])
    );
    let item = shown(&site, "Godan").await;
    assert_eq!(item["local:सथान"][0]["@value"], "वाराणसी", "{item}");
}
