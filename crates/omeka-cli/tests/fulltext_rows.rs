//! The index rows of items with files after a bulk edit, a restore from the trash and an import.
//! An import and a bulk edit write the index inside their own transaction
//! (`omeka-db/src/repos/import_index.rs`), the API after it (`omeka-api/src/write/fulltext.rs`),
//! so a later save of the same record must leave the row as it is.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::bulk_site;
use crate::import_site;

use bulk_site::*;
use import_site::{col, rule, sheet_plan};
use omeka_db::repos::FulltextRepo;
use omeka_db::rows::{FulltextSearchRow, ImportStatus};
use serde_json::{Value, json};

async fn index(site: &Site) -> Vec<FulltextSearchRow> {
    FulltextRepo::new(&site.pool).list().await.unwrap()
}

/// The text of an item's index row.
fn text_of(index: &[FulltextSearchRow], item: u64) -> &str {
    index
        .iter()
        .find(|row| row.resource == "items" && row.id.0 == item)
        .and_then(|row| row.text.as_deref())
        .expect("an index row")
}

/// A public item titled `Box` with two html files.
async fn boxed(site: &Site) -> u64 {
    let file = |name: &str, body: &str| {
        json!({
            "o:ingester": "html", "html": format!("<p>{body}</p>"), "dcterms:title": title(name),
        })
    };
    let (status, item) = admin(
        site,
        "POST",
        "/api/items",
        Some(json!({
            "dcterms:title": title("Box"), "o:is_public": true,
            "o:media": [file("Front", "one"), file("Back", "two")],
        })),
    )
    .await;
    assert_eq!(status, 200, "{item}");
    item["o:id"].as_u64().unwrap()
}

const TEXT: &str = "Box\nFront\none\nBack\ntwo";

