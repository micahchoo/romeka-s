//! People work on while an undo runs. What they change stays, whenever they change it.
//!
//! The undo removes each item with its files, then the sets, the types and the fields. A
//! [`Person`] works at the last moment there is: the undo has judged the record and is about to
//! delete it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::import_site;

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use import_site::{Site, jpeg, rule, site};
use omeka_api::import::undo::{
    ApiRemoval, Force, Removal, Removed, UNDO_JOB, UndoEnd, UndoReport, undo_import,
};
use omeka_db::ids::ImportId;
use omeka_db::repos::{ImportRepo, JobRepo, Seen, StartOutcome};
use omeka_db::rows::{ImportStatus, ImportTarget, NewJob};
use serde_json::{Value, json};

/// Two items with two files each, in a set, with a type and a field of the import's own; and an
/// item somebody made by hand.
struct World {
    site: Site,
    import: u64,
    /// The first item and its files, in the order the import made them.
    item: u64,
    files: [u64; 2],
    set: u64,
    template: u64,
    field: u64,
    by_hand: u64,
}

impl World {
    async fn new() -> Self {
        let site = site().await;
        for name in ["AF_001", "AF_002"] {
            for side in ["back", "front"] {
                site.write_object(&format!("Things/{name}_{side}.jpg"), &jpeg());
            }
        }
        let import = site
            .draft(|plan| {
                plan["grouping"]["pattern"] =
                    json!(r"^(?<set>[^/]+)/(?<identifier>AF_\d{3})_(?<part>[a-z]+)\.jpg$");
                let same =
                    |value: &str| rule(json!([{ "from": "constant", "value": value }]), "first");
                let slots = &mut plan["slots"]["item"];
                slots["dcterms:title"] =
                    rule(json!([{ "from": "group", "name": "identifier" }]), "first");
                slots["sets"] = rule(json!([{ "from": "group", "name": "set" }]), "first");
                slots["template"] = same("Artifact");
                slots["local:shelfMark"] = same("A12");
                plan["newTypes"] =
                    json!([{ "label": "Artifact", "from": "mapping", "class": null }]);
                plan["newTerms"] = json!([{ "label": "Shelf mark" }]);
            })
            .await;
        assert_eq!(site.run(import).await.status, ImportStatus::Done);
        let mut made = (None, None, None, None);
        for row in site.ledger(import).await {
            match row.target {
                ImportTarget::Item(id) => made.0 = made.0.min(Some(id.0)).or(Some(id.0)),
                ImportTarget::ItemSet(id) => made.1 = Some(id.0),
                ImportTarget::ResourceTemplate(id) => made.2 = Some(id.0),
                ImportTarget::Property(id) => made.3 = Some(id.0),
                ImportTarget::Media(_) => {}
            }
        }
        let item = made.0.unwrap();
        let mut files: Vec<u64> = site
            .media()
            .await
            .iter()
            .filter(|media| media.item_id.0 == item)
            .map(|media| media.id().0)
            .collect();
        files.sort_unstable();
        let title = json!({ "dcterms:title": [
            { "type": "literal", "property_id": "auto", "@value": "By hand" }
        ] });
        let by_hand = send(&site, "POST", "/api/items", title).await["o:id"]
            .as_u64()
            .unwrap();
        site.a_second_later().await;
        Self {
            item,
            files: files.try_into().unwrap(),
            set: made.1.unwrap(),
            template: made.2.unwrap(),
            field: made.3.unwrap(),
            by_hand,
            import,
            site,
        }
    }

    /// Another world that starts as this one, for the next case.
    async fn copy(&self) -> Self {
        Self {
            site: self.site.copy().await,
            ..*self
        }
    }

