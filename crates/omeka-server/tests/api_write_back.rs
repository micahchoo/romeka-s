//! A client changes a record by reading it, changing a member and sending the document back.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::collections::BTreeSet;

use axum::Router;
use axum::http::StatusCode;
use common::{
    Seed, append_key, get, json_request, multipart_asset_request, router_with_store, seed_system,
    seeded_pool, seeded_router, send,
};
use omeka_db::DbPool;
use omeka_db::repos::{MediaRepo, PropertyRepo, VocabularyRepo};
use omeka_db::rows::{NewMedia, NewProperty, NewResource, NewVocabulary};
use omeka_db::with_db;
use omeka_media::store::FileStore;
use serde_json::{Value, json};

/// The members a read answers and no write takes.
const READ_ONLY: [&str; 6] = [
    "@reverse",
    "thumbnail_display_urls",
    "o-cnt:characterEncoding",
    "o-cnt:chars",
    "o-module-romeka:access",
    "o-module-romeka:preview",
];

/// The records of [`records`], by the wire type that writes each one.
struct Records {
    items: Vec<String>,
    item_sets: Vec<String>,
    media: Vec<String>,
}

async fn write(app: &Router, method: &str, path: &str, body: &Value) -> Value {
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

/// An item, an item set and a media with a class, a template, a thumbnail, a site and a record that
/// links to them, and one media of each ingester.
async fn records(app: &Router, pool: &DbPool, seed: &Seed, asset: u64) -> Records {
    let item = format!("/api/items/{}", seed.item.0);
    let item_set = format!("/api/item_sets/{}", seed.item_set.0);
    let mut media = vec![format!("/api/media/{}", seed.media.0)];
    let other = write(app, "POST", "/api/items", &json!({})).await["o:id"].clone();
    for path in [&item, &item_set, &media[0]] {
        let described = json!({
            "o:thumbnail": {"o:id": asset},
            "o:resource_class": {"o:id": seed.class.0},
            "o:resource_template": {"o:id": seed.template.0},
            "dcterms:title": [
                {"type": "literal", "property_id": "auto", "@value": "Sample", "@language": "en"},
                {"type": "uri", "property_id": "auto", "@id": "http://example.com/a", "o:label": "A"},
                {"type": "resource", "property_id": "auto", "value_resource_id": other},
            ],
        });
        write(app, "PATCH", path, &described).await;
    }
    let site = json!({"o:site": [{"o:id": seed.site}]});
    write(app, "PATCH", &item, &site).await;
    let link =
        |id: u64| json!({"type": "resource", "property_id": "auto", "value_resource_id": id});
    let links = json!({"dcterms:title": [
        link(seed.item.0), link(seed.item_set.0), link(seed.media.0),
    ]});
    write(app, "POST", "/api/items", &links).await;

    let html = json!({"o:ingester": "html", "o:item": {"o:id": seed.item.0}, "html": "<p>x</p>"});
    let html = write(app, "POST", "/api/media", &html).await;
    media.push(format!("/api/media/{}", html["o:id"]));

    // The video is no browser's format, so it has a playable copy to report.
    let film = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/media-kinds/mjpeg.avi"
    );
    let film = std::fs::read(film).expect("the fixture");
    let data = json!({"o:ingester": "upload", "o:item": {"o:id": seed.item.0}, "file_index": 0});
    let uri = append_key("/api/media");
    let request = multipart_asset_request(&uri, "film.avi", &film, &data.to_string());
    let film = send(app.clone(), request).await;
    assert_eq!(film.status, StatusCode::OK, "{}", film.body);
    media.push(format!("/api/media/{}", film.json()["o:id"]));

    // These ingesters fetch from the web, so their rows are stored as an ingest leaves them.
    for (ingester, data) in [
        ("url", None),
        ("youtube", Some(json!({"id": "abc", "start": 1, "end": 2}))),
        ("oembed", Some(json!({"type": "photo", "title": "x"}))),
        (
            "iiif",
            Some(json!({"@id": "http://example.com/i", "width": 1})),
        ),
        ("iiif_presentation", Some(json!({"label": "x"}))),
    ] {
        let row = NewMedia {
            resource: NewResource {
                owner_id: Some(seed.user),
                resource_class_id: None,
                resource_template_id: None,
                thumbnail_id: None,
                title: None,
                is_public: true,
                created: None,
            },
            item_id: seed.item,
            ingester: ingester.to_string(),
            renderer: ingester.to_string(),
            data,
            source: Some("http://example.com/i".to_string()),
            media_type: None,
            storage_id: None,
            extension: None,
            sha256: None,
            size: None,
            has_original: false,
            has_thumbnails: false,
            position: None,
            lang: Some("en".to_string()),
            alt_text: Some("x".to_string()),
        };
        let row = with_db!(pool, |db| MediaRepo::new(db).create(&row).await).unwrap();
        media.push(format!("/api/media/{}", row.id().0));
    }
    Records {
        items: vec![item],
        item_sets: vec![item_set],
        media,
    }
}

