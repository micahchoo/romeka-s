//! An update keeps the data type, the link address and the note details of values that did not
//! change, and it finds each value by its content.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use axum::Router;
use common::{
    KEY_CREDENTIAL, KEY_IDENTITY, append_key, caller, get, json_request, request, router,
    seeded_engine_pool, seeded_pool, send,
};
use omeka_db::repos::{ApiKeyRepo, UserRepo};
use omeka_db::rows::{NewApiKey, NewUser};
use omeka_db::with_db;
use serde_json::{Value, json};
use sqlx::SqlitePool;

const AT: &str = "2026-12-20 10:00:00";

struct World {
    pool: SqlitePool,
    app: Router,
    /// The key of each role.
    author: String,
    editor: String,
    admin: String,
    /// The user ids of the author and the administrator.
    writer: i64,
    chief: i64,
    class: i64,
    /// The record under test, the author's, and its collection.
    record: i64,
    path: String,
    /// Two records of the administrator, one public.
    open: i64,
    closed: i64,
}

/// One stored value.
#[derive(Default, Clone, Copy)]
struct Row<'a> {
    term: &'a str,
    kind: &'a str,
    text: Option<&'a str>,
    link: Option<i64>,
    uri: Option<&'a str>,
    note: Option<i64>,
    private: bool,
}

fn text<'a>(term: &'a str, text: &'a str) -> Row<'a> {
    Row {
        term,
        kind: "literal",
        text: Some(text),
        ..Row::default()
    }
}

fn noted<'a>(value: &'a str, note: i64) -> Row<'a> {
    Row {
        note: Some(note),
        ..text("subject", value)
    }
}

fn link(term: &str, target: i64) -> Row<'_> {
    Row {
        term,
        kind: "resource:item",
        link: Some(target),
        ..Row::default()
    }
}

impl World {
    async fn new(kind: &str) -> Self {
        let (pool, seed) = seeded_pool().await;
        for name in ["subject", "relation", "date"] {
            sqlx::query("INSERT INTO property (vocabulary_id, local_name, label) VALUES (?, ?, ?)")
                .bind(seed.vocabulary.0 as i64)
                .bind(name)
                .bind(name)
                .execute(&pool)
                .await
                .unwrap();
        }
        let class = sqlx::query_scalar("SELECT MIN(id) FROM resource_class")
            .fetch_one(&pool)
            .await
            .unwrap();
        let (author, editor) = (caller(&pool, "author").await, caller(&pool, "editor").await);
        let mut world = Self {
            app: router(pool.clone()),
            pool,
            author: author.key,
            editor: editor.key,
            admin: format!("key_identity={KEY_IDENTITY}&key_credential={KEY_CREDENTIAL}"),
            writer: author.id.0 as i64,
            chief: seed.user.0 as i64,
            class,
            record: 0,
            path: String::new(),
            open: 0,
            closed: 0,
        };
        let (writer, chief) = (world.writer, world.chief);
        world.open = world.item(chief, true).await;
        world.closed = world.item(chief, false).await;
        let (record, collection) = match kind {
            "Item" => (world.item(writer, true).await, "items"),
            "ItemSet" => {
                let id = world.resource(kind, writer, true).await;
                world
                    .run(&format!(
                        "INSERT INTO item_set (id, is_open) VALUES ({id}, 1)"
                    ))
                    .await;
                (id, "item_sets")
            }
            _ => {
                let item = world.item(writer, true).await;
                (world.media(item, writer, true).await, "media")
            }
        };
        world.record = record;
        world.path = format!("/api/{collection}/{record}");
        world
    }

    async fn run(&self, sql: &str) {
        sqlx::query(sql).execute(&self.pool).await.unwrap();
    }

