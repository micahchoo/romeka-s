//! Every writer of the search index gives one record the same row, and the row of a
//! public record holds what a visitor may see. The writers are an API save, an import and its undo, a bulk edit and its undo,
//! a restore from the trash, a merge of spellings and the job `IndexFulltextSearch`; all of them
//! go through `omeka-db/src/repos/import_index.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::bulk_site;
use crate::import_site;

use std::time::Duration;

use bulk_site::*;
use import_site::{col, rule, sheet_plan};
use omeka_db::ids::JobId;
use omeka_db::repos::{FulltextRepo, JobRepo};
use omeka_db::rows::{FulltextSearchRow, ImportStatus};
use serde_json::{Value, json};

async fn index(site: &Site) -> Vec<FulltextSearchRow> {
    FulltextRepo::new(&site.pool).list().await.unwrap()
}

fn row_of<'a>(index: &'a [FulltextSearchRow], resource: &str, id: u64) -> &'a FulltextSearchRow {
    index
        .iter()
        .find(|row| row.resource == resource && row.id.0 == id)
        .expect("an index row")
}

/// Run the index job as the settings page starts it.
async fn rebuild(site: &Site) {
    let (status, answer) = admin(
        site,
        "PATCH",
        "/api/settings",
        Some(json!({ "index_fulltext_search": true })),
    )
    .await;
    assert_eq!(status, 200, "{answer}");
    let job = JobId(answer["index_fulltext_search_job"].as_u64().unwrap());
    for _ in 0..3000 {
        let status = JobRepo::new(&site.pool).status(job).await.unwrap().unwrap();
        if status == "completed" {
            return;
        }
        assert_ne!(status, "error");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the index job did not end");
}

/// The index as `writer` left it is the index the job writes.
async fn assert_job_agrees(site: &Site, writer: &str) {
    let written = index(site).await;
    rebuild(site).await;
    assert_eq!(index(site).await, written, "{writer}");
}

async fn made(site: &Site, path: &str, body: Value) -> Value {
    let (status, made) = admin(site, "POST", path, Some(body)).await;
    assert_eq!(status, 200, "{path}: {made}");
    made
}

fn id(document: &Value) -> u64 {
    document["o:id"].as_u64().unwrap()
}

struct World {
    linker: u64,
    file: u64,
    set: u64,
    page: u64,
}

/// A public item whose public values link to a private item, a public file of another private
/// item, a public item and a public item titled by a private value. It has a public file and a
/// private one. A public set links to the private item, and a page has a text.
async fn world(site: &Site) -> World {
    let property = async |term: &str| {
        let (_, found) = admin(site, "GET", &format!("/api/properties?term={term}"), None).await;
        id(&found[0])
    };
    let relation = property("dcterms:relation").await;
    let subject = property("dcterms:subject").await;
    let text = |property: u64, text: &str| json!({ "type": "literal", "property_id": property, "@value": text });
    let private = |mut value: Value| {
        value["is_public"] = json!(false);
        value
    };
    let link = |target: u64| json!({ "type": "resource", "property_id": relation, "value_resource_id": target });
    let file = |name: &str, body: &str, is_public: bool| {
        json!({
            "o:ingester": "html", "html": format!("<p>{body}</p>"), "o:is_public": is_public,
            "dcterms:title": title(name),
        })
    };

    let harbour = id(&made(
        site,
        "/api/sites",
        json!({ "o:title": "Harbour", "o:slug": "harbour", "o:theme": "default" }),
    )
    .await);
    // The welcome page a new site comes with has no row until it is saved or the job runs.
    rebuild(site).await;

    let secret = id(&made(
        site,
        "/api/items",
        json!({ "dcterms:title": title("Hiddenlink"), "o:is_public": false }),
    )
    .await);
    let parent = made(
        site,
        "/api/items",
        json!({
            "dcterms:title": title("Hiddenparent"), "o:is_public": false,
            "o:media": [file("Hiddenfile", "within", true)],
        }),
    )
    .await;
    let open = item(site, "Shownlink", &[]).await;
    let half = id(&made(
        site,
        "/api/items",
        json!({
            "dcterms:title": [private(text(1, "Hiddenname")), text(1, "Shownname")],
            "o:is_public": true,
        }),
    )
    .await);
    let mut noted = text(subject, "Harbour");
    noted["@annotation"] = json!({
        "dcterms:description": [text(property("dcterms:description").await, "Aside")],
        "dcterms:relation": [link(secret)],
    });
    let linker = made(
        site,
        "/api/items",
        json!({
            "dcterms:title": [private(text(1, "Hiddentitle")), text(1, "Linker")],
            "dcterms:subject": [noted, private(text(subject, "Hiddenvalue"))],
            "dcterms:relation": [
                link(secret), link(id(&parent["o:media"][0])), link(open), link(half),
            ],
            "o:is_public": true,
            "o:media": [file("Front", "one", true), file("Hiddenback", "two", false)],
        }),
    )
    .await;
    let set = id(&made(
        site,
        "/api/item_sets",
        json!({
            "dcterms:title": title("Shelf"), "dcterms:relation": [link(secret), link(open)],
            "o:is_public": true,
        }),
    )
    .await);
    let page = id(&made(
        site,
        "/api/site_pages",
        json!({
            "o:site": { "o:id": harbour }, "o:title": "Notes", "o:slug": "notes",
            "o:block": [{ "o:layout": "html", "o:data": { "html": "<p>Tideline</p>" } }],
        }),
    )
    .await);
    World {
        file: id(&linker["o:media"][0]),
        linker: id(&linker),
        set,
        page,
    }
}

/// The items `who` finds by one word.
async fn found(who: &Person, word: &str) -> Vec<u64> {
    let (status, items) = who
        .send("GET", &format!("/api/items?fulltext_search={word}"), None)
        .await;
    assert_eq!(status, 200, "{items}");
    items.as_array().unwrap().iter().map(id).collect()
}

/// The words of the linking item's row, without the empty lines a hidden link leaves.
fn words(row: &FulltextSearchRow) -> Vec<&str> {
    let text = row.text.as_deref().unwrap();
    text.lines().filter(|line| !line.is_empty()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_search_finds_a_record_by_the_words_a_visitor_may_read() {
    let site = site().await;
    let world = world(&site).await;
    let visitor = Person {
        addr: site.addr,
        cookie: String::new(),
    };
    let author = Person::new(&site, "author").await;

    for writer in ["an API save", "a bulk edit", "the job"] {
        match writer {
            "a bulk edit" => {
                edit(&site, world.linker).await;
            }
            "the job" => rebuild(&site).await,
            _ => {}
        }
        for who in [&visitor, &author] {
            for word in [
                "Hiddenlink",
                "Hiddenparent",
                "Hiddenfile",
                "Hiddenname",
                "Hiddentitle",
                "Hiddenvalue",
                "Hiddenback",
            ] {
                assert_eq!(found(who, word).await, [0; 0], "{writer}: {word}");
            }
            for word in ["Linker", "Shownlink", "Shownname", "Aside", "one"] {
                assert!(
                    found(who, word).await.contains(&world.linker),
                    "{writer}: {word}"
                );
            }
        }
        let index = index(&site).await;
        let row = row_of(&index, "items", world.linker);
        assert_eq!(row.title.as_deref(), Some("Linker"), "{writer}");
        assert_eq!(
            words(row),
            [
                "Linker",
                "Harbour",
                "Aside",
                "Shownlink",
                "Shownname",
                "Front",
                "one"
            ],
            "{writer}"
        );
        assert_eq!(
            words(row_of(&index, "media", world.file)),
            ["Front", "one"],
            "{writer}"
        );
        assert_eq!(
            words(row_of(&index, "item_sets", world.set)),
            ["Shelf", "Shownlink"],
            "{writer}"
        );
        assert_eq!(
            words(row_of(&index, "site_pages", world.page)),
            ["Tideline"],
            "{writer}"
        );
    }
}

/// A bulk edit that changes nothing the index holds.
async fn edit(site: &Site, item: u64) -> u64 {
    let class = class(site, "dctype:Text").await;
    let change = json!({ "kind": "edit", "class": class });
    let previewed = preview(site, json!({ "id": [item] }), change).await;
    let id = previewed["id"].as_u64().unwrap();
    let ran = run(site, id).await;
    assert_eq!(ran["counts"]["done"], 1, "{ran}");
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn every_writer_gives_a_record_the_row_the_job_gives_it() {
    let site = site().await;
    let world = world(&site).await;
    let created = index(&site).await;
    assert_job_agrees(&site, "a create").await;

    for path in [
        format!("/api/items/{}", world.linker),
        format!("/api/media/{}", world.file),
        format!("/api/item_sets/{}", world.set),
    ] {
        let (status, saved) = admin(&site, "PATCH", &path, Some(json!({}))).await;
        assert_eq!(status, 200, "{saved}");
    }
    assert_eq!(index(&site).await, created, "a save");

    let bulk = edit(&site, world.linker).await;
    assert_eq!(index(&site).await, created, "a bulk edit");
    assert_eq!(undo(&site, bulk, true).await["status"], "undone");
    assert_eq!(index(&site).await, created, "the undo of a bulk edit");

    let trash = preview(
        &site,
        json!({ "id": [world.linker] }),
        json!({ "kind": "delete" }),
    )
    .await["id"]
        .as_u64()
        .unwrap();
    assert_eq!(run(&site, trash).await["status"], "done");
    assert_ne!(index(&site).await, created, "the trash");
    assert_eq!(undo(&site, trash, false).await["status"], "undone");
    assert_eq!(index(&site).await, created, "a restore from the trash");

    made(
        &site,
        "/api/tags/merge",
        json!({ "from": ["Harbour"], "to": "Port" }),
    )
    .await;
    let merged = index(&site).await;
    assert!(words(row_of(&merged, "items", world.linker)).contains(&"Port"));
    assert_job_agrees(&site, "a merge of spellings").await;
}

/// Letters that link to each other, with titles only their owner may read.
fn letters(plan: &mut Value) {
    plan["sheets"] = json!([sheet_plan("letters", &["Id", "Title", "Name", "Related"])]);
    plan["sheets"][0]["columns"][1]["options"]["private"] = json!(true);
    plan["sheets"][0]["columns"][3]["options"]["type"] = json!({ "resource": "identifier" });
    let first = |index, header| rule(json!([col("letters", index, header)]), "first");
    plan["slots"]["item"]["dcterms:identifier"] = first(0, "Id");
    plan["slots"]["item"]["dcterms:title"] = rule(
        json!([col("letters", 1, "Title"), col("letters", 2, "Name")]),
        "all",
    );
    plan["slots"]["item"]["dcterms:relation"] = first(3, "Related");
    plan["defaults"]["visibility"] = json!("public");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_import_and_its_undo_write_the_rows_the_job_writes() {
    let site = site().await;
    site.write(
        "letters.csv",
        b"Id,Title,Name,Related\nL1,Hiddenone,Shownone,\nL2,Hiddentwo,Showntwo,L1\n",
    );
    let import = site.draft(letters).await;
    assert_eq!(site.run(import).await.status, ImportStatus::Done);
    let imported = index(&site).await;
    assert_eq!(imported.len(), 2);
    for (row, title) in imported.iter().zip(["Shownone", "Showntwo"]) {
        assert_eq!(row.title.as_deref(), Some(title));
        assert!(!row.text.as_deref().unwrap().contains("Hidden"), "{row:?}");
    }
    assert_eq!(words(&imported[1]), ["L2", "Showntwo", "Shownone"]);
    assert_job_agrees(&site, "an import").await;

    // The first letter goes private, and a second import changes the letter that links to it.
    let first = imported[0].id.0;
    let (status, _) = admin(
        &site,
        "PATCH",
        &format!("/api/items/{first}"),
        Some(json!({ "o:is_public": false })),
    )
    .await;
    assert_eq!(status, 200);
    site.write(
        "letters.csv",
        b"Id,Title,Name,Related\nL2,Hiddentwo,Renamed,L1\n",
    );
    let revise = site
        .draft(|plan| {
            letters(plan);
            plan["slots"]["item"]
                .as_object_mut()
                .unwrap()
                .remove("dcterms:relation");
            plan["action"]["action"] = json!("revise");
            plan["action"]["match"]["item"]["scope"] = json!("all");
        })
        .await;
    assert_eq!(site.run(revise).await.status, ImportStatus::Done);
    assert_eq!(words(&index(&site).await[1]), ["L2", "Renamed"]);
    assert_job_agrees(&site, "a second import").await;

    let undo = format!("/api/romeka/imports/{revise}/undo");
    let started = site.send("POST", &undo, None).await;
    assert_eq!(started.status, 200, "{}", started.body);
    let mut status = ImportStatus::Undoing;
    for _ in 0..3000 {
        status = site.row(revise).await.status;
        if status != ImportStatus::Undoing {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(status, ImportStatus::Undone);
    assert_eq!(words(&index(&site).await[1]), ["L2", "Showntwo"]);
    assert_job_agrees(&site, "the undo of an import").await;
}
