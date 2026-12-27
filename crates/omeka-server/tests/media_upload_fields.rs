//! The form fields a media file comes in (`Media/Ingester/Upload.php`): `file[N]`, which the
//! media's `file_index` names, and the plain `file` this API took first. Every case runs through
//! `POST /api/media` and as an `o:media` entry of `POST /api/items`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::path::Path;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{
    Answer, MULTIPART_BOUNDARY, Seed, append_key, caller, get, json_request, router_with_store,
    seeded_pool, send,
};
use omeka_media::store::FileStore;
use serde_json::{Value, json};

const NO_FILES: &str = "No files were uploaded";
const NO_INDEX: &str = "No file index was specified";
const NOT_SENT: &str = "No file uploaded for the specified index";

/// One file part: the field, the client file name and the bytes.
type Part<'a> = (&'a str, &'a str, &'a str);

fn form(uri: &str, data: &Value, parts: &[Part<'_>]) -> Request<Body> {
    let mut body = format!(
        "--{MULTIPART_BOUNDARY}\r\nContent-Disposition: form-data; name=\"data\"\r\n\r\n{data}\r\n"
    );
    for (field, name, bytes) in parts {
        body.push_str(&format!(
            "--{MULTIPART_BOUNDARY}\r\nContent-Disposition: form-data; name=\"{field}\"; \
             filename=\"{name}\"\r\nContent-Type: text/plain\r\n\r\n{bytes}\r\n"
        ));
    }
    body.push_str(&format!("--{MULTIPART_BOUNDARY}--\r\n"));
    Request::builder()
        .method("POST")
        .uri(uri)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={MULTIPART_BOUNDARY}"),
        )
        .body(Body::from(body))
        .unwrap()
}

async fn router_in(dir: &Path) -> (Router, Seed) {
    let (pool, seed) = seeded_pool().await;
    (router_with_store(pool, FileStore::new(dir, "/files")), seed)
}

/// Every file under `dir`, with its text.
fn stored(dir: &Path) -> Vec<String> {
    let mut texts = Vec::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else {
                texts.push(String::from_utf8_lossy(&std::fs::read(path).unwrap()).into_owned());
            }
        }
    }
    texts.sort();
    texts
}

fn upload(index: Value) -> Value {
    json!({"o:ingester": "upload", "file_index": index})
}

/// The text of the file the media `id` holds, and its source.
async fn held(app: &Router, dir: &Path, id: &Value) -> (String, String) {
    let media = send(
        app.clone(),
        get(&append_key(&format!("/api/media/{id}")), false),
    )
    .await
    .json();
    let name = media["o:filename"].as_str().expect("a stored file");
    let text = std::fs::read_to_string(dir.join("original").join(name)).unwrap();
    (text, media["o:source"].as_str().unwrap().to_string())
}

fn assert_refused(answer: &Answer, errors: &Value, case: &str) {
    assert_eq!(
        answer.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{case}: {}",
        answer.body
    );
    assert_eq!(&answer.json()["errors"], errors, "{case}");
}