    /// Undo the import while `work` is done just before the undo deletes `at`.
    async fn undo(&self, at: ImportTarget, work: Work, force: Force) -> UndoReport {
        let imports = ImportRepo::new(&self.site.pool);
        let import = ImportId(self.import);
        assert_eq!(
            imports.start_undo(import).await.unwrap(),
            StartOutcome::Started
        );
        let jobs = JobRepo::new(&self.site.pool);
        let job = jobs
            .create(&NewJob {
                owner_id: None,
                pid: None,
                status: Some("in_progress".to_string()),
                class: UNDO_JOB.to_string(),
                args: Some(json!({ "importId": self.import, "operator": true })),
                log: None,
                started: None,
            })
            .await
            .unwrap();
        imports.set_job(import, job.id).await.unwrap();
        let pool = omeka_db::DbPool::from(self.site.pool.clone());
        let api = omeka_api::read::Api::load_with_store(
            &pool,
            omeka_api::jsonld::BaseUrl::parse("http://localhost").unwrap(),
            omeka_api::auth::Actor::new(omeka_db::ids::UserId(0), "global_admin"),
            Some(Arc::clone(&self.site.store) as Arc<dyn omeka_media::store::Store>),
        )
        .await
        .unwrap();
        let person = Person {
            undo: ApiRemoval { api: &api },
            world: self,
            at,
            work,
            worked: AtomicBool::new(false),
        };
        let end = undo_import(&self.site.pool, &person, import, job.id, force)
            .await
            .unwrap();
        let due = person.worked.load(Ordering::SeqCst);
        assert!(due, "{at:?} was never due: {end:?}");
        match end {
            UndoEnd::Undone(report) | UndoEnd::PartlyUndone(report) => report,
            other => panic!("{other:?}"),
        }
    }

    /// The stored files that belong to a media.
    fn bytes_left(&self) -> Vec<String> {
        let mut left = self.site.stored_files();
        left.retain(|name| !name.starts_with("imports/"));
        left
    }

    /// The second item of the import.
    async fn other_item(&self) -> ImportTarget {
        let mut items = self.site.items().await;
        items.retain(|item| ![self.item, self.by_hand].contains(&item.id().0));
        ImportTarget::Item(items[0].id())
    }

    async fn preview(&self) -> Value {
        let path = format!("/api/romeka/imports/{}/undo/preview", self.import);
        self.site.send("GET", &path, None).await.json()
    }

    async fn status(&self, path: &str) -> u16 {
        self.site.send("GET", path, None).await.status
    }

    /// The files of the first item that are there, each with its bytes.
    async fn files_left(&self) -> Vec<u64> {
        let mut left = Vec::new();
        let stored = self.site.stored_files();
        for media in self.site.media().await {
            if self.files.contains(&media.id().0) {
                let name = format!("original/{}.jpg", media.storage_id.as_ref().unwrap());
                assert!(stored.contains(&name), "{name} of {stored:?}");
                left.push(media.id().0);
            }
        }
        left.sort_unstable();
        left
    }
}

async fn send(site: &Site, method: &str, path: &str, body: Value) -> Value {
    let reply = site.send(method, path, Some(body)).await;
    assert!(reply.status < 300, "{method} {path}: {}", reply.body);
    reply.json()
}

/// A block that shows the first item, or its last file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Block {
    AttachItem,
    AttachFile,
    GalleryOfItem,
    GalleryOfFile,
    HeroOfFile,
}

impl Block {
    const ALL: [Self; 5] = [
        Self::AttachItem,
        Self::AttachFile,
        Self::GalleryOfItem,
        Self::GalleryOfFile,
        Self::HeroOfFile,
    ];

    fn shows_file(self) -> bool {
        matches!(
            self,
            Self::AttachFile | Self::GalleryOfFile | Self::HeroOfFile
        )
    }

