//! The index rows of items with files after a bulk edit, a restore from the trash and an import.
//! An import and a bulk edit write the index inside their own transaction
//! (`omeka-db/src/repos/import_index.rs`), the API after it (`omeka-api/src/write/fulltext.rs`),
//! so a later save of the same record must leave the row as it is.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod bulk_site;
mod import_site;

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