    async fn resource(&self, kind: &str, owner: i64, public: bool) -> i64 {
        sqlx::query("INSERT INTO resource (owner_id, is_public, created, resource_type, title) VALUES (?, ?, ?, ?, 'Case')")
            .bind(owner)
            .bind(public)
            .bind(AT)
            .bind(format!("Omeka\\Entity\\{kind}"))
            .execute(&self.pool)
            .await
            .unwrap()
            .last_insert_rowid()
    }

    async fn item(&self, owner: i64, public: bool) -> i64 {
        let id = self.resource("Item", owner, public).await;
        self.run(&format!("INSERT INTO item (id) VALUES ({id})"))
            .await;
        id
    }

    async fn media(&self, item: i64, owner: i64, public: bool) -> i64 {
        let id = self.resource("Media", owner, public).await;
        self.run(&format!(
            "INSERT INTO media (id, item_id, ingester, renderer, has_original, has_thumbnails, position) \
             VALUES ({id}, {item}, 'html', 'html', 0, 0, 1)"
        ))
        .await;
        id
    }

    async fn value(&self, on: i64, row: Row<'_>) {
        sqlx::query(
            "INSERT INTO value (resource_id, property_id, type, value, value_resource_id, uri, value_annotation_id, is_public) \
             VALUES (?, (SELECT id FROM property WHERE local_name = ?), ?, ?, ?, ?, ?, ?)",
        )
        .bind(on)
        .bind(row.term)
        .bind(row.kind)
        .bind(row.text)
        .bind(row.link)
        .bind(row.uri)
        .bind(row.note)
        .bind(!row.private)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn values(&self, rows: &[Row<'_>]) {
        for row in rows {
            self.value(self.record, *row).await;
        }
    }

    /// A private note with a class, and its values: each its text and whether it is public.
    async fn note(&self, owner: i64, texts: &[(&str, bool)]) -> i64 {
        let id = self.resource("ValueAnnotation", owner, false).await;
        self.run(&format!("INSERT INTO value_annotation (id) VALUES ({id})"))
            .await;
        let class = self.class;
        self.run(&format!(
            "UPDATE resource SET resource_class_id = {class} WHERE id = {id}"
        ))
        .await;
        for (value, public) in texts {
            let private = !public;
            self.value(
                id,
                Row {
                    private,
                    ..text("title", value)
                },
            )
            .await;
        }
        id
    }

    /// The stored values of the record in order: term, type, text, link, URI, then the note's
    /// owner, visibility, class and texts.
    async fn stored(&self) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT p.local_name || ' ' || v.type || ' ' || COALESCE(v.value, '-') || ' ' || COALESCE(v.value_resource_id, '-') || ' ' || COALESCE(v.uri, '-')
                 || COALESCE((SELECT ' note ' || a.owner_id || ' ' || a.is_public || ' ' || COALESCE(a.resource_class_id, '-') || ' '
                     || COALESCE((SELECT group_concat(n.value || ':' || n.is_public) FROM (SELECT * FROM value ORDER BY id) n WHERE n.resource_id = a.id), '')
                     FROM resource a WHERE a.id = v.value_annotation_id), '')
             FROM value v JOIN property p ON p.id = v.property_id WHERE v.resource_id = ? ORDER BY v.id",
        )
        .bind(self.record)
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }

    /// What `stored` prints for a value of `subject` with a note.
    fn line(&self, value: &str, owner: i64, texts: &str) -> String {
        format!(
            "subject literal {value} - - note {owner} 0 {} {texts}",
            self.class
        )
    }

    async fn read(&self, key: &str) -> Value {
        let answer = send(
            self.app.clone(),
            request("GET", &format!("{}?{key}", self.path)),
        )
        .await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        document(serde_json::from_str(&answer.body).unwrap())
    }

    async fn send(&self, method: &str, key: &str, body: &Value) -> (u16, Value) {
        let uri = format!("{}?{key}", self.path);
        let answer = send(
            self.app.clone(),
            json_request(method, &uri, &body.to_string()),
        )
        .await;
        let body = serde_json::from_str(&answer.body).unwrap();
        (answer.status.as_u16(), document(body))
    }