    fn json(self, item: u64, file: u64) -> Value {
        let romeka = |block: &str, settings: Value| {
            json!({ "o:layout": "html", "o:data": {}, "o:layout_data": {
                "romeka": { "block": block, "v": 2, "settings": settings }
            } })
        };
        let attach = |attachment: Value| json!({ "o:layout": "media", "o:data": {}, "o:attachment": [attachment] });
        match self {
            Self::AttachItem => attach(json!({ "o:item": { "o:id": item } })),
            Self::AttachFile => {
                attach(json!({ "o:item": { "o:id": item }, "o:media": { "o:id": file } }))
            }
            Self::GalleryOfItem => romeka("gallery", json!({ "media": [{ "item": item }] })),
            Self::GalleryOfFile => romeka(
                "gallery",
                json!({ "media": [{ "item": item, "media": file }] }),
            ),
            Self::HeroOfFile => romeka(
                "hero",
                json!({ "heading": "H", "background_source": "media", "background_media": file }),
            ),
        }
    }
}

/// A page of a new site with one block. Answers the path of the page.
async fn page_with(world: &World, block: Block) -> String {
    let site = json!({ "o:slug": "shown", "o:title": "Shown", "o:theme": "default" });
    let site = send(&world.site, "POST", "/api/sites", site).await["o:id"].clone();
    let page = json!({
        "o:site": { "o:id": site }, "o:title": "Page", "o:slug": "page",
        "o:block": [block.json(world.item, world.files[1])],
    });
    let page = send(&world.site, "POST", "/api/site_pages", page).await;
    format!("/api/site_pages/{}", page["o:id"])
}

/// What a person does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Work {
    EditItem,
    AddFile,
    PutItemInOwnSet,
    LinkTo(&'static str, u64),
    EditFile(u64),
    NoteOnFile(u64),
    ImportLater(u64),
    JoinSet,
    Show(Block),
    UseType,
    UseField,
    Nothing,
}

impl Work {
    async fn on(self, world: &World) {
        let site = &world.site;
        let item = format!("/api/items/{}", world.item);
        let by_hand = format!("/api/items/{}", world.by_hand);
        match self {
            Self::EditItem => {
                send(site, "PATCH", &item, json!({ "o:is_public": true })).await;
            }
            Self::AddFile => {
                let file = json!({
                    "o:ingester": "html", "html": "<p>by hand</p>", "o:item": { "o:id": world.item }
                });
                send(site, "POST", "/api/media", file).await;
            }
            Self::PutItemInOwnSet => {
                let set = send(site, "POST", "/api/item_sets", json!({})).await["o:id"].clone();
                let sets = json!({ "o:item_set": [{ "o:id": world.set }, { "o:id": set }] });
                send(site, "PATCH", &item, sets).await;
            }
            Self::LinkTo(kind, id) => {
                let link = json!({ "dcterms:relation": [
                    { "type": kind, "property_id": "auto", "value_resource_id": id }
                ] });
                send(site, "PATCH", &by_hand, link).await;
            }
            Self::EditFile(id) => {
                let media = format!("/api/media/{id}");
                send(site, "PATCH", &media, json!({ "o:alt_text": "by hand" })).await;
            }
            Self::NoteOnFile(id) => {
                // The route takes its own content type; the row is what the undo reads.
                sqlx::query(
                    "INSERT INTO romeka_media_annotation
                         (media_id, created, modified, motivation, selector_kind, body_json, body_text)
                     VALUES (?, '2026-01-01 00:00:00', '2026-01-01 00:00:00', 'commenting', 'whole', '{}', 'by hand')",
                )
                .bind(i64::try_from(id).unwrap())
                .execute(&site.pool)
                .await
                .unwrap();
            }
            Self::ImportLater(id) => {
                let later = site.draft(|_| {}).await;
                sqlx::query(
                    "INSERT INTO romeka_import_resource
                         (import_id, kind, target_id, record, change_kind, written)
                     VALUES (?, 'media', ?, 'f:later', 'changed', '2030-01-01 00:00:00')",
                )
                .bind(i64::try_from(later).unwrap())
                .bind(i64::try_from(id).unwrap())
                .execute(&site.pool)
                .await
                .unwrap();
            }
            Self::JoinSet => {
                let sets = json!({ "o:item_set": [{ "o:id": world.set }] });
                send(site, "PATCH", &by_hand, sets).await;
            }
            Self::Show(block) => {
                page_with(world, block).await;
            }
            Self::UseType => {
                let kind = json!({ "o:resource_template": { "o:id": world.template } });
                send(site, "PATCH", &by_hand, kind).await;
            }
            Self::Nothing => {}
            Self::UseField => {
                let mark = json!({ "local:shelfMark": [
                    { "type": "literal", "property_id": world.field, "@value": "B7" }
                ] });
                send(site, "PATCH", &by_hand, mark).await;
            }
        }
    }
}

