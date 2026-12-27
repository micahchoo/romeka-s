//! Records as an old or a damaged installation may hold them. An update compares its record with
//! what is stored at the write, so each of these must read alike in both places: one that does not
//! could never be saved again.
//!
//! SQLite, or MySQL and MariaDB with `ROMEKA_MYSQL_URL` (`common/engine.rs`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use axum::Router;
use common::{AUTHOR_KEY, engine, get, json_request, router, send};
use omeka_db::DbPool;
use serde_json::{Map, Value, json};

/// The columns of a value after its record and property.
const COLUMNS: &str = "type, value, uri, lang, value_resource_id, value_annotation_id, is_public";
/// An id that no table has.
const GONE: i64 = 99_999_999;

/// What the statements of a case may name.
struct Ids {
    record: i64,
    property: i64,
    /// A private item of another person.
    closed: i64,
    /// The first of the ids that are free for notes.
    note: i64,
}

impl Ids {
    /// A value of `owner`, with the columns of [`COLUMNS`].
    fn value(&self, owner: i64, columns: &str) -> String {
        let property = self.property;
        format!(
            "INSERT INTO `value` (resource_id, property_id, {COLUMNS}) \
             VALUES ({owner}, {property}, {columns})"
        )
    }

    /// A text of `owner`, with this note.
    fn noted(&self, owner: i64, note: i64) -> String {
        self.value(
            owner,
            &format!("'literal', 'text', NULL, NULL, NULL, {note}, 1"),
        )
    }

    /// A note with one text.
    fn note(&self, id: i64) -> Vec<String> {
        vec![
            resource(id, "ValueAnnotation"),
            format!("INSERT INTO value_annotation (id) VALUES ({id})"),
            self.value(id, "'literal', 'note', NULL, NULL, NULL, NULL, 1"),
        ]
    }

    fn set(&self, id: i64, columns: &str) -> String {
        format!("UPDATE resource SET {columns} WHERE id = {id}")
    }
}

fn resource(id: i64, kind: &str) -> String {
    let slash = if engine::is_mysql() { "\\\\" } else { "\\" };
    format!(
        "INSERT INTO resource (id, is_public, created, resource_type) \
         VALUES ({id}, 1, '2020-01-02 03:04:05', 'Omeka{slash}Entity{slash}{kind}')"
    )
}

/// A name, what to store, and how a save may refuse it: with a message about what is gone, as a
/// save of a new record with that link gets. A conflict is never such an answer.
type Case = (
    &'static str,
    fn(&Ids) -> Vec<String>,
    &'static [&'static str],
);

const SAVED: &[&str] = &[];
const NAMES_GONE: &[&str] = &["1452 (23000)", "FOREIGN KEY constraint failed", "not found"];