    async fn write(&self, method: &str, key: &str, body: &Value) {
        let (status, answer) = self.send(method, key, body).await;
        assert_eq!(status, 200, "{answer}");
    }

    async fn primary(&self, media: Option<i64>) {
        let media = media.map_or("NULL".to_string(), |id| id.to_string());
        self.run(&format!(
            "UPDATE item SET primary_media_id = {media} WHERE id = {}",
            self.record
        ))
        .await;
    }

    async fn primary_of(&self) -> Option<i64> {
        sqlx::query_scalar("SELECT primary_media_id FROM item WHERE id = ?")
            .bind(self.record)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

/// A document without the members only a read writes.
fn document(mut document: Value) -> Value {
    document.as_object_mut().unwrap().retain(|name, _| {
        !name.starts_with("o-module")
            && !name.starts_with("o-cnt")
            && !["@reverse", "thumbnail_display_urls", "o:modified"].contains(&name.as_str())
    });
    document
}

fn list<'a>(document: &'a mut Value, term: &str) -> &'a mut Vec<Value> {
    document[term].as_array_mut().unwrap()
}

/// A record with one value of each case, and what the administrator noted on it.
async fn full(kind: &str) -> World {
    let world = World::new(kind).await;
    let (writer, chief) = (world.writer, world.chief);
    let own = world.note(writer, &[("mine", false), ("ours", true)]).await;
    let mixed = world.note(chief, &[("seen", true), ("kept", false)]).await;
    let kept = world.note(chief, &[("all kept", false)]).await;
    let other = |term, kind, text, uri| Row {
        term,
        kind,
        text: Some(text),
        uri,
        ..Row::default()
    };
    world
        .values(&[
            text("title", "Case"),
            noted("a", own),
            link("subject", world.closed),
            link("subject", world.open),
            noted("b", mixed),
            noted("c", kept),
            other("date", "numeric:timestamp", "1901", None),
            other(
                "relation",
                "valuesuggest:lc:all",
                "Word",
                Some("https://example.org/w"),
            ),
            other("relation", "customvocab:999", "d", None),
            other(
                "relation",
                "customvocab:999",
                "",
                Some("https://example.org/e"),
            ),
            Row {
                kind: "customvocab:999",
                ..link("relation", world.open)
            },
            Row {
                kind: "resource:other",
                ..link("relation", world.open)
            },
            Row {
                kind: "other:link",
                ..link("relation", world.open)
            },
        ])
        .await;
    world
}

#[tokio::test]
async fn a_document_read_and_sent_back_changes_nothing_stored() {
    for kind in ["Item", "ItemSet", "Media"] {
        for method in ["PUT", "PATCH"] {
            for role in ["author", "editor", "global_admin"] {
                let world = full(kind).await;
                let key = match role {
                    "author" => &world.author,
                    "editor" => &world.editor,
                    _ => &world.admin,
                };
                let (before, sent) = (world.stored().await, world.read(key).await);
                let (status, answer) = world.send(method, key, &sent).await;
                assert_eq!((status, &answer), (200, &sent), "{kind} {method} {role}");
                assert_eq!(world.stored().await, before, "{kind} {method} {role}");
            }
        }
    }
}

#[tokio::test]
async fn a_round_trip_makes_no_history_entry() {
    let world = full("Item").await;
    let sent = world.read(&world.author).await;
    world.write("PUT", &world.author, &sent).await;
    let entries: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM romeka_item_history")
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert_eq!(entries, 0);
}

#[tokio::test]
async fn a_type_without_a_module_reads_by_the_column_it_fills() {
    let world = full("Item").await;
    let document = world.read(&world.admin).await;
    let relation = document["dcterms:relation"].as_array().unwrap();
    assert_eq!(relation[0]["type"], "uri");
    assert_eq!(relation[0]["@id"], "https://example.org/w");
    assert_eq!(relation[0]["o:label"], "Word");
    assert_eq!(relation[5]["type"], "resource");
    assert_eq!(relation[5]["value_resource_id"], world.open);
}

