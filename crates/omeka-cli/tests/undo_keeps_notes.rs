//! Undo and "Put this value back" restore a value with its type, its address and its notes.
//!
//! A note is a value's annotation: a resource with an owner, a class, an item type, a thumbnail,
//! a visibility and values of its own.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod bulk_site;
mod import_site;

use bulk_site::*;
use serde_json::{Value, json};

struct World {
    site: Site,
    author: Person,
    editor: Person,
    writer: i64,
    chief: i64,
    subject: i64,
    /// The author's record.
    record: i64,
}

impl World {
    /// The author's record with a value of each case: three with a note, one of a data type
    /// nobody registers with an address, one without.
    async fn new() -> Self {
        let site = site().await;
        let author = Person::new(&site, "author").await;
        let editor = Person::new(&site, "editor").await;
        let record = item(&site, "Record", &[]).await as i64;
        let mut world = Self {
            site,
            author,
            editor,
            writer: 0,
            chief: 0,
            subject: 0,
            record,
        };
        world.writer = world.one("SELECT id FROM user WHERE role = 'author'").await;
        world.chief = world
            .one("SELECT id FROM user WHERE role = 'global_admin'")
            .await;
        world.subject = world.property("subject").await;
        let writer = world.writer;
        world
            .run(&format!(
                "UPDATE resource SET owner_id = {writer} WHERE id = {record}"
            ))
            .await;
        world
            .run("INSERT INTO resource_template (label) VALUES ('Remark')")
            .await;
        world
            .run("INSERT INTO asset (name, media_type, storage_id) VALUES ('a', 'image/png', 'a')")
            .await;
        let own = world
            .note(writer, false, &[("mine", false), ("ours", true)])
            .await;
        let mixed = world
            .note(world.chief, true, &[("seen", true), ("kept", false)])
            .await;
        let closed = world.note(world.chief, false, &[("all kept", false)]).await;
        world.text("own", Some(own)).await;
        world.text("mixed", Some(mixed)).await;
        world.text("closed", Some(closed)).await;
        world.text("plain", None).await;
        world
            .value("date", "numeric:timestamp", "'1901', NULL")
            .await;
        world
            .value(
                "relation",
                "valuesuggest:lc:all",
                "'Word', 'https://example.org/w'",
            )
            .await;
        world
    }

    async fn one(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_one(&self.site.pool)
            .await
            .unwrap()
    }

    async fn property(&self, name: &str) -> i64 {
        self.one(&format!(
            "SELECT p.id FROM property p JOIN vocabulary v ON v.id = p.vocabulary_id \
             WHERE v.prefix = 'dcterms' AND p.local_name = '{name}'"
        ))
        .await
    }