/// The document without what every save changes.
fn without_modified(document: &Value) -> Value {
    let mut document = document.clone();
    let members = document.as_object_mut().expect("object");
    members.remove("o:modified");
    members.remove("romeka_revision");
    document
}

/// Send each document back by `PUT` and by `PATCH`, and answer the members the reads wrote.
async fn send_back(app: &Router, paths: &[String]) -> BTreeSet<String> {
    let mut members = BTreeSet::new();
    for path in paths {
        for method in ["PUT", "PATCH"] {
            let read = send(app.clone(), get(path, true)).await.json();
            members.extend(read.as_object().expect("object").keys().cloned());
            write(app, method, path, &read).await;
            let after = send(app.clone(), get(path, true)).await.json();
            assert_eq!(
                without_modified(&after),
                without_modified(&read),
                "{method} {path}"
            );
        }
    }
    members
}

/// The JSON names of the members of one wire struct, read from its source.
fn declared(source: &str, name: &str) -> BTreeSet<String> {
    let (_, body) = source
        .split_once(&format!("pub struct {name} {{\n"))
        .expect("the struct");
    let (body, _) = body.split_once("\n}").expect("its end");
    let mut names = BTreeSet::new();
    let (mut renamed, mut flattened) = (None, false);
    for line in body.lines().map(str::trim) {
        if line.starts_with("//") {
            continue;
        }
        if let Some((_, rest)) = line.split_once("rename = \"") {
            renamed = rest.split('"').next().map(str::to_string);
        }
        flattened |= line.contains("(flatten");
        if let Some((field, _)) = line
            .strip_prefix("pub ")
            .and_then(|field| field.split_once(':'))
        {
            let member = renamed.take().unwrap_or_else(|| field.to_string());
            if !std::mem::take(&mut flattened) {
                names.insert(member);
            }
        }
    }
    names
}

/// Every member the read side declares occurs in a document that is sent back here. A new member
/// fails this test until a record above has it, and then the write must take it.
#[tokio::test]
async fn a_document_read_is_a_document_the_api_takes_back() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (pool, seed) = seeded_pool().await;
    let asset = seed_system(&pool, &seed).await.asset;
    let app = router_with_store(pool.clone(), FileStore::new(dir.path(), "/files"));
    let records = records(&app, &pool.into(), &seed, asset).await;

    let mut seen = BTreeSet::new();
    for (paths, name, source) in [
        (
            &records.items,
            "Item",
            include_str!("../../omeka-api/src/wire/item.rs"),
        ),
        (
            &records.item_sets,
            "ItemSet",
            include_str!("../../omeka-api/src/wire/item_set.rs"),
        ),
        (
            &records.media,
            "Media",
            include_str!("../../omeka-api/src/wire/media.rs"),
        ),
    ] {
        let members = send_back(&app, paths).await;
        let declared = declared(source, name);
        assert!(declared.contains("o:id"), "{name}: {declared:?}");
        let absent: Vec<_> = declared.difference(&members).collect();
        assert!(absent.is_empty(), "no {name} record here has {absent:?}");
        seen.extend(members);
    }
    for member in READ_ONLY {
        assert!(seen.contains(member), "{member} in {seen:?}");
    }
}