#[tokio::test]
async fn values_in_a_new_order_keep_their_notes() {
    for editor in [false, true] {
        let world = full("Item").await;
        let key = if editor { &world.editor } else { &world.author };
        let mut sent = world.read(key).await;
        list(&mut sent, "dcterms:subject").reverse();
        world.write("PUT", key, &sent).await;
        let stored = world.stored().await;
        let lines: Vec<&String> = stored
            .iter()
            .filter(|line| line.contains(" note "))
            .collect();
        assert_eq!(
            lines,
            [
                &world.line("c", world.chief, "all kept:0"),
                &world.line("b", world.chief, "seen:1,kept:0"),
                &world.line("a", world.writer, "mine:0,ours:1"),
            ],
            "editor: {editor}"
        );
    }
}

#[tokio::test]
async fn a_value_keeps_its_place_in_its_property() {
    let world = World::new("Item").await;
    let closed = link("subject", world.closed);
    let rows = [
        closed,
        text("subject", "a"),
        text("subject", "b"),
        closed,
        text("subject", "c"),
    ];
    world.values(&rows).await;
    let linked = format!("subject resource:item - {} -", world.closed);
    let line = |value: &str| format!("subject literal {value} - -");
    let mut sent = world.read(&world.author).await;
    sent["dcterms:title"] = json!([{"type": "literal", "property_id": "auto", "@value": "New"}]);
    list(&mut sent, "dcterms:subject").remove(0);
    world.write("PUT", &world.author, &sent).await;
    let stored = world.stored().await;
    let subject: Vec<&String> = stored
        .iter()
        .filter(|line| line.starts_with("sub"))
        .collect();
    assert_eq!(subject, [&linked, &line("b"), &line("c"), &linked]);

    sent.as_object_mut().unwrap().remove("dcterms:subject");
    world.write("PUT", &world.author, &sent).await;
    assert_eq!(world.stored().await[1..], [linked.clone(), linked]);
}

#[tokio::test]
async fn an_edited_value_keeps_its_note_and_a_deleted_one_does_not() {
    let world = full("Item").await;
    let mut sent = world.read(&world.author).await;
    let subject = list(&mut sent, "dcterms:subject");
    assert_eq!(subject[3]["@value"], "c");
    subject[3]["@value"] = json!("edited");
    list(&mut sent, "dcterms:date")[0]["@value"] = json!("1902");
    world.write("PUT", &world.author, &sent).await;
    let stored = world.stored().await;
    assert!(
        stored.contains(&world.line("edited", world.chief, "all kept:0")),
        "{stored:?}"
    );
    assert!(
        stored.contains(&"date literal 1902 - -".to_string()),
        "{stored:?}"
    );

    list(&mut sent, "dcterms:subject").retain(|value| value["@value"] != "edited");
    world.write("PUT", &world.author, &sent).await;
    let notes: Vec<String> =
        sqlx::query_scalar("SELECT value FROM value WHERE value IN ('all kept', 'edited', 'kept')")
            .fetch_all(&world.pool)
            .await
            .unwrap();
    assert_eq!(notes, ["kept"]);
}

#[tokio::test]
async fn a_note_keeps_its_details_when_its_text_changes_or_goes() {
    let world = full("Item").await;
    let mut sent = world.read(&world.author).await;
    let subject = list(&mut sent, "dcterms:subject");
    assert_eq!(subject[2]["@value"], "b");
    subject[2]["@annotation"]["dcterms:title"][0]["@value"] = json!("changed");
    world.write("PUT", &world.author, &sent).await;
    let changed = world.line("b", world.chief, "changed:1,kept:0");
    assert!(
        world.stored().await.contains(&changed),
        "{:?}",
        world.stored().await
    );

    let subject = list(&mut sent, "dcterms:subject");
    subject[2].as_object_mut().unwrap().remove("@annotation");
    subject[0].as_object_mut().unwrap().remove("@annotation");
    world.write("PUT", &world.author, &sent).await;
    let stored = world.stored().await;
    assert!(
        stored.contains(&world.line("b", world.chief, "kept:0")),
        "{stored:?}"
    );
    assert!(
        stored.contains(&"subject literal a - -".to_string()),
        "{stored:?}"
    );
}