/// The file each form gives a media, through both routes. The text of a part is its name here, so
/// the source and the bytes must agree.
#[tokio::test]
async fn a_media_takes_the_file_its_index_names() {
    let huge = "file[18446744073709551615]";
    let cases: &[(&str, &[Part<'_>], Value, &str)] = &[
        ("file[0]", &[("file[0]", "a", "a")], json!(0), "a"),
        ("text index", &[("file[0]", "a", "a")], json!("0"), "a"),
        (
            "any order",
            &[
                ("file[2]", "c", "c"),
                ("file[0]", "a", "a"),
                ("file[1]", "b", "b"),
            ],
            json!(1),
            "b",
        ),
        ("a gap", &[("file[7]", "h", "h")], json!("7"), "h"),
        (
            "file[] twice",
            &[("file[]", "a", "a"), ("file[]", "b", "b")],
            json!(1),
            "b",
        ),
        (
            "file[] after file[4]",
            &[("file[4]", "e", "e"), ("file[]", "f", "f")],
            json!(5),
            "f",
        ),
        ("plain file", &[("file", "a", "a")], json!(0), "a"),
        (
            "one index twice",
            &[("file[0]", "a", "a"), ("file[0]", "b", "b")],
            json!(0),
            "b",
        ),
        (
            "file, then file[0]",
            &[("file", "a", "a"), ("file[0]", "b", "b")],
            json!(0),
            "b",
        ),
        (
            "file[0], then file",
            &[("file[0]", "a", "a"), ("file", "b", "b")],
            json!(0),
            "b",
        ),
        (
            "a huge index",
            &[(huge, "z", "z"), ("file[0]", "a", "a")],
            json!(0),
            "a",
        ),
    ];
    for (case, parts, index, wanted) in cases {
        let dir = tempfile::tempdir().unwrap();
        let (app, seed) = router_in(dir.path()).await;
        let wanted = (wanted.to_string(), wanted.to_string());

        let mut data = upload(index.clone());
        data["o:item"] = json!({"o:id": seed.item.0});
        let answer = send(app.clone(), form(&append_key("/api/media"), &data, parts)).await;
        assert_eq!(answer.status, StatusCode::OK, "{case}: {}", answer.body);
        let media = held(&app, dir.path(), &answer.json()["o:id"]).await;
        assert_eq!(media, wanted, "{case}, media");

        let data = json!({"o:media": [upload(index.clone())]});
        let answer = send(app.clone(), form(&append_key("/api/items"), &data, parts)).await;
        assert_eq!(answer.status, StatusCode::OK, "{case}: {}", answer.body);
        let media = held(&app, dir.path(), &answer.json()["o:media"][0]["o:id"]).await;
        assert_eq!(media, wanted, "{case}, item");
        assert_eq!(stored(dir.path()).len(), 2, "{case}");
    }
}

/// A quoted file name is one value: a semicolon in it, or a quote a client escaped, does not end it.
#[tokio::test]
async fn a_file_name_keeps_its_semicolon() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _seed) = router_in(dir.path()).await;
    for (sent, wanted) in [
        ("one;two.txt", "one;two.txt"),
        ("a; name=b.txt", "a; name=b.txt"),
        (r#"say \"one;two\".txt"#, r#"say "one;two".txt"#),
    ] {
        let data = json!({"o:media": [upload(json!(0))]});
        let parts = [("file[0]", sent, "a")];
        let answer = send(app.clone(), form(&append_key("/api/items"), &data, &parts)).await;
        assert_eq!(answer.status, StatusCode::OK, "{sent}: {}", answer.body);
        let media = held(&app, dir.path(), &answer.json()["o:media"][0]["o:id"]).await;
        assert_eq!(media.1, wanted);
    }
}

/// The refusals of `Ingester/Upload.php`, and the names that are no index: 422 through both
/// routes, and nothing in the store.
#[tokio::test]
async fn a_form_without_the_named_file_is_refused() {
    let no_index = json!({"o:ingester": "upload"});
    let cases: &[(&str, &[&str], Value, &str)] = &[
        ("index not sent", &["file[0]"], upload(json!(1)), NOT_SENT),
        ("negative index", &["file[0]"], upload(json!(-1)), NOT_SENT),
        ("no file_index", &["file[0]"], no_index, NO_INDEX),
        (
            "null file_index",
            &["file[0]"],
            upload(Value::Null),
            NO_INDEX,
        ),
        ("file[01]", &["file[01]"], upload(json!(1)), NO_FILES),
        ("file[x]", &["file[x]"], upload(json!(0)), NO_FILES),
        ("file[-1]", &["file[-1]"], upload(json!(0)), NO_FILES),
        ("file[+1]", &["file[+1]"], upload(json!(1)), NO_FILES),
        ("file[0][a]", &["file[0][a]"], upload(json!(0)), NO_FILES),
        ("other field", &["files[0]"], upload(json!(0)), NO_FILES),
        ("no file", &[], upload(json!(0)), NO_FILES),
    ];
    let dir = tempfile::tempdir().unwrap();
    let (app, seed) = router_in(dir.path()).await;
    for (case, fields, media, message) in cases {
        let parts: Vec<Part<'_>> = fields.iter().map(|field| (*field, "a", "a")).collect();
        let error = json!({"error": [message]});

        let mut data = media.clone();
        data["o:item"] = json!({"o:id": seed.item.0});
        let answer = send(app.clone(), form(&append_key("/api/media"), &data, &parts)).await;
        assert_refused(&answer, &error, case);

        let data = json!({"o:media": [media]});
        let answer = send(app.clone(), form(&append_key("/api/items"), &data, &parts)).await;
        assert_refused(&answer, &json!({"o:media": [error]}), case);
        assert_eq!(stored(dir.path()), Vec::<String>::new(), "{case}");
    }
}

/// Several media of one item, public and private: each has its own file, two may name one file,
/// and a private item's media are private.
#[tokio::test]
async fn an_item_takes_several_files_in_one_request() {
    for public in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let (app, _seed) = router_in(dir.path()).await;
        let mut entries = [upload(json!(1)), upload(json!("0")), upload(json!(1))];
        for entry in &mut entries {
            entry["o:is_public"] = json!(public);
        }
        let data = json!({"o:is_public": public, "o:media": entries});
        let parts = [("file[0]", "a", "a"), ("file[1]", "b", "b")];
        let answer = send(app.clone(), form(&append_key("/api/items"), &data, &parts)).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        let item = answer.json();
        let media = item["o:media"].as_array().unwrap();
        assert_eq!(media.len(), 3);
        for (media, wanted) in media.iter().zip(["b", "a", "b"]) {
            let id = &media["o:id"];
            assert_eq!(held(&app, dir.path(), id).await.0, wanted);
            let anonymous = send(app.clone(), get(&format!("/api/media/{id}"), false)).await;
            let seen = if public {
                StatusCode::OK
            } else {
                StatusCode::NOT_FOUND
            };
            assert_eq!(anonymous.status, seen, "public: {public}");
        }
        assert_eq!(stored(dir.path()), ["a", "b", "b"]);
    }
}