const CASES: &[Case] = &[
    (
        "two values name one note",
        |ids| {
            let (record, note) = (ids.record, ids.note);
            let mut all = ids.note(note);
            all.extend([ids.noted(record, note), ids.noted(record, note)]);
            all
        },
        SAVED,
    ),
    (
        "one note, far apart among many",
        |ids| {
            let mut all = Vec::new();
            for note in ids.note..ids.note + 510 {
                all.extend(ids.note(note));
                all.push(ids.noted(ids.record, note));
            }
            all.push(ids.noted(ids.record, ids.note));
            all
        },
        SAVED,
    ),
    (
        "notes of notes",
        |ids| {
            let mut all = vec![ids.noted(ids.record, ids.note)];
            for note in ids.note..ids.note + 5 {
                all.extend(ids.note(note));
                all.push(ids.noted(note, note + 1));
            }
            all.extend(ids.note(ids.note + 5));
            all
        },
        SAVED,
    ),
    (
        "notes in a loop",
        |ids| {
            let (one, two) = (ids.note, ids.note + 1);
            let mut all = ids.note(one);
            all.extend(ids.note(two));
            all.extend([
                ids.noted(ids.record, one),
                ids.noted(one, two),
                ids.noted(two, one),
                ids.noted(two, two),
            ]);
            all
        },
        SAVED,
    ),
    (
        "a record that is its own note",
        |ids| {
            let record = ids.record;
            vec![
                format!("INSERT INTO value_annotation (id) VALUES ({record})"),
                ids.noted(record, record),
            ]
        },
        SAVED,
    ),
    (
        "a note that is gone",
        |ids| vec![ids.noted(ids.record, GONE)],
        SAVED,
    ),
    (
        "a note that is an item",
        |ids| {
            vec![
                resource(ids.note, "Item"),
                format!("INSERT INTO item (id) VALUES ({})", ids.note),
                ids.noted(ids.record, ids.note),
            ]
        },
        SAVED,
    ),
    (
        "a note without its own row",
        |ids| {
            let mut all = ids.note(ids.note);
            all.remove(1);
            all.push(ids.noted(ids.record, ids.note));
            all
        },
        SAVED,
    ),
    (
        "notes without values",
        |ids| {
            let (one, two) = (ids.note, ids.note + 1);
            let mut all = Vec::new();
            for note in [one, two] {
                all.extend(ids.note(note));
                all.pop();
                all.push(ids.noted(ids.record, note));
            }
            all.push(ids.set(two, "is_public = 0, title = ''"));
            all
        },
        SAVED,
    ),
    (
        "a note whose owner and class are gone",
        |ids| {
            let mut all = ids.note(ids.note);
            all.push(ids.noted(ids.record, ids.note));
            let columns = format!("owner_id = {GONE}, resource_class_id = {GONE}");
            all.push(ids.set(ids.note, &columns));
            all
        },
        NAMES_GONE,
    ),
    (
        "odd types and texts",
        |ids| {
            [
                "'', 'text', NULL, NULL, NULL, NULL, 1",
                "'nobody:knows', 'text', NULL, NULL, NULL, NULL, 1",
                "'customvocab:9999', 'text', NULL, NULL, NULL, NULL, 0",
                "'literal', NULL, NULL, NULL, NULL, NULL, 1",
                "'literal', '', '', '', NULL, NULL, 1",
                "'literal', '  text ', NULL, 'no language', NULL, NULL, 0",
                "'uri', '', '', NULL, NULL, NULL, 1",
                "'uri', NULL, NULL, NULL, NULL, NULL, 1",
            ]
            .map(|columns| ids.value(ids.record, columns))
            .to_vec()
        },
        SAVED,
    ),
    (
        "links that lead nowhere",
        |ids| {
            [
                format!("'resource', NULL, NULL, NULL, {GONE}, NULL, 1"),
                format!("'resource:item', 'text', 'http://example.com', 'en', {GONE}, NULL, 0"),
                "'resource:item', NULL, NULL, NULL, NULL, NULL, 1".to_string(),
            ]
            .map(|columns| ids.value(ids.record, &columns))
            .to_vec()
        },
        NAMES_GONE,
    ),
    (
        "a private link and note",
        |ids| {
            let (record, note, closed) = (ids.record, ids.note, ids.closed);
            let mut all = ids.note(note);
            all.push(ids.value(
                record,
                &format!("'resource:item', NULL, NULL, NULL, {closed}, {note}, 0"),
            ));
            all
        },
        SAVED,
    ),
    (
        "a property that is gone",
        |ids| {
            let columns = "'literal', 'text', NULL, NULL, NULL, NULL, 1";
            vec![
                ids.value(ids.record, columns)
                    .replace(&format!(", {}, '", ids.property), &format!(", {GONE}, '")),
            ]
        },
        NAMES_GONE,
    ),
    (
        "no time of change",
        |ids| vec![ids.set(ids.record, "modified = NULL")],
        SAVED,
    ),
    (
        "times with fractions",
        |ids| {
            let time = "'2020-01-02 03:04:05.678901'";
            let mut all = ids.note(ids.note);
            all.push(ids.noted(ids.record, ids.note));
            for id in [ids.record, ids.note] {
                all.push(ids.set(id, &format!("created = {time}, modified = {time}")));
            }
            all
        },
        &["trailing input"],
    ),
    (
        "times before 1970",
        |ids| {
            let times = "created = '1001-01-01 00:00:00', modified = '1901-12-13 20:45:51'";
            vec![ids.set(ids.record, times)]
        },
        SAVED,
    ),
    (
        "a class, template and picture that are gone",
        |ids| {
            vec![ids.set(
            ids.record,
            &format!(
                "resource_class_id = {GONE}, resource_template_id = {GONE}, thumbnail_id = {GONE}"
            ),
        )]
        },
        NAMES_GONE,
    ),
    (
        "another title than its values say",
        |ids| vec![ids.set(ids.record, "title = ''")],
        SAVED,
    ),
];

/// Run statements with the checks of the schema off.
async fn plant(pool: &DbPool, statements: &[String]) {
    match pool {
        DbPool::Sqlite(pool) => {
            let mut conn = pool.acquire().await.unwrap();
            let off = "PRAGMA foreign_keys = OFF; BEGIN";
            sqlx::raw_sql(off).execute(&mut *conn).await.unwrap();
            for sql in statements {
                sqlx::raw_sql(sqlx::AssertSqlSafe(sql.as_str()))
                    .execute(&mut *conn)
                    .await
                    .unwrap();
            }
            let on = "COMMIT; PRAGMA foreign_keys = ON";
            sqlx::raw_sql(on).execute(&mut *conn).await.unwrap();
        }
        DbPool::MySql(pool) => {
            let mut conn = pool.acquire().await.unwrap();
            let off = "SET foreign_key_checks = 0";
            sqlx::raw_sql(off).execute(&mut *conn).await.unwrap();
            for sql in statements {
                sqlx::raw_sql(sqlx::AssertSqlSafe(sql.as_str()))
                    .execute(&mut *conn)
                    .await
                    .unwrap();
            }
            let on = "SET foreign_key_checks = 1";
            sqlx::raw_sql(on).execute(&mut *conn).await.unwrap();
        }
    }
}