#[tokio::test]
async fn two_values_with_one_text_are_told_apart_by_their_notes() {
    let world = World::new("Item").await;
    let first = world.note(world.writer, &[("mine", false)]).await;
    let second = world
        .note(world.chief, &[("seen", true), ("kept", false)])
        .await;
    world
        .values(&[text("title", "Case"), noted("a", first), noted("a", second)])
        .await;
    let mut sent = world.read(&world.author).await;
    list(&mut sent, "dcterms:subject").remove(0);
    world.write("PUT", &world.author, &sent).await;
    let kept = world.line("a", world.chief, "seen:1,kept:0");
    assert_eq!(world.stored().await[1..], [kept]);
}

#[tokio::test]
async fn exchanged_notes_move_with_their_owners() {
    for editor in [false, true] {
        let world = World::new("Item").await;
        let first = world.note(world.writer, &[("mine", false)]).await;
        let second = world
            .note(world.chief, &[("seen", true), ("kept", false)])
            .await;
        world
            .values(&[text("title", "Case"), noted("a", first), noted("b", second)])
            .await;
        let key = if editor { &world.editor } else { &world.author };
        let mut sent = world.read(key).await;
        let subject = list(&mut sent, "dcterms:subject");
        let note = subject[0]["@annotation"].take();
        subject[0]["@annotation"] = subject[1]["@annotation"].take();
        subject[1]["@annotation"] = note;
        world.write("PUT", key, &sent).await;
        assert_eq!(
            world.stored().await[1..],
            [
                world.line("a", world.chief, "seen:1,kept:0"),
                world.line("b", world.writer, "mine:0"),
            ],
            "editor: {editor}"
        );
        assert_eq!(world.read(key).await, sent, "editor: {editor}");
    }
}

#[tokio::test]
async fn a_note_does_not_move_onto_a_value_that_would_lose_its_own() {
    let world = World::new("Item").await;
    let first = world
        .note(world.chief, &[("one", true), ("kept one", false)])
        .await;
    let second = world
        .note(world.chief, &[("two", true), ("kept two", false)])
        .await;
    world
        .values(&[text("title", "Case"), noted("a", first), noted("b", second)])
        .await;
    let mut sent = world.read(&world.author).await;
    let subject = list(&mut sent, "dcterms:subject");
    subject[1]["@annotation"] = subject[0]["@annotation"].take();
    subject[0].as_object_mut().unwrap().remove("@annotation");
    world.write("PUT", &world.author, &sent).await;
    assert_eq!(
        world.stored().await[1..],
        [
            world.line("a", world.chief, "kept one:0"),
            world.line("b", world.chief, "one:1,kept two:0"),
        ]
    );
}

#[tokio::test]
async fn a_value_moved_to_another_property_is_a_new_value() {
    let world = World::new("Item").await;
    let note = world
        .note(world.chief, &[("seen", true), ("kept", false)])
        .await;
    world
        .values(&[text("title", "Case"), noted("a", note)])
        .await;
    let mut sent = world.read(&world.author).await;
    let mut moved = sent
        .as_object_mut()
        .unwrap()
        .remove("dcterms:subject")
        .unwrap();
    moved[0]["property_id"] = json!("auto");
    sent["dcterms:relation"] = moved;
    world.write("PUT", &world.author, &sent).await;
    let line = format!("relation literal a - - note {} 1 - seen:1", world.writer);
    assert_eq!(world.stored().await[1..], [line]);
}