/// The undo's deletes, with a person who does `work` just before the undo deletes `at`.
struct Person<'a> {
    undo: ApiRemoval<'a>,
    world: &'a World,
    at: ImportTarget,
    work: Work,
    worked: AtomicBool,
}

impl Removal for Person<'_> {
    fn remove<'a>(
        &'a self,
        target: ImportTarget,
        seen: Option<&'a Seen>,
    ) -> Pin<Box<dyn Future<Output = Result<Removed, String>> + Send + 'a>> {
        Box::pin(async move {
            if target == self.at && !self.worked.swap(true, Ordering::SeqCst) {
                self.work.on(self.world).await;
            }
            self.undo.remove(target, seen).await
        })
    }
}

fn kept(report: &UndoReport, kind: &str) -> Vec<u64> {
    let of_kind = report.kept.iter().filter(|kept| kept.resource.kind == kind);
    of_kind.map(|kept| kept.resource.id).collect()
}

fn item(world: &World) -> ImportTarget {
    ImportTarget::Item(omeka_db::ids::ItemId(world.item))
}

fn set(world: &World) -> ImportTarget {
    ImportTarget::ItemSet(omeka_db::ids::ItemSetId(world.set))
}

fn file(world: &World, at: usize) -> ImportTarget {
    ImportTarget::Media(omeka_db::ids::MediaId(world.files[at]))
}