/// Let two values name one note, which the schema of a new installation refuses.
async fn drop_the_unique_key(pool: &DbPool) {
    let statements = match pool {
        DbPool::Sqlite(pool) => {
            let table: String =
                sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE name = 'value'")
                    .fetch_one(pool)
                    .await
                    .unwrap();
            assert!(table.contains("value_annotation_id INTEGER UNIQUE"));
            let mut indexes: Vec<String> = sqlx::query_scalar(
                "SELECT sql FROM sqlite_master \
                 WHERE tbl_name = 'value' AND type = 'index' AND sql IS NOT NULL",
            )
            .fetch_all(pool)
            .await
            .unwrap();
            let table = table
                .replacen("value", "loose", 1)
                .replace("INTEGER UNIQUE", "INTEGER");
            let mut all = vec![
                table,
                "INSERT INTO loose SELECT * FROM value".to_string(),
                "DROP TABLE value".to_string(),
                "ALTER TABLE loose RENAME TO value".to_string(),
                "CREATE INDEX loose ON value (value_annotation_id)".to_string(),
            ];
            all.append(&mut indexes);
            all
        }
        DbPool::MySql(pool) => {
            let key: String = sqlx::query_scalar(
                "SELECT CAST(index_name AS CHAR) FROM information_schema.statistics \
                 WHERE table_schema = DATABASE() AND table_name = 'value' \
                 AND column_name = 'value_annotation_id' AND non_unique = 0",
            )
            .fetch_one(pool)
            .await
            .unwrap();
            vec![format!(
                "ALTER TABLE `value` DROP INDEX `{key}`, ADD INDEX loose (value_annotation_id)"
            )]
        }
    };
    plant(pool, &statements).await;
}

/// The statements for a record of `kind` with a title, owned by `owner`.
fn record(kind: &str, ids: &Ids, owner: u64, item: u64) -> Vec<String> {
    let id = ids.record;
    let (class, row) = match kind {
        "items" => ("Item", format!("INSERT INTO item (id) VALUES ({id})")),
        "item_sets" => (
            "ItemSet",
            format!("INSERT INTO item_set (id, is_open) VALUES ({id}, 1)"),
        ),
        _ => (
            "Media",
            format!(
                "INSERT INTO media (id, item_id, ingester, renderer, has_original, has_thumbnails) \
                 VALUES ({id}, {item}, 'html', 'html', 0, 0)"
            ),
        ),
    };
    vec![
        resource(id, class),
        row,
        ids.set(id, &format!("owner_id = {owner}, title = 'text'")),
    ]
}

/// The values of a document, by term.
fn values(document: &Value) -> Map<String, Value> {
    let is_value = |list: &Value| list[0].get("property_id").is_some();
    let members = document.as_object().unwrap().iter();
    members
        .filter(|(_, list)| is_value(list))
        .map(|(term, list)| (term.clone(), list.clone()))
        .collect()
}

/// Read the record at `uri` and send it back twice with each method. Answers what was refused.
async fn save_as_read(app: &Router, uri: &str, methods: [&str; 2]) -> Vec<String> {
    let mut refused = Vec::new();
    for method in methods.into_iter().flat_map(|method| [method; 2]) {
        let read = send(app.clone(), get(uri, false)).await;
        if read.status != 200 {
            refused.push(format!("GET {} {}", read.status, read.body));
            continue;
        }
        let mut body = read.json();
        if method == "PATCH" {
            body = Value::Object(values(&body));
        }
        if values(&body).is_empty() {
            body["dcterms:title"] =
                json!([{ "type": "literal", "property_id": "auto", "@value": "text" }]);
        }
        let saved = send(app.clone(), json_request(method, uri, &body.to_string())).await;
        if saved.status != 200 {
            refused.push(format!("{method} {} {}", saved.status, saved.body));
        }
    }
    refused
}

/// A seeded installation whose schema lets two values name one note.
async fn damaged_site() -> (DbPool, common::Seed, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let pool: DbPool = if engine::is_mysql() {
        engine::pool().await
    } else {
        let pool = omeka_db::open_file(dir.path().join("romeka.db"))
            .await
            .unwrap();
        omeka_db::migrate(&pool).await.unwrap();
        pool.into()
    };
    let seed = common::seed(&pool).await;
    drop_the_unique_key(&pool).await;
    (pool, seed, dir)
}