#[tokio::test]
async fn one_body_sent_again_adds_nothing() {
    let world = World::new("Item").await;
    world
        .values(&[text("title", "Case"), link("subject", world.closed)])
        .await;
    let mut sent = world.read(&world.author).await;
    sent["dcterms:subject"] = json!([
        {"type": "resource:item", "property_id": "auto", "value_resource_id": world.closed}
    ]);
    let before = world.stored().await;
    for _ in 0..2 {
        world.write("PUT", &world.author, &sent).await;
        assert_eq!(world.stored().await, before);
    }
}

#[tokio::test]
async fn a_caller_with_view_all_deletes_a_value_by_leaving_it_out() {
    for method in ["PUT", "PATCH"] {
        let world = full("Item").await;
        let mut sent = world.read(&world.admin).await;
        let members = sent.as_object_mut().unwrap();
        members.retain(|name, _| !name.starts_with("dcterms:") || name == "dcterms:title");
        world.write(method, &world.admin, &sent).await;
        assert_eq!(world.stored().await, ["title literal Case - -"], "{method}");
    }
}

#[tokio::test]
async fn a_patch_of_one_property_replaces_the_values_its_caller_reads() {
    let world = full("Item").await;
    let title = json!([{"type": "literal", "property_id": "auto", "@value": "Only"}]);
    world
        .write("PATCH", &world.author, &json!({ "dcterms:title": title }))
        .await;
    let linked = format!("subject resource:item - {} -", world.closed);
    assert_eq!(
        world.stored().await,
        ["title literal Only - -".to_string(), linked]
    );
}

#[tokio::test]
async fn a_patch_without_a_value_keeps_every_value() {
    let world = full("Item").await;
    let before = world.stored().await;
    world
        .write("PATCH", &world.author, &json!({ "o:is_public": false }))
        .await;
    assert_eq!(world.stored().await, before);
}

#[tokio::test]
async fn a_change_of_owner_visibility_and_class_keeps_the_values() {
    let world = full("Item").await;
    let before = world.stored().await;
    let mut sent = world.read(&world.admin).await;
    sent["o:is_public"] = json!(false);
    sent["o:owner"] = json!({ "o:id": world.chief });
    sent["o:resource_class"] = json!({ "o:id": world.class });
    world.write("PUT", &world.admin, &sent).await;
    assert_eq!(world.stored().await, before);
}

#[tokio::test]
async fn a_new_value_of_a_term_list_that_is_gone_is_ignored() {
    let world = full("Item").await;
    let before = world.stored().await;
    let mut sent = world.read(&world.author).await;
    let gone = json!({"type": "customvocab:999", "property_id": "auto", "@value": "new"});
    list(&mut sent, "dcterms:relation").push(gone);
    world.write("PUT", &world.author, &sent).await;
    assert_eq!(world.stored().await, before);
}

#[tokio::test]
async fn an_update_keeps_the_primary_media_its_caller_does_not_read() {
    for method in ["PUT", "PATCH"] {
        let world = World::new("Item").await;
        let first = world.media(world.record, world.writer, true).await;
        let second = world.media(world.record, world.chief, false).await;
        world.primary(Some(second)).await;
        let mut sent = world.read(&world.author).await;
        assert_eq!(sent["o:primary_media"], Value::Null);
        world.write(method, &world.author, &sent).await;
        assert_eq!(world.primary_of().await, Some(second), "{method}");

        sent["o:primary_media"] = json!({ "o:id": first });
        world.write(method, &world.author, &sent).await;
        assert_eq!(world.primary_of().await, Some(first), "{method}");

        sent["o:primary_media"] = Value::Null;
        world.write(method, &world.author, &sent).await;
        assert_eq!(world.primary_of().await, None, "{method}");
    }
}