/// The first item stays with its set, type and field, and the second one goes.
async fn assert_item_stays(world: &World, report: &UndoReport, case: &str) {
    assert_eq!(kept(report, "item"), [world.item], "{case}: {report:?}");
    assert_eq!(report.removed.items, 1, "{case}");
    assert_eq!(kept(report, "itemSet"), [world.set], "{case}");
    assert_eq!(kept(report, "resourceTemplate"), [world.template], "{case}");
    assert_eq!(kept(report, "property"), [world.field], "{case}");
    let shown = world
        .site
        .send("GET", &format!("/api/items/{}", world.item), None)
        .await;
    assert_eq!(shown.status, 200, "{case}");
    let shown = shown.json();
    assert_eq!(shown["o:resource_template"]["o:id"], world.template);
    assert_eq!(shown["local:shelfMark"][0]["@value"], "A12", "{case}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_changed_at_its_turn_stays_with_its_files() {
    let start = World::new().await;
    for kind in 0..4 {
        let world = start.copy().await;
        let work = match kind {
            0 => Work::EditItem,
            1 => Work::AddFile,
            2 => Work::PutItemInOwnSet,
            _ => Work::LinkTo("resource:item", world.item),
        };
        let report = world.undo(item(&world), work, Force::Nothing).await;
        let case = format!("{work:?}");
        assert_item_stays(&world, &report, &case).await;
        assert_eq!(world.files_left().await, world.files, "{case}");
        let media = 2 + usize::from(work == Work::AddFile);
        assert_eq!(world.site.media().await.len(), media, "{case}");
        if let Work::LinkTo(..) = work {
            let by_hand = format!("/api/items/{}", world.by_hand);
            let shown = world.site.send("GET", &by_hand, None).await.json();
            let link = &shown["dcterms:relation"][0]["value_resource_id"];
            assert_eq!(*link, world.item, "{shown}");
        }
    }
}

/// Each thing somebody can do with one file, for the first and the last file of the item.
fn works_on_a_file(world: &World, kind: usize) -> (u64, Work, &'static str) {
    let file = world.files[kind % 2];
    let (work, reason) = match kind / 2 {
        0 => (Work::EditFile(file), "edited"),
        1 => (Work::NoteOnFile(file), "edited"),
        2 => (Work::LinkTo("resource:media", file), "linked"),
        _ => (Work::ImportLater(file), "laterImport"),
    };
    (file, work, reason)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_somebody_works_on_at_the_turn_of_its_item_keeps_the_item_whole() {
    // Not the later import: only one import or undo works at a time.
    let start = World::new().await;
    for kind in 0..6 {
        let world = start.copy().await;
        let (_, work, _) = works_on_a_file(&world, kind);
        let report = world.undo(item(&world), work, Force::Nothing).await;
        let case = format!("{work:?}");
        assert_item_stays(&world, &report, &case).await;
        assert_eq!(kept(&report, "media"), world.files, "{case}");
        assert_eq!(world.files_left().await, world.files, "{case}");
        let notes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM romeka_media_annotation")
            .fetch_one(&world.site.pool)
            .await
            .unwrap();
        let written = matches!(work, Work::NoteOnFile(_));
        assert_eq!(notes, i64::from(written), "{case}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_somebody_worked_on_keeps_the_item_whole_as_the_preview_says() {
    let start = World::new().await;
    for kind in 0..8 {
        let world = start.copy().await;
        let (file, work, reason) = works_on_a_file(&world, kind);
        work.on(&world).await;
        let case = format!("{work:?}");
        let preview = world.preview().await;
        assert_eq!(preview["remove"]["items"], 1, "{case}: {preview}");
        assert_eq!(preview["remove"]["media"], 2, "{case}: {preview}");
        for id in world.files {
            let mut expected = vec!["itemKept"];
            if id == file {
                expected.insert(0, reason);
            }
            assert_eq!(reasons(&preview["kept"], "media", id), expected, "{case}");
        }
        assert_eq!(
            reasons(&preview["kept"], "item", world.item),
            [reason],
            "{case}"
        );

        let other = world.other_item().await;
        let report = world.undo(other, Work::Nothing, Force::Nothing).await;
        assert_item_stays(&world, &report, &case).await;
        assert_eq!(world.files_left().await, world.files, "{case}");
        assert_eq!(json!(report)["kept"], preview["kept"], "{case}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn undo_it_anyway_takes_the_item_or_the_one_file_or_all() {
    let start = World::new().await;
    // The item: it goes with all its files.
    let world = start.copy().await;
    Work::NoteOnFile(world.files[1]).on(&world).await;
    let named = Force::These([item(&world)].into());
    let report = world.undo(item(&world), Work::Nothing, named).await;
    assert_eq!(report.removed.items, 2, "{report:?}");
    assert!(world.site.media().await.is_empty());
    assert_eq!(world.bytes_left(), Vec::<String>::new());

    // The file that was worked on: nothing else keeps the item.
    let world = start.copy().await;
    Work::NoteOnFile(world.files[1]).on(&world).await;
    let named = Force::These([file(&world, 1)].into());
    let report = world.undo(item(&world), Work::Nothing, named).await;
    assert_eq!((report.removed.items, report.removed.media), (2, 4));
    let forced: Vec<_> = report.forced.iter().map(|named| named.id).collect();
    assert_eq!(forced, [world.files[1]]);

    // Another file: it goes, and the item stays with the one that was worked on.
    let world = start.copy().await;
    Work::NoteOnFile(world.files[1]).on(&world).await;
    let named = Force::These([file(&world, 0)].into());
    let report = world.undo(file(&world, 0), Work::Nothing, named).await;
    assert_item_stays(&world, &report, "another file").await;
    assert_eq!(world.files_left().await, world.files[1..]);

    let world = start.copy().await;
    Work::NoteOnFile(world.files[0]).on(&world).await;
    let report = world.undo(item(&world), Work::Nothing, Force::All).await;
    assert_eq!((report.removed.items, report.removed.media), (2, 4));
    assert_eq!(world.bytes_left(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_forced_file_does_not_hide_what_happens_to_another_file() {
    let world = World::new().await;
    Work::NoteOnFile(world.files[0]).on(&world).await;
    let named = Force::These([file(&world, 0)].into());
    let work = Work::NoteOnFile(world.files[1]);
    let report = world.undo(item(&world), work, named).await;
    assert_item_stays(&world, &report, "a note on the other file").await;
    assert_eq!(world.files_left().await, world.files[1..]);
}

#[tokio::test(flavor = "multi_thread")]
async fn in_an_item_from_before_the_import_only_the_file_that_was_worked_on_stays() {
    let start = World::new().await;
    for at in 0..2 {
        let world = start.copy().await;
        // As if the item had been there and the import had only put the files in it.
        sqlx::query("DELETE FROM romeka_import_resource WHERE kind = 'item' AND target_id = ?")
            .bind(i64::try_from(world.item).unwrap())
            .execute(&world.site.pool)
            .await
            .unwrap();
        Work::NoteOnFile(world.files[at]).on(&world).await;
        let preview = world.preview().await;
        assert_eq!(preview["remove"]["media"], 3, "{preview}");
        let report = world
            .undo(file(&world, 1 - at), Work::Nothing, Force::Nothing)
            .await;
        assert_eq!(kept(&report, "media"), [world.files[at]], "{report:?}");
        assert_eq!(world.files_left().await, [world.files[at]]);
        let item = format!("/api/items/{}", world.item);
        assert_eq!(world.status(&item).await, 200);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_somebody_moved_to_another_item_stays_there() {
    let world = World::new().await;
    let moved = world.files[1];
    let by_hand = i64::try_from(world.by_hand).unwrap();
    sqlx::query("UPDATE media SET item_id = ? WHERE id = ?")
        .bind(by_hand)
        .bind(i64::try_from(moved).unwrap())
        .execute(&world.site.pool)
        .await
        .unwrap();
    Work::EditFile(moved).on(&world).await;
    let report = world
        .undo(item(&world), Work::Nothing, Force::Nothing)
        .await;
    assert_eq!((report.removed.items, report.removed.media), (2, 3));
    assert_eq!(kept(&report, "media"), [moved]);
    assert_eq!(world.files_left().await, [moved]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_preview_keeps_the_item_of_a_file_that_was_worked_on() {
    let world = World::new().await;
    Work::EditFile(world.files[0]).on(&world).await;
    Work::NoteOnFile(world.files[1]).on(&world).await;

    let preview = world.preview().await;

    assert_eq!(preview["remove"]["items"], 1, "{preview}");
    assert_eq!(preview["remove"]["media"], 2, "{preview}");
    let kept: Vec<_> = preview["kept"]
        .as_array()
        .unwrap()
        .iter()
        .map(|kept| (kept["kind"].as_str().unwrap(), kept["id"].as_u64().unwrap()))
        .collect();
    assert_eq!(
        kept,
        [
            ("media", world.files[0]),
            ("media", world.files[1]),
            ("item", world.item),
            ("itemSet", world.set),
            ("resourceTemplate", world.template),
            ("property", world.field),
        ]
    );
}

fn reasons(kept: &Value, kind: &str, id: u64) -> Vec<String> {
    let of = |entry: &&Value| entry["kind"] == kind && entry["id"] == id;
    let entry = kept.as_array().unwrap().iter().find(of);
    let reasons = entry.map(|entry| entry["reasons"].as_array().unwrap().clone());
    let name = |reason: &Value| reason["reason"].as_str().unwrap().to_string();
    reasons.unwrap_or_default().iter().map(name).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_page_shows_stays() {
    let start = World::new().await;
    for block in Block::ALL {
        let case = format!("{block:?}");
        let world = start.copy().await;
        page_with(&world, block).await;
        let preview = world.preview().await;
        assert_eq!(preview["remove"]["items"], 1, "{case}: {preview}");
        assert_eq!(preview["remove"]["media"], 2, "{case}: {preview}");
        let item = reasons(&preview["kept"], "item", world.item);
        assert_eq!(item, ["onPage"], "{case}");
        let file = reasons(&preview["kept"], "media", world.files[1]);
        assert_eq!(
            file.contains(&"onPage".to_string()),
            block.shows_file(),
            "{case}: {file:?}"
        );

        let other = world.other_item().await;
        let report = world.undo(other, Work::Nothing, Force::Nothing).await;
        assert_item_stays(&world, &report, &case).await;
        assert_eq!(world.files_left().await, world.files, "{case}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_page_starts_to_show_while_the_undo_runs_stays() {
    let start = World::new().await;
    for block in Block::ALL {
        let case = format!("{block:?}");
        let world = start.copy().await;
        let report = world
            .undo(item(&world), Work::Show(block), Force::Nothing)
            .await;
        assert_item_stays(&world, &report, &case).await;
        assert_eq!(world.files_left().await, world.files, "{case}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_page_no_longer_shows_goes() {
    let start = World::new().await;
    for block in [Block::AttachFile, Block::GalleryOfFile] {
        let world = start.copy().await;
        let page = page_with(&world, block).await;
        let left = send(
            &world.site,
            "PUT",
            &page,
            json!({ "o:title": "Page", "o:slug": "page", "o:block": [] }),
        )
        .await;
        assert_eq!(left["o:block"], json!([]));
        let versions: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM romeka_site_page_version")
            .fetch_one(&world.site.pool)
            .await
            .unwrap();
        assert!(versions >= 2, "the page that showed it is in the history");
        let report = world.undo(set(&world), Work::Nothing, Force::Nothing).await;
        assert_eq!(report.removed.items, 2, "{block:?}: {report:?}");
        assert!(report.kept.is_empty(), "{block:?}: {report:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_forced_undo_deletes_what_a_page_shows() {
    let world = World::new().await;
    page_with(&world, Block::GalleryOfFile).await;
    let report = world.undo(set(&world), Work::Nothing, Force::All).await;
    assert_eq!(report.removed.items, 2, "{report:?}");
    assert!(world.site.media().await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_set_a_type_and_a_field_somebody_starts_to_use_stay() {
    let start = World::new().await;
    let world = start.copy().await;
    let by_hand = format!("/api/items/{}", world.by_hand);
    let report = world.undo(set(&world), Work::JoinSet, Force::Nothing).await;
    assert_eq!(kept(&report, "itemSet"), [world.set]);
    let shown = world.site.send("GET", &by_hand, None).await.json();
    assert_eq!(shown["o:item_set"][0]["o:id"], world.set, "{shown}");

    let world = start.copy().await;
    let kind = ImportTarget::ResourceTemplate(omeka_db::ids::TemplateId(world.template));
    let report = world.undo(kind, Work::UseType, Force::Nothing).await;
    assert_eq!(kept(&report, "resourceTemplate"), [world.template]);
    let shown = world.site.send("GET", &by_hand, None).await.json();
    assert_eq!(shown["o:resource_template"]["o:id"], world.template);

    let world = start.copy().await;
    let field = ImportTarget::Property(omeka_db::ids::PropertyId(world.field));
    let report = world.undo(field, Work::UseField, Force::Nothing).await;
    assert_eq!(kept(&report, "property"), [world.field]);
    let shown = world.site.send("GET", &by_hand, None).await.json();
    assert_eq!(shown["local:shelfMark"][0]["@value"], "B7", "{shown}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_forced_undo_deletes_what_was_changed_meanwhile() {
    let world = World::new().await;
    Work::EditItem.on(&world).await;
    let report = world.undo(item(&world), Work::EditItem, Force::All).await;
    assert_eq!(report.removed.items, 2, "{report:?}");
    assert_eq!(
        world.status(&format!("/api/items/{}", world.item)).await,
        404
    );
    assert!(world.site.media().await.is_empty());
}