    async fn run(&self, sql: &str) -> i64 {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&self.site.pool)
            .await
            .unwrap()
            .last_insert_rowid()
    }

    /// A note with every detail, made long ago.
    async fn note(&self, owner: i64, public: bool, texts: &[(&str, bool)]) -> i64 {
        let id = self
            .run(&format!(
                "INSERT INTO resource (owner_id, resource_class_id, resource_template_id, thumbnail_id, title, is_public, created, resource_type) \
                 VALUES ({owner}, (SELECT MIN(id) FROM resource_class), (SELECT MAX(id) FROM resource_template), \
                     (SELECT MAX(id) FROM asset), NULL, {public}, '2020-01-02 03:04:05', 'Omeka\\Entity\\ValueAnnotation')"
            ))
            .await;
        self.run(&format!("INSERT INTO value_annotation (id) VALUES ({id})"))
            .await;
        let source = self.property("source").await;
        for (text, public) in texts {
            self.run(&format!(
                "INSERT INTO value (resource_id, property_id, type, value, is_public) \
                 VALUES ({id}, {source}, 'literal', '{text}', {public})"
            ))
            .await;
        }
        id
    }

    async fn text(&self, text: &str, note: Option<i64>) {
        let (record, subject) = (self.record, self.subject);
        let note = note.map_or("NULL".to_string(), |id| id.to_string());
        self.run(&format!(
            "INSERT INTO value (resource_id, property_id, type, value, value_annotation_id, is_public) \
             VALUES ({record}, {subject}, 'literal', '{text}', {note}, 1)"
        ))
        .await;
    }

    async fn value(&self, term: &str, kind: &str, value_and_uri: &str) {
        let (record, property) = (self.record, self.property(term).await);
        self.run(&format!(
            "INSERT INTO value (resource_id, property_id, type, value, uri, is_public) \
             VALUES ({record}, {property}, '{kind}', {value_and_uri}, 1)"
        ))
        .await;
    }

    /// The stored values of the record in order, each with every detail of its note.
    async fn stored(&self) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT p.local_name || ' ' || v.type || ' ' || COALESCE(v.value, '-') || ' ' || COALESCE(v.uri, '-') || ' ' || v.is_public
                 || COALESCE((SELECT ' note ' || COALESCE(a.owner_id, '-') || ' ' || a.is_public || ' ' || COALESCE(a.resource_class_id, '-')
                     || ' ' || COALESCE(a.resource_template_id, '-') || ' ' || COALESCE(a.thumbnail_id, '-') || ' ' || a.created || ' '
                     || COALESCE((SELECT group_concat(n.value || ':' || n.is_public) FROM (SELECT * FROM value ORDER BY id) n WHERE n.resource_id = a.id), '')
                     FROM resource a WHERE a.id = v.value_annotation_id), '')
             FROM value v JOIN property p ON p.id = v.property_id WHERE v.resource_id = ? ORDER BY v.id",
        )
        .bind(self.record)
        .fetch_all(&self.site.pool)
        .await
        .unwrap()
    }

    /// The stored line of the subject `text`.
    async fn line(&self, text: &str) -> Option<String> {
        let start = format!("subject literal {text} ");
        self.stored()
            .await
            .into_iter()
            .find(|line| line.starts_with(&start))
    }

    /// The ids of the record's values and of their notes.
    async fn ids(&self) -> Vec<(i64, Option<i64>)> {
        sqlx::query_as(
            "SELECT id, value_annotation_id FROM value WHERE resource_id = ? ORDER BY id",
        )
        .bind(self.record)
        .fetch_all(&self.site.pool)
        .await
        .unwrap()
    }

    async fn notes(&self) -> i64 {
        self.one(
            "SELECT COUNT(*) FROM resource WHERE resource_type = 'Omeka\\Entity\\ValueAnnotation'",
        )
        .await
    }

    fn who(&self, role: &str) -> Option<&Person> {
        match role {
            "author" => Some(&self.author),
            "editor" => Some(&self.editor),
            _ => None,
        }
    }

    async fn send(
        &self,
        role: &str,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        match self.who(role) {
            Some(person) => person.send(method, path, body).await,
            None => admin(&self.site, method, path, body).await,
        }
    }

    /// Run `ops` on the record as a bulk change; answers the number of the run.
    async fn bulk(&self, role: &str, ops: Value) -> u64 {
        let body = json!({
            "query": { "id": [self.record] },
            "change": { "kind": "edit", "values": ops },
        });
        let (status, preview) = self
            .send(role, "POST", "/api/romeka/bulk", Some(body))
            .await;
        assert_eq!(status, 201, "{preview}");
        let id = preview["id"].as_u64().unwrap();
        assert_eq!(self.act(role, id, "run").await["status"], "done");
        id
    }

    async fn act(&self, role: &str, id: u64, action: &str) -> Value {
        let path = format!("/api/romeka/bulk/{id}/{action}");
        let (status, started) = self.send(role, "POST", &path, Some(json!({}))).await;
        assert_eq!(status, 200, "{started}");
        settled(&self.site, id).await
    }

    fn clear(&self) -> Value {
        json!([{ "op": "clear", "property": self.subject }])
    }

    /// Leave out of what is stored what an older version did not store: the details of notes.
    async fn as_older(&self, table: &str, column: &str) {
        fn strip(value: &mut Value) {
            match value {
                Value::Object(members) => {
                    members.remove("note");
                    members.values_mut().for_each(strip);
                }
                Value::Array(list) => list.iter_mut().for_each(strip),
                _ => {}
            }
        }
        let stored: Vec<(i64, String)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT rowid, {column} FROM {table} WHERE {column} IS NOT NULL"
        )))
        .fetch_all(&self.site.pool)
        .await
        .unwrap();
        assert!(!stored.is_empty());
        for (row, text) in stored {
            let mut value: Value = serde_json::from_str(&text).unwrap();
            strip(&mut value);
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE {table} SET {column} = ? WHERE rowid = ?"
            )))
            .bind(value.to_string())
            .bind(row)
            .execute(&self.site.pool)
            .await
            .unwrap();
        }
    }

    /// How many notes the author may open by themselves.
    async fn listed(&self) -> usize {
        let path = "/api/resources?per_page=1000";
        let (status, listed) = self.author.send("GET", path, None).await;
        assert_eq!(status, 200, "{listed}");
        let is_note = |found: &&Value| {
            let id = found["@id"].as_str().unwrap();
            id.contains("/value_annotations/")
        };
        listed.as_array().unwrap().iter().filter(is_note).count()
    }

    async fn history(&self, role: &str) -> Vec<Value> {
        let path = format!("/api/romeka/items/{}/history", self.record);
        let (status, answer) = self.send(role, "GET", &path, None).await;
        assert_eq!(status, 200, "{answer}");
        answer["entries"].as_array().unwrap().clone()
    }

    /// Edit the record as the item form does: read it, change it, send it back.
    async fn edit(&self, role: &str, change: impl FnOnce(&mut Value)) {
        let path = format!("/api/items/{}", self.record);
        let (_, mut document) = self.send(role, "GET", &path, None).await;
        change(&mut document);
        let (status, answer) = self.send(role, "PUT", &path, Some(document)).await;
        assert_eq!(status, 200, "{answer}");
    }

    async fn remove(&self, role: &str, term: &str) {
        self.edit(role, |item| {
            item.as_object_mut().unwrap().remove(term);
        })
        .await;
    }

    /// Put back the values of `term` as they were before the newest change of it that `role`
    /// reads.
    async fn put_back(&self, role: &str, term: &str) -> (u16, Value) {
        let (entry, change) = self.newest(role, term).await;
        self.put_back_change(
            role,
            entry,
            &json!({ "field": "values", "property_id": change["property_id"] }),
        )
        .await
    }

    async fn put_back_change(&self, role: &str, entry: u64, change: &Value) -> (u16, Value) {
        let path = format!("/api/romeka/items/{}/history/{entry}/put-back", self.record);
        self.send(role, "POST", &path, Some(change.clone())).await
    }

    /// The newest change of `term` that `role` reads, and the entry it is in.
    async fn newest(&self, role: &str, term: &str) -> (u64, Value) {
        for entry in self.history(role).await {
            for change in entry["changes"].as_array().unwrap() {
                if change["term"] == term {
                    return (entry["id"].as_u64().unwrap(), change.clone());
                }
            }
        }
        panic!("no change of {term} in what {role} reads");
    }

    /// The texts of the notes on one side of the newest change of the subject, by value.
    async fn told(&self, role: &str) -> Vec<(String, Vec<String>)> {
        let (_, change) = self.newest(role, "dcterms:subject").await;
        let side = change["before"].as_array().unwrap();
        side.iter()
            .map(|value| {
                let note = value["@annotation"].as_object();
                let texts = note.into_iter().flat_map(|note| note.values());
                let texts = texts.flat_map(|values| values.as_array().unwrap());
                (
                    value["display"].as_str().unwrap().to_string(),
                    texts
                        .map(|text| text["display"].as_str().unwrap().to_string())
                        .collect(),
                )
            })
            .collect()
    }
}

