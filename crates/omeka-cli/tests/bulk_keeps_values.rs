//! Bulk changes and batch jobs follow the same value rules as the item form: a change acts on
//! the values the person it acts for reads, and every other value stays as stored, in its place.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::bulk_site;

use bulk_site::*;
use omeka_db::repos::JobRepo;
use omeka_db::rows::NewJob;
use serde_json::{Value, json};
use sqlx::Row as _;

/// One stored value: its text or link, whether it is public, and the texts of its note.
type Held = (String, bool, Vec<String>);

struct World {
    site: Site,
    author: Person,
    writer: i64,
    relation: i64,
    /// Two records of the administrator, one public.
    open: i64,
    closed: i64,
    /// The author's record.
    record: i64,
}

impl World {
    /// The author's record with a link to each record of the administrator, a text between them,
    /// and a private text with a note.
    async fn new() -> Self {
        let site = site().await;
        let author = Person::new(&site, "author").await;
        let one = |sql: &'static str| sqlx::query_scalar::<_, i64>(sql).fetch_one(&site.pool);
        let writer = one("SELECT id FROM user WHERE role = 'author'")
            .await
            .unwrap();
        let relation = one("SELECT id FROM property WHERE local_name = 'relation'")
            .await
            .unwrap();
        let open = item(&site, "Open", &[]).await as i64;
        let closed = item(&site, "Closed", &[]).await as i64;
        let record = item(&site, "Record", &[]).await as i64;
        let world = Self {
            site,
            author,
            writer,
            relation,
            open,
            closed,
            record,
        };
        world
            .run(&format!(
                "UPDATE resource SET is_public = 0 WHERE id = {closed}"
            ))
            .await;
        world.own(record).await;
        world.fill(record).await;
        world
    }

    async fn run(&self, sql: &str) -> i64 {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&self.site.pool)
            .await
            .unwrap()
            .last_insert_rowid()
    }

    async fn own(&self, record: i64) {
        let writer = self.writer;
        self.run(&format!(
            "UPDATE resource SET owner_id = {writer} WHERE id = {record}"
        ))
        .await;
    }

    async fn fill(&self, record: i64) {
        self.link(record, self.open).await;
        self.text(record, "first", true, false).await;
        self.link(record, self.closed).await;
        self.text(record, "noted", false, true).await;
    }

    async fn link(&self, record: i64, to: i64) {
        let relation = self.relation;
        self.run(&format!(
            "INSERT INTO value (resource_id, property_id, type, value_resource_id, is_public) \
             VALUES ({record}, {relation}, 'resource:item', {to}, 1)"
        ))
        .await;
    }

    async fn text(&self, record: i64, text: &str, public: bool, noted: bool) {
        let relation = self.relation;
        let mut note = "NULL".to_string();
        if noted {
            let id = self
                .run(
                    "INSERT INTO resource (is_public, created, resource_type) \
                     VALUES (1, '2026-12-20 10:00:00', 'Omeka\\Entity\\ValueAnnotation')",
                )
                .await;
            self.run(&format!("INSERT INTO value_annotation (id) VALUES ({id})"))
                .await;
            self.run(&format!(
                "INSERT INTO value (resource_id, property_id, type, value, is_public) \
                 VALUES ({id}, {relation}, 'literal', 'the note', 1)"
            ))
            .await;
            note = id.to_string();
        }
        self.run(&format!(
            "INSERT INTO value (resource_id, property_id, type, value, value_annotation_id, is_public) \
             VALUES ({record}, {relation}, 'literal', '{text}', {note}, {public})"
        ))
        .await;
    }

    /// The values of the relation field, in order.
    async fn held(&self, record: i64) -> Vec<Held> {
        let rows = sqlx::query(
            "SELECT value, value_resource_id, is_public, value_annotation_id FROM value \
             WHERE resource_id = ? AND property_id = ? ORDER BY id",
        )
        .bind(record)
        .bind(self.relation)
        .fetch_all(&self.site.pool)
        .await
        .unwrap();
        let mut held = Vec::new();
        for row in rows {
            let link: Option<i64> = row.get("value_resource_id");
            let text = match link {
                Some(id) if id == self.open => "-> open".to_string(),
                Some(_) => "-> closed".to_string(),
                None => row.get("value"),
            };
            let note = sqlx::query_scalar("SELECT value FROM value WHERE resource_id = ?")
                .bind(row.get::<Option<i64>, _>("value_annotation_id"))
                .fetch_all(&self.site.pool)
                .await
                .unwrap();
            held.push((text, row.get("is_public"), note));
        }
        held
    }

    /// How many notes are stored, whether or not a value still names them.
    async fn notes(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM resource WHERE resource_type = 'Omeka\\Entity\\ValueAnnotation'",
        )
        .fetch_one(&self.site.pool)
        .await
        .unwrap()
    }

    /// Preview `ops` on the record.
    async fn preview(&self, who: Option<&Person>, ops: Value) -> Value {
        let body = json!({
            "query": { "id": [self.record] },
            "change": { "kind": "edit", "values": ops },
        });
        let (status, preview) = match who {
            Some(person) => person.send("POST", "/api/romeka/bulk", Some(body)).await,
            None => admin(&self.site, "POST", "/api/romeka/bulk", Some(body)).await,
        };
        assert_eq!(status, 201, "{preview}");
        preview
    }

    /// Start `action` on the run `preview` made, and wait for its end.
    async fn act(&self, who: Option<&Person>, preview: &Value, action: &str) -> Value {
        let id = preview["id"].as_u64().unwrap();
        let path = format!("/api/romeka/bulk/{id}/{action}");
        let (status, started) = match who {
            Some(person) => person.send("POST", &path, Some(json!({}))).await,
            None => admin(&self.site, "POST", &path, Some(json!({}))).await,
        };
        assert_eq!(status, 200, "{started}");
        settled(&self.site, id).await
    }

    async fn batch_update(&self, owner: Option<i64>, args: Value) {
        let job = JobRepo::new(&self.site.pool)
            .create(&NewJob {
                owner_id: owner.map(|id| omeka_db::ids::UserId(id as u64)),
                pid: None,
                status: Some("starting".to_string()),
                class: "Omeka\\Job\\BatchUpdate".to_string(),
                args: Some(args),
                log: None,
                started: None,
            })
            .await
            .unwrap();
        omeka_cli::jobs::Runner::new(&omeka_db::DbPool::from(self.site.pool.clone()))
            .run(job.id)
            .await
            .unwrap();
    }
}