fn admin() -> String {
    let (identity, credential) = (common::KEY_IDENTITY, common::KEY_CREDENTIAL);
    format!("key_identity={identity}&key_credential={credential}")
}

// A test for each kind, so that they run side by side: every case is saved sixteen times.
#[tokio::test]
async fn an_odd_item_is_saved_as_often_as_it_is_sent() {
    save_every_case("items").await;
}

#[tokio::test]
async fn an_odd_item_set_is_saved_as_often_as_it_is_sent() {
    save_every_case("item_sets").await;
}

#[tokio::test]
async fn an_odd_media_is_saved_as_often_as_it_is_sent() {
    save_every_case("media").await;
}

async fn save_every_case(kind: &str) {
    let (pool, seed, _dir) = damaged_site().await;
    let author = common::author(&pool).await;
    let closed = 900_000;
    let private = format!("UPDATE resource SET is_public = 0 WHERE id = {closed}");
    let item = format!("INSERT INTO item (id) VALUES ({closed})");
    plant(&pool, &[resource(closed, "Item"), item, private]).await;
    let admin = admin();
    let app = router(pool.clone());
    let known = get(&format!("/api/items/{}?{admin}", seed.item.0), false);
    let known = send(app.clone(), known).await.json();
    let property = known["dcterms:title"][0]["property_id"].as_i64().unwrap();
    let mut next = 1_000_000;
    let mut refused = Vec::new();
    for (name, plan, may) in CASES {
        for (who, key) in [("admin", admin.as_str()), ("author", AUTHOR_KEY)] {
            for methods in [["PATCH", "PUT"], ["PUT", "PATCH"]] {
                let ids = Ids {
                    record: next,
                    property,
                    closed,
                    note: next + 1,
                };
                // Room for the notes the saves make, which take the ids after the last.
                next += 10_000;
                // A media of its own item: a save indexes the item with the texts of all its media.
                let item = ids.record + 5_000;
                let mut rows = vec![
                    resource(item, "Item"),
                    format!("INSERT INTO item (id) VALUES ({item})"),
                ];
                rows.extend(record(kind, &ids, author.0, item.unsigned_abs()));
                rows.extend(plan(&ids));
                plant(&pool, &rows).await;
                let uri = format!("/api/{kind}/{}?{key}", ids.record);
                for answer in save_as_read(&app, &uri, methods).await {
                    println!("{name}, {kind}, {who}: {answer}");
                    if !may.iter().any(|reason| answer.contains(reason)) {
                        refused.push(format!("{name}, {kind}, {who}: {answer}"));
                    }
                }
            }
        }
    }
    assert!(refused.is_empty(), "{}", refused.join("\n"));
}

/// A record whose values name, as their notes, a record of its kind and the note of another record.
/// Whatever is done with it, both stay whole.
#[tokio::test]
async fn a_damaged_note_takes_no_other_record_with_it() {
    let (pool, seed, _dir) = damaged_site().await;
    let app = router(pool.clone());
    let author = common::author(&pool).await;
    let known = get(&format!("/api/items/{}?{}", seed.item.0, admin()), false);
    let known = send(app.clone(), known).await.json();
    let property = known["dcterms:title"][0]["property_id"].as_i64().unwrap();
    let mut next = 1_000_000;
    for kind in ["items", "item_sets", "media"] {
        for method in ["PATCH", "PUT", "DELETE"] {
            let ids = |record| Ids {
                record,
                property,
                closed: 0,
                note: record + 1,
            };
            let (whole, broken) = (ids(next), ids(next + 100));
            next += 1000;
            let mut rows = record(kind, &whole, author.0, seed.item.0);
            rows.extend(whole.note(whole.note));
            rows.push(whole.noted(whole.record, whole.note));
            rows.extend(record(kind, &broken, author.0, seed.item.0));
            rows.push(broken.noted(broken.record, whole.record));
            rows.push(broken.noted(broken.record, whole.note));
            plant(&pool, &rows).await;
            let uri = |ids: &Ids| format!("/api/{kind}/{}?{}", ids.record, admin());
            let before = send(app.clone(), get(&uri(&whole), false)).await;
            assert_eq!(before.status, 200, "{}", before.body);
            let title = json!([{ "type": "literal", "property_id": "auto", "@value": "new" }]);
            let body = json!({ "dcterms:title": title }).to_string();
            let done = send(app.clone(), json_request(method, &uri(&broken), &body)).await;
            assert_eq!(done.status, 200, "{method} {kind}: {}", done.body);
            let after = send(app.clone(), get(&uri(&whole), false)).await;
            assert_eq!(after.body, before.body, "{method} {kind}");
        }
    }
}
