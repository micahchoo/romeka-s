//! People work on while an undo runs. What they change stays, whenever they change it.
//!
//! The undo removes the files first, then the items, the sets, the types and the fields. A
//! [`Person`] works at the last moment there is: the undo has judged the record and is about to
//! delete it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod import_site;

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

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
    /// The first item and its files, in the order the undo removes them.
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
        // Times are whole seconds.
        tokio::time::sleep(Duration::from_millis(1100)).await;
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
        assert!(person.worked.load(Ordering::SeqCst), "{at:?} was never due");
        match end {
            UndoEnd::Undone(report) | UndoEnd::PartlyUndone(report) => report,
            other => panic!("{other:?}"),
        }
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

/// What a person does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Work {
    EditItem,
    AddFile,
    PutItemInOwnSet,
    LinkTo(&'static str, u64),
    EditFile(u64),
    NoteOnFile(u64),
    JoinSet,
    UseType,
    UseField,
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
            Self::JoinSet => {
                let sets = json!({ "o:item_set": [{ "o:id": world.set }] });
                send(site, "PATCH", &by_hand, sets).await;
            }
            Self::UseType => {
                let kind = json!({ "o:resource_template": { "o:id": world.template } });
                send(site, "PATCH", &by_hand, kind).await;
            }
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
async fn an_item_changed_before_its_first_file_goes_keeps_its_files() {
    for work in [Work::EditItem, Work::AddFile, Work::PutItemInOwnSet] {
        let world = World::new().await;
        let report = world.undo(file(&world, 0), work, Force::Nothing).await;
        let case = format!("{work:?}");
        assert_item_stays(&world, &report, &case).await;
        assert_eq!(world.files_left().await, world.files, "{case}");
        let media = 2 + usize::from(work == Work::AddFile);
        assert_eq!(world.site.media().await.len(), media, "{case}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_changed_between_its_files_keeps_the_rest() {
    for work in [Work::EditItem, Work::AddFile, Work::PutItemInOwnSet] {
        let world = World::new().await;
        let report = world.undo(file(&world, 1), work, Force::Nothing).await;
        let case = format!("{work:?}");
        assert_item_stays(&world, &report, &case).await;
        assert_eq!(world.files_left().await, world.files[1..], "{case}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_item_changed_at_its_own_turn_stays() {
    for kind in 0..4 {
        let world = World::new().await;
        let work = match kind {
            0 => Work::EditItem,
            1 => Work::AddFile,
            2 => Work::PutItemInOwnSet,
            _ => Work::LinkTo("resource:item", world.item),
        };
        let report = world.undo(item(&world), work, Force::Nothing).await;
        let case = format!("{work:?}");
        assert_item_stays(&world, &report, &case).await;
        let media = usize::from(work == Work::AddFile);
        assert_eq!(world.site.media().await.len(), media, "{case}");
        if let Work::LinkTo(..) = work {
            let by_hand = format!("/api/items/{}", world.by_hand);
            let shown = world.site.send("GET", &by_hand, None).await.json();
            let link = &shown["dcterms:relation"][0]["value_resource_id"];
            assert_eq!(*link, world.item, "{shown}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_somebody_worked_on_stays_with_its_item() {
    for kind in 0..3 {
        let world = World::new().await;
        let last = world.files[1];
        let work = match kind {
            0 => Work::EditFile(last),
            1 => Work::NoteOnFile(last),
            _ => Work::LinkTo("resource:media", last),
        };
        let report = world.undo(file(&world, 1), work, Force::Nothing).await;
        let case = format!("{work:?}");
        assert_item_stays(&world, &report, &case).await;
        assert_eq!(kept(&report, "media"), [last], "{case}");
        assert_eq!(world.files_left().await, [last], "{case}");
        let notes: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM romeka_media_annotation")
            .fetch_one(&world.site.pool)
            .await
            .unwrap();
        assert_eq!(notes, i64::from(kind == 1), "{case}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_preview_keeps_the_item_of_a_file_that_was_worked_on() {
    let world = World::new().await;
    Work::EditFile(world.files[0]).on(&world).await;
    Work::NoteOnFile(world.files[1]).on(&world).await;

    let path = format!("/api/romeka/imports/{}/undo/preview", world.import);
    let preview = world.site.send("GET", &path, None).await.json();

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

#[tokio::test(flavor = "multi_thread")]
async fn a_set_a_type_and_a_field_somebody_starts_to_use_stay() {
    let world = World::new().await;
    let by_hand = format!("/api/items/{}", world.by_hand);
    let set = ImportTarget::ItemSet(omeka_db::ids::ItemSetId(world.set));
    let report = world.undo(set, Work::JoinSet, Force::Nothing).await;
    assert_eq!(kept(&report, "itemSet"), [world.set]);
    let shown = world.site.send("GET", &by_hand, None).await.json();
    assert_eq!(shown["o:item_set"][0]["o:id"], world.set, "{shown}");

    let world = World::new().await;
    let kind = ImportTarget::ResourceTemplate(omeka_db::ids::TemplateId(world.template));
    let report = world.undo(kind, Work::UseType, Force::Nothing).await;
    assert_eq!(kept(&report, "resourceTemplate"), [world.template]);
    let shown = world.site.send("GET", &by_hand, None).await.json();
    assert_eq!(shown["o:resource_template"]["o:id"], world.template);

    let world = World::new().await;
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