/// Save the item through the API with nothing changed.
async fn save(site: &Site, item: u64) {
    let (status, saved) = admin(
        site,
        "PATCH",
        &format!("/api/items/{item}"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, 200, "{saved}");
}

async fn changed(site: &Site, item: u64, change: Value) -> u64 {
    let previewed = preview(site, json!({ "id": [item] }), change).await;
    let id = previewed["id"].as_u64().unwrap();
    let ran = run(site, id).await;
    assert_eq!(ran["status"], "done", "{ran}");
    assert_eq!(ran["counts"]["done"], 1, "{ran}");
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bulk_edit_and_its_undo_index_the_item_with_its_files() {
    let site = site().await;
    let item = boxed(&site).await;
    let before = index(&site).await;
    assert_eq!(text_of(&before, item), TEXT);

    let id = changed(&site, item, json!({ "kind": "edit", "isPublic": false })).await;

    let edited = index(&site).await;
    let mut expected = before.clone();
    for row in &mut expected {
        row.is_public &= row.resource != "items";
    }
    assert_eq!(edited, expected, "only the item's visibility moved");
    save(&site, item).await;
    assert_eq!(index(&site).await, edited, "a save after the bulk edit");

    assert_eq!(undo(&site, id, true).await["status"], "undone");
    assert_eq!(index(&site).await, before, "the undo");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restore_from_the_trash_indexes_the_item_and_its_files_as_before() {
    let site = site().await;
    let item = boxed(&site).await;
    let before = index(&site).await;
    assert_eq!(text_of(&before, item), TEXT);

    let id = changed(&site, item, json!({ "kind": "delete" })).await;
    assert_eq!(index(&site).await, [], "nothing of the item is left");

    assert_eq!(undo(&site, id, false).await["status"], "undone");
    assert_eq!(index(&site).await, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_save_after_an_import_leaves_the_index_as_the_import_wrote_it() {
    let site = site().await;
    let tiff = import_site::tiff();
    for name in ["s001", "s002"] {
        site.write_object(&format!("scans/{name}.tif"), &tiff);
    }
    site.write("objects.csv", b"Id,Title\nO1,Diary\n");
    site.write(
        "images.csv",
        b"Object,File,Page\nO1,s002.tif,2\nO1,s001.tif,1\n",
    );
    let import = site
        .draft(|plan| {
            plan["grouping"]["pattern"] = json!(null);
            plan["sheets"] = json!([
                sheet_plan("objects", &["Id", "Title"]),
                sheet_plan("images", &["Object", "File", "Page"])
            ]);
            plan["sheets"][0]["itemKey"] = json!({ "index": 0, "header": "Id" });
            plan["sheets"][1]["rowKind"] = json!("media");
            plan["sheets"][1]["join"] = json!({
                "on": "fileName", "column": { "index": 1, "header": "File" },
                "normalize": { "caseFold": false, "leadingZeros": false, "separators": false }
            });
            plan["sheets"][1]["itemKey"] = json!({ "index": 0, "header": "Object" });
            plan["slots"]["item"]["dcterms:title"] =
                rule(json!([col("objects", 1, "Title")]), "first");
            plan["slots"]["media"]["mediaOrder"] = rule(json!([col("images", 2, "Page")]), "first");
            plan["slots"]["media"]["dcterms:title"] =
                rule(json!([col("images", 1, "File")]), "first");
        })
        .await;
    assert_eq!(site.run(import).await.status, ImportStatus::Done);
    let item = site.item("Diary").await.id().0;
    let imported = index(&site).await;
    assert_eq!(text_of(&imported, item), "O1\nDiary\ns001.tif\ns002.tif");

    save(&site, item).await;

    assert_eq!(index(&site).await, imported);
}

/// The plan of two lists: `objects.csv` names the items, `images.csv` the files of each, their
/// order and a note.
fn albums(plan: &mut Value) {
    plan["grouping"]["pattern"] = json!(null);
    plan["sheets"] = json!([
        sheet_plan("objects", &["Id", "Title"]),
        sheet_plan("images", &["Object", "File", "Page", "Note"])
    ]);
    plan["sheets"][0]["itemKey"] = json!({ "index": 0, "header": "Id" });
    plan["sheets"][1]["rowKind"] = json!("media");
    plan["sheets"][1]["join"] = json!({
        "on": "fileName", "column": { "index": 1, "header": "File" },
        "normalize": { "caseFold": false, "leadingZeros": false, "separators": false }
    });
    plan["sheets"][1]["itemKey"] = json!({ "index": 0, "header": "Object" });
    let first = |sheet, index, header| rule(json!([col(sheet, index, header)]), "first");
    plan["slots"]["item"]["dcterms:identifier"] = first("objects", 0, "Id");
    plan["slots"]["item"]["dcterms:title"] = first("objects", 1, "Title");
    plan["slots"]["media"]["mediaOrder"] = first("images", 2, "Page");
    plan["slots"]["media"]["dcterms:identifier"] = first("images", 1, "File");
    plan["slots"]["media"]["dcterms:description"] = first("images", 3, "Note");
}

fn revised(plan: &mut Value) {
    albums(plan);
    plan["action"]["action"] = json!("revise");
    plan["action"]["unmatched"] = json!("create");
    for kind in ["item", "media"] {
        plan["action"]["match"][kind]["scope"] = json!("all");
    }
}

/// `objects.csv` with two albums, and `images.csv` with `files` of (album, file, note).
fn lists(site: &Site, files: &[(&str, String, &str)]) {
    site.write("objects.csv", b"Id,Title\nO1,Diary\nO2,Map\n");
    let mut images = "Object,File,Page,Note\n".to_string();
    for (at, (album, file, note)) in files.iter().enumerate() {
        images.push_str(&format!("{album},{file},{},{note}\n", at + 1));
    }
    site.write("images.csv", images.as_bytes());
}

/// Every index row an item gets from now on, one row in `seen` for each write.
async fn watch_item_rows(site: &Site) {
    for sql in [
        "CREATE TABLE seen (id INTEGER)",
        "CREATE TRIGGER seen_insert AFTER INSERT ON fulltext_search WHEN new.resource = 'items'
         BEGIN INSERT INTO seen VALUES (new.id); END",
        "CREATE TRIGGER seen_update AFTER UPDATE ON fulltext_search WHEN new.resource = 'items'
         BEGIN INSERT INTO seen VALUES (new.id); END",
    ] {
        sqlx::query(sql).execute(&site.pool).await.unwrap();
    }
}

async fn item_rows_written(site: &Site) -> i64 {
    let count = sqlx::query_scalar("SELECT COUNT(*) FROM seen")
        .fetch_one(&site.pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM seen")
        .execute(&site.pool)
        .await
        .unwrap();
    count
}

/// The item's row holds the text of every file, and is written under the lock that keeps other
/// people from saving. A row for each file made 1,000 files hold it for 13 seconds.
#[tokio::test(flavor = "multi_thread")]
async fn an_import_writes_an_items_index_row_as_often_for_many_files_as_for_few() {
    let site = site().await;
    let tiff = import_site::tiff();
    let files = |count: usize, note| -> Vec<(&str, String, &str)> {
        (0..count)
            .map(|n| ("O1", format!("s{n:03}.tif"), note))
            .collect()
    };
    for (_, name, _) in files(14, "") {
        site.write_object(&format!("scans/{name}"), &tiff);
    }
    lists(&site, &files(12, "first"));
    watch_item_rows(&site).await;

    let created = site.draft(albums).await;
    assert_eq!(site.run(created).await.status, ImportStatus::Done);
    // Two for each of the two items: with its own values, and after its files.
    let written = item_rows_written(&site).await;
    assert!(written <= 4, "a new item: {written} rows written");

    lists(&site, &files(14, "second"));
    let changed = site.draft(revised).await;
    assert_eq!(site.run(changed).await.status, ImportStatus::Done);
    let written = item_rows_written(&site).await;
    assert!(written <= 4, "a matched item: {written} rows written");

    let imported = index(&site).await;
    let diary = site.item("Diary").await.id().0;
    let text = text_of(&imported, diary);
    assert_eq!(text.matches("second").count(), 14, "{text}");
    assert!(!text.contains("first"), "{text}");
    save(&site, diary).await;
    assert_eq!(index(&site).await, imported);
}

/// A matched file stays in the item it is in, also when the list names another item. The row to
/// write is that of the item it is in.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_listed_under_another_item_indexes_the_item_that_holds_it() {
    let site = site().await;
    let tiff = import_site::tiff();
    for name in ["a.tif", "b.tif"] {
        site.write_object(&format!("scans/{name}"), &tiff);
    }
    lists(
        &site,
        &[("O1", "a.tif".into(), "one"), ("O2", "b.tif".into(), "two")],
    );
    let created = site.draft(albums).await;
    assert_eq!(site.run(created).await.status, ImportStatus::Done);
    let (diary, map) = (
        site.item("Diary").await.id().0,
        site.item("Map").await.id().0,
    );

    // Both files are listed under the map, whose own unit is the last.
    lists(
        &site,
        &[
            ("O2", "a.tif".into(), "three"),
            ("O2", "b.tif".into(), "four"),
        ],
    );
    let changed = site.draft(revised).await;
    assert_eq!(site.run(changed).await.status, ImportStatus::Done);

    let imported = index(&site).await;
    assert!(text_of(&imported, diary).contains("three"), "{imported:?}");
    assert!(text_of(&imported, map).contains("four"), "{imported:?}");
    save(&site, diary).await;
    save(&site, map).await;
    assert_eq!(index(&site).await, imported);
}

/// A list of files alone, for items that are no record of the import: each file is a unit.
#[tokio::test(flavor = "multi_thread")]
async fn files_added_without_their_item_are_in_its_index_row() {
    let site = site().await;
    let tiff = import_site::tiff();
    for name in ["a.tif", "b.tif", "c.tif"] {
        site.write_object(&format!("scans/{name}"), &tiff);
    }
    lists(&site, &[("O1", "a.tif".into(), "one")]);
    let created = site.draft(albums).await;
    assert_eq!(site.run(created).await.status, ImportStatus::Done);
    let diary = site.item("Diary").await.id().0;

    lists(
        &site,
        &[
            ("O1", "a.tif".into(), "three"),
            ("O1", "b.tif".into(), "four"),
            ("O1", "c.tif".into(), "five"),
        ],
    );
    let added = site
        .draft(|plan| {
            revised(plan);
            plan["sheets"].as_array_mut().unwrap().remove(0);
            let slots = plan["slots"]["item"].as_object_mut().unwrap();
            slots.remove("dcterms:identifier");
            slots.remove("dcterms:title");
        })
        .await;
    assert_eq!(site.run(added).await.status, ImportStatus::Done);

    let imported = index(&site).await;
    let text = text_of(&imported, diary);
    for note in ["three", "four", "five"] {
        assert!(text.contains(note), "{note}: {text}");
    }
    assert!(!text.contains("one"), "{text}");
    save(&site, diary).await;
    assert_eq!(index(&site).await, imported);
}