fn plain(text: &str) -> Held {
    (text.to_string(), true, Vec::new())
}

/// What the lines of a preview show of one side: the text, or the number of the linked record.
fn lines(side: &Value) -> Vec<String> {
    side.as_array()
        .unwrap()
        .iter()
        .map(|line| match line["resource"].as_u64() {
            Some(id) => format!("#{id} {}", line["text"].as_str().unwrap_or("-")),
            None => line["text"].as_str().unwrap().to_string(),
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_clear_acts_on_the_values_its_maker_reads_and_its_undo_puts_them_back() {
    let world = World::new().await;
    let author = Some(&world.author);
    let before = world.held(world.record).await;

    let preview = world
        .preview(
            author,
            json!([{ "op": "clear", "property": world.relation }]),
        )
        .await;
    let line = &preview["samples"][0]["values"][0];
    let open = format!("#{} Open", world.open);
    assert_eq!(lines(&line["before"]), [open.as_str(), "first", "noted"]);
    assert_eq!(line["after"], json!([]));

    assert_eq!(
        world.act(author, &preview, "run").await["counts"]["done"],
        1
    );
    assert_eq!(world.held(world.record).await, [plain("-> closed")]);
    assert_eq!(world.notes().await, 0, "a removed value takes its note");

    assert_eq!(
        world.act(author, &preview, "undo").await["status"],
        "undone"
    );
    assert_eq!(world.held(world.record).await, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_visibility_change_acts_on_the_values_its_maker_reads() {
    let world = World::new().await;
    let author = Some(&world.author);
    let before = world.held(world.record).await;

    let ops = json!([{ "op": "visibility", "property": world.relation, "isPublic": false }]);
    let preview = world.preview(author, ops).await;
    let line = &preview["samples"][0]["values"][0];
    assert_eq!(line["before"].as_array().unwrap().len(), 3, "{line}");
    assert_eq!(line["after"].as_array().unwrap().len(), 3, "{line}");

    world.act(author, &preview, "run").await;
    let public: Vec<_> = world.held(world.record).await;
    let public: Vec<bool> = public.into_iter().map(|(_, public, _)| public).collect();
    assert_eq!(public, [false, false, true, false]);

    world.act(author, &preview, "undo").await;
    assert_eq!(world.held(world.record).await, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replace_or_an_add_lists_the_values_its_maker_reads() {
    let world = World::new().await;
    let author = Some(&world.author);
    let open = format!("#{} Open", world.open);
    let relation = world.relation;
    let ops = json!([
        { "op": "replace", "property": relation, "from": "first", "to": "second" },
        { "op": "add", "property": relation, "value": { "type": "literal", "text": "last" } },
    ]);
    let preview = world.preview(author, ops).await;
    let line = &preview["samples"][0]["values"][0];
    assert_eq!(lines(&line["before"]), [open.as_str(), "first", "noted"]);
    assert_eq!(
        lines(&line["after"]),
        [open.as_str(), "second", "noted", "last"]
    );

    world.act(author, &preview, "run").await;
    let noted = ("noted".to_string(), false, vec!["the note".to_string()]);
    assert_eq!(
        world.held(world.record).await,
        [
            plain("-> open"),
            plain("second"),
            plain("-> closed"),
            noted,
            plain("last")
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn values_added_after_a_clear_take_the_places_of_those_removed() {
    let world = World::new().await;
    let author = Some(&world.author);
    let relation = world.relation;
    let add = |text: &str| json!({ "op": "add", "property": relation, "value": { "type": "literal", "text": text } });
    let ops = json!([
        { "op": "clear", "property": relation }, add("a"), add("b"), add("c"), add("d"),
    ]);
    let preview = world.preview(author, ops).await;
    world.act(author, &preview, "run").await;
    let expected = ["a", "b", "-> closed", "c", "d"].map(plain);
    assert_eq!(world.held(world.record).await, expected);
    assert_eq!(world.notes().await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_with_nothing_its_maker_reads_in_the_field_is_unchanged() {
    let world = World::new().await;
    let author = Some(&world.author);
    let (relation, open) = (world.relation, world.open);
    world
        .run(&format!(
            "DELETE FROM value WHERE property_id = {relation} \
             AND (value_resource_id IS NULL OR value_resource_id = {open})"
        ))
        .await;
    for ops in [
        json!([{ "op": "clear", "property": relation }]),
        json!([{ "op": "visibility", "property": relation, "isPublic": false }]),
    ] {
        let preview = world.preview(author, ops).await;
        assert_eq!(preview["unchanged"], 1, "{preview}");
        assert_eq!(preview["samples"], json!([]));
        let ran = world.act(author, &preview, "run").await;
        assert_eq!(ran["counts"]["unchanged"], 1, "{ran}");
        assert_eq!(world.held(world.record).await, [plain("-> closed")]);
    }
}

/// An item type that requires the relation field.
async fn strict(world: &World) -> i64 {
    let relation = world.relation;
    let template = world
        .run("INSERT INTO resource_template (label) VALUES ('Strict')")
        .await;
    world
        .run(&format!(
            "INSERT INTO resource_template_property \
             (resource_template_id, property_id, position, is_required, is_private) \
             VALUES ({template}, {relation}, 1, 1, 0)"
        ))
        .await;
    template
}

#[tokio::test(flavor = "multi_thread")]
async fn a_required_field_counts_the_values_its_maker_reads() {
    let world = World::new().await;
    let author = Some(&world.author);
    let (relation, record) = (world.relation, world.record);
    let template = strict(&world).await;
    world
        .run(&format!(
            "UPDATE resource SET resource_template_id = {template} WHERE id = {record}"
        ))
        .await;
    let before = world.held(record).await;
    let preview = world
        .preview(author, json!([{ "op": "clear", "property": relation }]))
        .await;
    let ran = world.act(author, &preview, "run").await;
    assert_eq!(ran["failures"][0]["reason"], "removesRequired", "{ran}");
    assert_eq!(world.held(record).await, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_item_type_asks_for_the_values_its_maker_reads() {
    let world = World::new().await;
    let author = Some(&world.author);
    let template = strict(&world).await;
    let set = async |record: i64| {
        let body = json!({
            "query": { "id": [record] },
            "change": { "kind": "edit", "template": template },
        });
        let (status, preview) = world
            .author
            .send("POST", "/api/romeka/bulk", Some(body))
            .await;
        assert_eq!(status, 201, "{preview}");
        world.act(author, &preview, "run").await
    };
    let other = item(&world.site, "Other", &[]).await as i64;
    world.own(other).await;
    world.link(other, world.open).await;
    let ran = set(other).await;
    assert_eq!(ran["counts"]["done"], 1, "a link the maker reads: {ran}");
    let bare = item(&world.site, "Bare", &[]).await as i64;
    world.own(bare).await;
    world.link(bare, world.closed).await;
    let ran = set(bare).await;
    assert_eq!(ran["failures"][0]["reason"], "templateRequires", "{ran}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_maker_who_reads_everything_changes_every_value() {
    let world = World::new().await;
    let editor = Person::new(&world.site, "editor").await;
    let before = world.held(world.record).await;
    for who in [Some(&editor), None] {
        let preview = world
            .preview(who, json!([{ "op": "clear", "property": world.relation }]))
            .await;
        let line = &preview["samples"][0]["values"][0];
        assert_eq!(line["before"].as_array().unwrap().len(), 4, "{line}");
        world.act(who, &preview, "run").await;
        assert_eq!(world.held(world.record).await, []);
        assert_eq!(world.notes().await, 0);
        world.act(who, &preview, "undo").await;
        assert_eq!(world.held(world.record).await, before);
    }
}

/// A public and a private record of the administrator, each with a private text besides the
/// values of [`World::new`].
async fn office(world: &World) -> [i64; 2] {
    let (public, private) = (
        item(&world.site, "Public", &[]).await as i64,
        item(&world.site, "Private", &[]).await as i64,
    );
    for record in [public, private] {
        world.fill(record).await;
    }
    world
        .run(&format!(
            "UPDATE resource SET is_public = 0 WHERE id = {private}"
        ))
        .await;
    [public, private]
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_update_acts_on_the_values_its_owner_reads() {
    let world = World::new().await;
    let [public, private] = office(&world).await;
    let noted = ("noted".to_string(), false, vec!["the note".to_string()]);
    let untouched = world.held(private).await;

    let args = json!({ "resource": "items", "data": { "dcterms:relation": ["a", "b", "c"] } });
    world.batch_update(Some(world.writer), args).await;

    assert_eq!(
        world.held(world.record).await,
        ["a", "b", "-> closed", "c"].map(plain),
        "the owner's own record"
    );
    let kept = [
        plain("a"),
        plain("b"),
        plain("-> closed"),
        noted,
        plain("c"),
    ];
    assert_eq!(world.held(public).await, kept, "another person's record");
    assert_eq!(
        world.held(private).await,
        untouched,
        "a record the owner may not open"
    );
}

/// `batchUpdate` runs the adapter's update upstream, which titles and indexes each record.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_update_of_the_title_titles_and_indexes_the_record() {
    let world = World::new().await;
    let args = json!({ "resource": "items", "data": { "dcterms:title": "Renamed" } });
    world.batch_update(None, args).await;
    for sql in [
        "SELECT title FROM resource WHERE id = ?",
        "SELECT title FROM fulltext_search WHERE id = ? AND resource = 'items'",
    ] {
        let title: Option<String> = sqlx::query_scalar(sql)
            .bind(world.record)
            .fetch_one(&world.site.pool)
            .await
            .unwrap();
        assert_eq!(title.as_deref(), Some("Renamed"), "{sql}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_update_removes_only_a_text_its_owner_reads() {
    let world = World::new().await;
    let [public, _] = office(&world).await;
    let before = world.held(public).await;
    let args = json!({ "resource": "items", "data_remove": { "dcterms:relation": "noted" } });
    world.batch_update(Some(world.writer), args).await;
    assert_eq!(world.held(public).await, before);
    assert_eq!(world.held(world.record).await.len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_update_whose_owner_reads_everything_changes_every_value_and_leaves_no_note() {
    for owner in [Some("editor"), Some("admin"), None] {
        let world = World::new().await;
        let [public, private] = office(&world).await;
        let id = match owner {
            Some("editor") => {
                Person::new(&world.site, "editor").await;
                let id = sqlx::query_scalar("SELECT id FROM user WHERE role = 'editor'");
                Some(id.fetch_one(&world.site.pool).await.unwrap())
            }
            Some(_) => Some(1),
            None => None,
        };
        let args = json!({ "resource": "items", "data": { "dcterms:relation": "a" } });
        world.batch_update(id, args).await;
        for record in [world.record, public, private] {
            assert_eq!(world.held(record).await, [plain("a")], "{owner:?}");
        }
        assert_eq!(world.notes().await, 0, "{owner:?}");
    }
}