/// One refused file of several refuses the item, and the files stored for the entries around it
/// leave the store: a media the item could not have keeps no bytes.
#[tokio::test]
async fn a_refused_file_takes_the_others_with_it() {
    let no_template = json!({
        "o:ingester": "html", "html": "x",
        "o:resource_template": {"o:id": 999_999},
    });
    let cases = [
        (
            "a refused type",
            upload(json!(1)),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            "an index not sent",
            upload(json!(9)),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            "a template that is not there",
            no_template,
            StatusCode::NOT_FOUND,
        ),
    ];
    for (case, bad, status) in cases {
        let dir = tempfile::tempdir().unwrap();
        let (app, _seed) = router_in(dir.path()).await;
        let data = json!({"o:media": [upload(json!(0)), bad, upload(json!(2))]});
        let parts = [
            ("file[0]", "a.txt", "a"),
            ("file[1]", "Thumbs.db", "cache"),
            ("file[2]", "c.txt", "c"),
        ];
        let answer = send(app.clone(), form(&append_key("/api/items"), &data, &parts)).await;
        assert_eq!(answer.status, status, "{case}: {}", answer.body);
        assert_eq!(stored(dir.path()), Vec::<String>::new(), "{case}");
    }
}

/// A database that refuses a row leaves no file behind that no row holds: none when the item is
/// refused, the first media's when the second is or has a value that is.
#[tokio::test]
async fn a_row_the_database_refuses_leaves_no_file() {
    for (trigger, left) in [
        ("BEFORE INSERT ON item", &[][..]),
        ("BEFORE INSERT ON media WHEN NEW.position = 2", &["a"][..]),
        ("BEFORE INSERT ON value WHEN NEW.value = 'b'", &["a"][..]),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (pool, seed) = seeded_pool().await;
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "CREATE TRIGGER refuse {trigger} BEGIN SELECT RAISE(ABORT, 'refused'); END"
        )))
        .execute(&pool)
        .await
        .unwrap();
        let app = router_with_store(pool.clone(), FileStore::new(dir.path(), "/files"));
        let mut entries = [upload(json!(0)), upload(json!(1)), upload(json!(2))];
        for (entry, name) in entries.iter_mut().zip(["a", "b", "c"]) {
            entry["dcterms:title"] =
                json!([{"property_id": "auto", "type": "literal", "@value": name}]);
        }
        let data = json!({"o:media": entries});
        let parts = [
            ("file[0]", "a", "a"),
            ("file[1]", "b", "b"),
            ("file[2]", "c", "c"),
        ];
        let answer = send(app, form(&append_key("/api/items"), &data, &parts)).await;
        assert_eq!(
            answer.status,
            StatusCode::INTERNAL_SERVER_ERROR,
            "{trigger}"
        );
        assert_eq!(stored(dir.path()), left, "{trigger}");
        let rows: Vec<String> =
            sqlx::query_scalar("SELECT source FROM media WHERE id > ? ORDER BY source")
                .bind(i64::try_from(seed.media.0).unwrap())
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(rows, left, "{trigger}: the rows");
    }
}