const ROLES: [&str; 3] = ["author", "editor", "admin"];

/// What `told` answers.
fn told(values: &[(&str, &[&str])]) -> Vec<(String, Vec<String>)> {
    let owned = |texts: &[&str]| texts.iter().map(ToString::to_string).collect();
    values
        .iter()
        .map(|(value, texts)| (value.to_string(), owned(texts)))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_undo_of_a_clear_puts_back_every_detail_of_the_notes() {
    for role in ROLES {
        let world = World::new().await;
        let (before, notes) = (world.stored().await, world.notes().await);

        let run = world.bulk(role, world.clear()).await;
        assert_eq!(world.notes().await, 0, "a removed value takes its note");
        assert_eq!(world.act(role, run, "undo").await["status"], "undone");

        assert_eq!(world.stored().await, before, "{role}");
        assert_eq!(world.notes().await, notes, "{role}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_undo_leaves_the_values_the_change_did_not_touch() {
    for role in ROLES {
        let world = World::new().await;
        let (before, ids) = (world.stored().await, world.ids().await);

        let kind = world.property("type").await;
        let add =
            json!([{ "op": "add", "property": kind, "value": { "type": "literal", "text": "x" } }]);
        let run = world.bulk(role, add).await;
        world.act(role, run, "undo").await;
        assert_eq!(world.stored().await, before, "{role}");
        assert_eq!(world.ids().await, ids, "{role}: the same rows");

        let hide = json!([{ "op": "visibility", "property": world.subject, "isPublic": false }]);
        let run = world.bulk(role, hide).await;
        world.act(role, run, "undo").await;
        assert_eq!(world.stored().await, before, "{role}");
        let notes = |ids: Vec<(i64, Option<i64>)>| ids.into_iter().filter_map(|(_, note)| note);
        assert!(
            notes(world.ids().await).eq(notes(ids)),
            "{role}: the same notes"
        );
    }
}

/// An older version stored the values of a note without its details.
#[tokio::test(flavor = "multi_thread")]
async fn an_undo_of_an_older_version_keeps_what_is_there_and_restores_the_rest_private() {
    let world = World::new().await;
    let before = world.stored().await;
    assert_eq!(world.listed().await, 2, "their own and the public one");
    let hide = json!([{ "op": "visibility", "property": world.subject, "isPublic": false }]);
    let run = world.bulk("author", hide).await;
    world.as_older("romeka_bulk_target", "image").await;
    world.act("author", run, "undo").await;
    assert_eq!(world.stored().await, before, "the notes were never gone");

    let run = world.bulk("author", world.clear()).await;
    world.as_older("romeka_bulk_target", "image").await;
    world.act("author", run, "undo").await;
    for (value, texts) in [
        ("own", "mine:0,ours:1"),
        ("mixed", "seen:1,kept:0"),
        ("closed", "all kept:0"),
    ] {
        let line = world.line(value).await.unwrap();
        assert!(line.contains(" 1 note - 0 - - - "), "{line}");
        assert!(line.ends_with(texts), "{line}");
    }
    assert_eq!(world.listed().await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_history_shows_the_notes_its_reader_may_read() {
    let world = World::new().await;
    world.remove("admin", "dcterms:subject").await;
    let all = told(&[
        ("own", &["mine", "ours"]),
        ("mixed", &["seen", "kept"]),
        ("closed", &["all kept"]),
        ("plain", &[]),
    ]);
    assert_eq!(world.told("admin").await, all);
    assert_eq!(world.told("editor").await, all);
    let own = told(&[
        ("own", &["mine", "ours"]),
        ("mixed", &["seen"]),
        ("closed", &[]),
        ("plain", &[]),
    ]);
    assert_eq!(world.told("author").await, own);

    // An entry of an older version does not name the owner of a note.
    world.as_older("romeka_item_history", "changes").await;
    assert_eq!(world.told("admin").await, all);
    let own = told(&[
        ("own", &["ours"]),
        ("mixed", &["seen"]),
        ("closed", &[]),
        ("plain", &[]),
    ]);
    assert_eq!(world.told("author").await, own);
}

/// The answer names no owner, class or visibility of a note.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_outside_what_its_reader_reads_is_no_entry() {
    let world = World::new().await;
    let entries = world.history("author").await.len();
    world
        .edit("admin", |item| {
            let closed = &mut item["dcterms:subject"][2]["@annotation"]["dcterms:source"][0];
            assert_eq!(closed["@value"], "all kept");
            closed["@value"] = json!("changed");
        })
        .await;
    assert_eq!(world.history("author").await.len(), entries);
    let (_, change) = world.newest("admin", "dcterms:subject").await;
    let note = &change["before"][2]["@annotation"];
    assert_eq!(note["dcterms:source"][0]["display"], "all kept");
    assert_eq!(note.as_object().unwrap().len(), 1, "{note}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_put_back_restores_a_removed_value_with_its_note() {
    for role in ROLES {
        let world = World::new().await;
        let before = world.line("own").await;
        let (mixed, closed) = (world.line("mixed").await, world.line("closed").await);
        world.remove(role, "dcterms:subject").await;
        assert_eq!(world.line("own").await, None);

        let (status, item) = world.put_back(role, "dcterms:subject").await;
        assert_eq!(status, 200, "{item}");
        assert_eq!(item["dcterms:subject"][0]["@value"], "own");
        assert_eq!(world.line("own").await, before, "{role}");
        assert_eq!(world.line("mixed").await, mixed, "{role}");
        assert_eq!(world.line("closed").await, closed, "{role}");
        assert_eq!(world.history(role).await[0]["source"]["kind"], "edit");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_put_back_restores_the_type_and_the_address() {
    for role in ROLES {
        for term in ["dcterms:relation", "dcterms:date"] {
            let world = World::new().await;
            let mut before = world.stored().await;
            before.sort();
            world.remove(role, term).await;
            let (status, answer) = world.put_back(role, term).await;
            assert_eq!(status, 200, "{answer}");
            let mut after = world.stored().await;
            after.sort();
            assert_eq!(after, before, "{role} {term}");
        }
    }
}

/// The other half of the same case: the value is still there, with a new label or text.
#[tokio::test(flavor = "multi_thread")]
async fn a_put_back_over_an_edited_value_restores_its_type() {
    let world = World::new().await;
    let before = world.stored().await;
    world
        .edit("author", |item| {
            item["dcterms:relation"][0]["o:label"] = json!("Other word");
            item["dcterms:date"][0]["@value"] = json!("1950");
        })
        .await;
    world.put_back("author", "dcterms:relation").await;
    world.put_back("author", "dcterms:date").await;
    assert_eq!(world.stored().await, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_put_back_leaves_what_its_maker_does_not_read() {
    let world = World::new().await;
    let kept = world.line("mixed").await;
    let hidden = world.site.send(
        "POST",
        "/api/items",
        Some(json!({ "dcterms:title": title("Closed"), "o:is_public": false })),
    );
    let hidden = hidden.await.json()["o:id"].as_i64().unwrap();
    let (record, subject) = (world.record, world.subject);
    world
        .run(&format!(
            "INSERT INTO value (resource_id, property_id, type, value_resource_id, is_public) \
             VALUES ({record}, {subject}, 'resource:item', {hidden}, 1)"
        ))
        .await;
    let link = "subject resource:item - - 1".to_string();
    // The author rewrites the part of the note they read, and another text.
    world
        .edit("author", |item| {
            let subjects = item["dcterms:subject"].as_array_mut().unwrap();
            subjects[1]["@annotation"]["dcterms:source"][0]["@value"] = json!("said");
            subjects[3]["@value"] = json!("changed");
        })
        .await;
    assert!(
        world
            .line("mixed")
            .await
            .unwrap()
            .ends_with("said:1,kept:0")
    );

    let (status, answer) = world.put_back("author", "dcterms:subject").await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(world.line("mixed").await, kept);
    assert!(world.line("plain").await.is_some());
    assert!(world.stored().await.contains(&link));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_put_back_keeps_a_note_the_change_did_not_touch() {
    let world = World::new().await;
    world
        .edit("author", |item| {
            item["dcterms:subject"][3]["@value"] = json!("changed");
        })
        .await;
    let (entry, change) = world.newest("author", "dcterms:subject").await;
    // Then the note of another value changes.
    world
        .edit("author", |item| {
            item["dcterms:subject"][0]["@annotation"]["dcterms:source"][1]["@value"] =
                json!("later");
        })
        .await;
    let change = json!({ "field": "values", "property_id": change["property_id"] });
    let (status, answer) = world.put_back_change("author", entry, &change).await;
    assert_eq!(status, 200, "{answer}");
    assert!(world.line("own").await.unwrap().ends_with("mine:0,later:1"));
    assert!(world.line("plain").await.is_some());
    assert!(world.line("changed").await.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_put_back_of_an_older_entry_restores_a_note_private() {
    let world = World::new().await;
    let kept = world.line("own").await;
    world
        .edit("author", |item| {
            item["dcterms:subject"][0]["@value"] = json!("edited");
        })
        .await;
    world.as_older("romeka_item_history", "changes").await;
    world.put_back("author", "dcterms:subject").await;
    assert_eq!(world.line("own").await, kept, "the note was never gone");

    world.remove("author", "dcterms:subject").await;
    world.as_older("romeka_item_history", "changes").await;
    let (status, answer) = world.put_back("author", "dcterms:subject").await;
    assert_eq!(status, 200, "{answer}");
    let line = world.line("mixed").await.unwrap();
    assert!(line.contains(" 1 note - 0 - - - "), "{line}");
    assert!(line.ends_with("seen:1,kept:0"), "{line}");
    assert_eq!(world.listed().await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_put_back_asks_for_the_right_to_edit_and_a_change_its_maker_reads() {
    let world = World::new().await;
    world.remove("admin", "dcterms:subject").await;
    let (entry, change) = world.newest("admin", "dcterms:subject").await;
    let ask = json!({ "field": "values", "property_id": change["property_id"] });
    let (record, writer, chief) = (world.record, world.writer, world.chief);

    let own = |owner: i64| format!("UPDATE resource SET owner_id = {owner} WHERE id = {record}");
    world.run(&own(chief)).await;
    assert_eq!(world.put_back_change("author", entry, &ask).await.0, 403);
    let hide =
        |public: i64| format!("UPDATE resource SET is_public = {public} WHERE id = {record}");
    world.run(&hide(0)).await;
    assert_eq!(world.put_back_change("author", entry, &ask).await.0, 404);
    world.run(&hide(1)).await;
    world.run(&own(writer)).await;

    let date = json!({ "field": "values", "property_id": world.property("date").await });
    assert_eq!(world.put_back_change("author", entry, &date).await.0, 404);
    assert_eq!(world.put_back_change("author", 999_999, &ask).await.0, 404);
    let odd = json!({ "field": "odd" });
    assert_eq!(world.put_back_change("author", entry, &odd).await.0, 422);
    assert_eq!(world.line("own").await, None, "nothing was written");
    assert_eq!(world.put_back_change("author", entry, &ask).await.0, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_other_fields_go_back_through_the_item_write() {
    let world = World::new().await;
    let class = class(&world.site, "dctype:Text").await;
    let set = item_set(&world.site, "Letters").await;
    let path = format!("/api/items/{}", world.record);
    let change = json!({
        "o:is_public": false,
        "o:resource_class": { "o:id": class },
        "o:item_set": [{ "o:id": set }],
    });
    let (status, answer) = world.send("author", "PATCH", &path, Some(change)).await;
    assert_eq!(status, 200, "{answer}");
    let before = world.stored().await;
    let entry = world.history("author").await[0]["id"].as_u64().unwrap();
    for field in ["visibility", "class", "item_sets"] {
        let (status, answer) = world
            .put_back_change("author", entry, &json!({ "field": field }))
            .await;
        assert_eq!(status, 200, "{field}: {answer}");
    }
    let shown = shown(&world.site, world.record as u64).await;
    assert!(shown.public);
    assert_eq!(shown.class, None);
    assert!(shown.sets.is_empty());
    assert_eq!(world.stored().await, before);
}