/// A change made to the document that was read is stored, whatever the read-only members hold.
#[tokio::test]
async fn a_changed_document_is_stored() {
    let (app, seed) = seeded_router().await;
    for method in ["PUT", "PATCH"] {
        for path in [
            format!("/api/items/{}", seed.item.0),
            format!("/api/item_sets/{}", seed.item_set.0),
            format!("/api/media/{}", seed.media.0),
        ] {
            let mut document = send(app.clone(), get(&path, true)).await.json();
            let thumbnails = document["thumbnail_display_urls"].clone();
            document["dcterms:title"][0]["@value"] = json!(method);
            for member in READ_ONLY {
                document[member] = json!("changed");
            }
            write(&app, method, &path, &document).await;
            let after = send(app.clone(), get(&path, true)).await.json();
            assert_eq!(after["dcterms:title"][0]["@value"], method, "{path}");
            assert_eq!(after["thumbnail_display_urls"], thumbnails, "{path}");
        }
    }
}

/// A misspelt term, and a name close to a read-only member, is refused whatever it holds. Content
/// that is no list states no value, so without the refusal a typing error would pass in silence.
#[tokio::test]
async fn a_misspelt_term_is_refused_whatever_it_holds() {
    let (app, seed) = seeded_router().await;
    for path in [
        format!("/api/items/{}", seed.item.0),
        format!("/api/item_sets/{}", seed.item_set.0),
        format!("/api/media/{}", seed.media.0),
    ] {
        let read = send(app.clone(), get(&path, true)).await.json();
        for term in [
            "dcterms:nonsense",
            "nonsense",
            "@reversed",
            "o-cnt:char",
            "o-module-romeka:other",
        ] {
            for content in [
                json!("x"),
                json!({"@value": "x"}),
                json!([{"type": "literal", "property_id": "auto", "@value": "x"}]),
                json!([]),
                Value::Null,
            ] {
                for method in ["PUT", "PATCH"] {
                    let mut document = read.clone();
                    document[term] = content.clone();
                    let request = json_request(method, &append_key(&path), &document.to_string());
                    let answer = send(app.clone(), request).await;
                    let case = format!("{method} {path} {term} {content}: {}", answer.body);
                    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY, "{case}");
                    let errors = answer.json()["errors"].clone();
                    let keys: Vec<_> = errors.as_object().expect("errors").keys().collect();
                    assert_eq!(keys, [term], "{case}");
                }
            }
        }
        let after = send(app.clone(), get(&path, true)).await.json();
        assert_eq!(after, read, "{path}");
    }
}

/// The API reserves prefixes that start with `o-`. A database that holds one all the same keeps its
/// term: the member then states a value.
#[tokio::test]
async fn a_read_only_name_that_is_a_term_here_stores_its_value() {
    let (pool, seed) = seeded_pool().await;
    let db_pool: DbPool = pool.clone().into();
    let app = common::router(pool);
    let vocabulary = json!({
        "o:prefix": "o-cnt", "o:namespace_uri": "http://example.com/cnt#", "o:label": "Content",
    });
    let request = json_request(
        "POST",
        &append_key("/api/vocabularies"),
        &vocabulary.to_string(),
    );
    let refused = send(app.clone(), request).await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        refused.json()["errors"]["o:prefix"].is_array(),
        "{}",
        refused.body
    );

    let vocabulary = NewVocabulary {
        owner_id: None,
        namespace_uri: "http://example.com/cnt#".to_string(),
        prefix: "o-cnt".to_string(),
        label: "Content".to_string(),
        comment: None,
    };
    let vocabulary = with_db!(&db_pool, |db| VocabularyRepo::new(db)
        .create(&vocabulary)
        .await)
    .unwrap();
    let property = NewProperty {
        owner_id: None,
        vocabulary_id: vocabulary.id,
        local_name: "chars".to_string(),
        label: "Characters".to_string(),
        comment: None,
    };
    with_db!(&db_pool, |db| PropertyRepo::new(db).create(&property).await).unwrap();

    let path = format!("/api/items/{}", seed.item.0);
    let value = json!({"o-cnt:chars": [
        {"type": "literal", "property_id": "auto", "@value": "stored"}
    ]});
    write(&app, "PATCH", &path, &value).await;
    let read = send(app.clone(), get(&path, true)).await.json();
    assert_eq!(read["o-cnt:chars"][0]["@value"], "stored", "{read}");
    write(&app, "PUT", &path, &read).await;
    let after = send(app, get(&path, true)).await.json();
    assert_eq!(without_modified(&after), without_modified(&read));
}