/// The record of [`full`] with a template that requires `relation` on it, on its notes too, and
/// with only the values and notes the author reads when `extra` is false.
async fn with_or_without(extra: bool) -> World {
    let world = full("Item").await;
    let (record, chief, closed) = (world.record, world.chief, world.closed);
    let media = world.media(record, chief, false).await;
    world.primary(Some(media)).await;
    world.run("DELETE FROM value WHERE type = 'resource:other' OR type = 'other:link' OR type LIKE 'customvocab%' OR type LIKE 'valuesuggest%'").await;
    world.value(record, link("relation", closed)).await;
    world
        .run("INSERT INTO resource_template (id, label) VALUES (77, 'Strict')")
        .await;
    world
        .run("INSERT INTO resource_template_property (resource_template_id, property_id, position, is_required, is_private) \
              SELECT 77, id, 1, 1, 0 FROM property WHERE local_name = 'relation'")
        .await;
    world
        .run("UPDATE resource SET resource_template_id = 77 WHERE resource_type = 'Omeka\\Entity\\ValueAnnotation'")
        .await;
    if !extra {
        world.primary(None).await;
        world
            .run(&format!(
                "DELETE FROM value WHERE value_resource_id = {closed}"
            ))
            .await;
        world
            .run(&format!("DELETE FROM value WHERE is_public = 0 AND resource_id IN (SELECT id FROM resource WHERE owner_id = {chief})"))
            .await;
        world
            .run("DELETE FROM resource WHERE resource_type = 'Omeka\\Entity\\ValueAnnotation' AND id NOT IN (SELECT resource_id FROM value)")
            .await;
    }
    world
}

#[tokio::test]
async fn the_answer_depends_only_on_what_the_caller_reads() {
    let title = json!([{"type": "literal", "property_id": "auto", "@value": "New"}]);
    let note =
        json!({"dcterms:title": [{"type": "literal", "property_id": "auto", "@value": "n"}]});
    let owned = |id: i64| {
        let mut note = note.clone();
        note["o:owner"] = json!({ "o:id": id });
        note
    };
    let probe = full("Item").await;
    let (chief, closed) = (probe.chief, probe.closed);
    let link =
        json!([{"type": "resource:item", "property_id": "auto", "value_resource_id": closed}]);
    type Change = Box<dyn Fn(&mut Value)>;
    let on_c = move |note: Value| -> Change {
        Box::new(move |sent| list(sent, "dcterms:subject")[3]["@annotation"] = note.clone())
    };
    let strict = json!({ "o:id": 77 });
    let changes: Vec<(&str, Change)> = vec![
        ("as read", Box::new(|_| {})),
        (
            "no subject",
            Box::new(|sent| {
                sent.as_object_mut().unwrap().remove("dcterms:subject");
            }),
        ),
        (
            "edited",
            Box::new(|sent| list(sent, "dcterms:subject")[3]["@value"] = json!("e")),
        ),
        ("a note", on_c(note.clone())),
        ("a note with an owner", on_c(owned(chief))),
        ("the same link", {
            let link = link.clone();
            Box::new(move |sent| sent["dcterms:relation"] = link.clone())
        }),
        ("a template", {
            let strict = strict.clone();
            Box::new(move |sent| sent["o:resource_template"] = strict.clone())
        }),
        ("a template and the same link", {
            let (strict, link) = (strict.clone(), link.clone());
            Box::new(move |sent| {
                sent["o:resource_template"] = strict.clone();
                sent["dcterms:relation"] = link.clone();
            })
        }),
        ("title only", {
            let title = title.clone();
            Box::new(move |sent| *sent = json!({ "dcterms:title": title }))
        }),
        ("link only", {
            let link = link.clone();
            Box::new(move |sent| *sent = json!({ "dcterms:relation": link }))
        }),
        (
            "template only",
            Box::new(move |sent| *sent = json!({ "o:resource_template": strict })),
        ),
        (
            "an unknown term",
            Box::new(|sent| sent["dcterms:nope"] = json!([])),
        ),
    ];
    for (name, change) in &changes {
        for method in ["PUT", "PATCH"] {
            let mut answers = Vec::new();
            for extra in [true, false] {
                let world = with_or_without(extra).await;
                let mut sent = world.read(&world.author).await;
                change(&mut sent);
                let answer = world.send(method, &world.author, &sent).await;
                answers.push((answer, world.read(&world.author).await));
            }
            assert_eq!(answers[0], answers[1], "{method}: {name}");
        }
    }
}