/// A step after the media row fails, here the index row of the item with its files: the row stays,
/// so its file stays with it.
#[tokio::test]
async fn a_media_row_keeps_its_file_when_a_later_step_fails() {
    let trigger = "fulltext_search WHEN NEW.resource = 'items' \
         AND EXISTS (SELECT 1 FROM media WHERE item_id = NEW.id AND source = 'b')";
    for (route, rows) in [
        ("/api/media", &["b"][..]),
        ("/api/items", &["a", "b", "c"][..]),
    ] {
        let case = format!("{route}, {trigger}");
        let dir = tempfile::tempdir().unwrap();
        let (pool, seed) = seeded_pool().await;
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "CREATE TRIGGER refuse BEFORE INSERT ON {trigger} \
                 BEGIN SELECT RAISE(ABORT, 'refused'); END"
        )))
        .execute(&pool)
        .await
        .unwrap();
        let app = router_with_store(pool.clone(), FileStore::new(dir.path(), "/files"));
        let mut entries = [upload(json!(0)), upload(json!(1)), upload(json!(2))];
        for entry in &mut entries {
            entry["dcterms:title"] =
                json!([{"property_id": "auto", "type": "literal", "@value": "T"}]);
        }
        let data = if route == "/api/media" {
            entries[1]["o:item"] = json!({"o:id": seed.item.0});
            entries[1].clone()
        } else {
            json!({"o:media": entries})
        };
        let parts = [
            ("file[0]", "a", "a"),
            ("file[1]", "b", "b"),
            ("file[2]", "c", "c"),
        ];
        let answer = send(app, form(&append_key(route), &data, &parts)).await;
        assert_eq!(answer.status, StatusCode::INTERNAL_SERVER_ERROR, "{case}");

        let media: Vec<(String, String)> = sqlx::query_as(
            "SELECT source, storage_id || '.' || extension FROM media \
                 WHERE id > ? AND has_original = 1 ORDER BY source",
        )
        .bind(i64::try_from(seed.media.0).unwrap())
        .fetch_all(&pool)
        .await
        .unwrap();
        let sources: Vec<&str> = media.iter().map(|(source, _)| source.as_str()).collect();
        assert_eq!(sources, rows, "{case}: the rows");
        for (source, name) in &media {
            let text = std::fs::read_to_string(dir.path().join("original").join(name));
            assert_eq!(
                text.ok().as_ref(),
                Some(source),
                "{case}: a row without its file"
            );
        }
        assert_eq!(stored(dir.path()), rows, "{case}: files no row names");
    }
}

/// A caller who may not write stores nothing, on either route.
#[tokio::test]
async fn a_caller_without_the_right_stores_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (pool, seed) = seeded_pool().await;
    let researcher = caller(&pool, "researcher").await;
    let author = caller(&pool, "author").await;
    let app = router_with_store(pool, FileStore::new(dir.path(), "/files"));
    let parts = [("file[0]", "a", "a")];
    let mut media = upload(json!(0));
    media["o:item"] = json!({"o:id": seed.item.0});
    let item = json!({"o:media": [upload(json!(0))]});
    for (who, uri, data) in [
        ("visitor", "/api/media".to_string(), &media),
        ("visitor", "/api/items".to_string(), &item),
        ("researcher", researcher.uri("/api/media"), &media),
        ("researcher", researcher.uri("/api/items"), &item),
        (
            "author, on an item of another",
            author.uri("/api/media"),
            &media,
        ),
    ] {
        let answer = send(app.clone(), form(&uri, data, &parts)).await;
        assert_eq!(
            answer.status,
            StatusCode::FORBIDDEN,
            "{who}: {}",
            answer.body
        );
        assert_eq!(stored(dir.path()), Vec::<String>::new(), "{who}");
    }
}

/// `AssetAdapter::hydrate` reads `$fileData['file']` itself, so an asset has no numbered field.
#[tokio::test]
async fn an_asset_takes_the_plain_field_only() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _seed) = router_in(dir.path()).await;
    let uri = append_key("/api/assets");
    let numbered = send(
        app.clone(),
        form(&uri, &json!({}), &[("file[0]", "a.txt", "a")]),
    )
    .await;
    assert_refused(
        &numbered,
        &json!({"file": ["No file was uploaded"]}),
        "file[0]",
    );
    let both = [("file", "a.txt", "a"), ("file[0]", "b.txt", "b")];
    let plain = send(app, form(&uri, &json!({}), &both)).await;
    assert_eq!(plain.status, StatusCode::OK, "{}", plain.body);
    assert_eq!(stored(dir.path()), ["a"]);
}

/// A JSON create carries no form, so an upload in it has no file.
#[tokio::test]
async fn a_json_body_has_no_files() {
    let dir = tempfile::tempdir().unwrap();
    let (app, _seed) = router_in(dir.path()).await;
    let data = json!({"o:media": [upload(json!(0))]}).to_string();
    let answer = send(app, json_request("POST", &append_key("/api/items"), &data)).await;
    assert_refused(
        &answer,
        &json!({"o:media": [{"error": [NO_FILES]}]}),
        "json",
    );
}