#[tokio::test]
async fn a_long_record_keeps_every_value() {
    let world = World::new("Item").await;
    let names: Vec<String> = (0..500).map(|at| format!("value {}", at / 2)).collect();
    world.value(world.record, text("title", "Case")).await;
    for name in &names {
        world.value(world.record, text("subject", name)).await;
        world
            .value(world.record, link("relation", world.closed))
            .await;
    }
    let before = world.stored().await;
    let sent = world.read(&world.author).await;
    world.write("PUT", &world.author, &sent).await;
    let mut after = world.stored().await;
    let (mut before, count) = (before, 1001);
    before.sort();
    after.sort();
    assert_eq!((after.len(), after), (count, before));
}

/// The round trip on the engine `ROMEKA_MYSQL_URL` chooses.
#[tokio::test]
async fn a_round_trip_keeps_links_and_notes_on_every_engine() {
    let (pool, seed) = seeded_engine_pool().await;
    let app = router(pool.clone());
    let writer = with_db!(&pool, |db| UserRepo::new(db)
        .create(&NewUser {
            email: "writer@example.com".to_string(),
            name: "Writer".to_string(),
            password_hash: None,
            role: "author".to_string(),
            is_active: true,
            created: None,
        })
        .await)
    .unwrap();
    let identity = "w".repeat(32);
    with_db!(&pool, |db| ApiKeyRepo::new(db)
        .create(&NewApiKey {
            id: identity.clone(),
            owner_id: writer.id,
            label: "Key".to_string(),
            credential_hash: bcrypt::hash("made-up", 4).unwrap(),
            last_ip: None,
            last_accessed: None,
            created: None,
        })
        .await)
    .unwrap();
    let post = async |body: Value| {
        let uri = append_key("/api/items");
        let answer = send(app.clone(), json_request("POST", &uri, &body.to_string())).await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        answer.json()["o:id"].as_u64().unwrap()
    };
    let closed = post(json!({ "o:is_public": false })).await;
    let value = |text: &str, public: bool| json!({"type": "literal", "property_id": "auto", "@value": text, "is_public": public});
    let mut first = value("a", true);
    first["@annotation"] = json!({
        "o:is_public": false,
        "o:resource_class": { "o:id": seed.class.0 },
        "dcterms:title": [value("one", true), value("two", false)],
    });
    let link = json!({"type": "resource:item", "property_id": "auto", "value_resource_id": closed});
    let id = post(json!({
        "o:owner": { "o:id": writer.id.0 },
        "dcterms:title": [first, link, value("b", true)],
    }))
    .await;
    let path = format!("/api/items/{id}");
    let read = async |uri: &str| {
        let answer = send(app.clone(), get(uri, true)).await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        answer.json()
    };
    let before = document(read(&path).await);
    let note = read("/api/value_annotations").await;
    let keyed = format!("{path}?key_identity={identity}&key_credential=made-up");
    let sent = send(app.clone(), request("GET", &keyed)).await.json();
    assert_eq!(sent["dcterms:title"].as_array().unwrap().len(), 2);
    let sent = document(sent).to_string();
    let answer = send(app.clone(), json_request("PUT", &keyed, &sent)).await;
    assert_eq!(answer.status, 200, "{}", answer.body);
    assert_eq!(document(read(&path).await), before);
    let after = read("/api/value_annotations").await;
    for name in [
        "o:is_public",
        "o:owner",
        "o:resource_class",
        "o:created",
        "dcterms:title",
    ] {
        assert_eq!(after[0][name], note[0][name], "{name}");
    }
    assert_eq!(after.as_array().unwrap().len(), 1);
}
