//! The links between records through the trash and back (`/api/romeka/bulk`): after an undo every
//! link whose two ends are there is there, as it was, and the run says why any other is not. The
//! links are written straight to the store, so a test can give them each a shape of its own.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod bulk_site;
mod import_site;

use std::collections::BTreeSet;

use bulk_site::*;
use omeka_db::ids::{BulkId, ItemId, MediaId};
use omeka_db::repos::{BulkRepo, FulltextRepo, Untrashed};
use omeka_db::rows::{BulkPhase, HistorySource, HistoryStamp, ImportResource};
use serde_json::{Value, json};

const RELATION: i64 = 13;

/// A value on `on` that names `to`, as `kind`. Answers its id.
async fn link_as(site: &Site, on: u64, to: u64, kind: &str) -> i64 {
    sqlx::query(
        "INSERT INTO value (resource_id, property_id, value_resource_id, type, is_public)
         VALUES (?, ?, ?, ?, 1)",
    )
    .bind(on as i64)
    .bind(RELATION)
    .bind(to as i64)
    .bind(kind)
    .execute(&site.pool)
    .await
    .unwrap()
    .last_insert_rowid()
}

async fn link(site: &Site, on: u64, to: u64) -> i64 {
    link_as(site, on, to, "resource:item").await
}

/// An annotation on `value` with a text of its own. Answers its resource id.
async fn annotate(site: &Site, value: i64) -> u64 {
    let note = sqlx::query(
        "INSERT INTO resource (is_public, created, resource_type)
         VALUES (1, '2026-01-01 00:00:00', 'Omeka\\Entity\\ValueAnnotation')",
    )
    .execute(&site.pool)
    .await
    .unwrap()
    .last_insert_rowid();
    for sql in [
        "INSERT INTO value_annotation (id) VALUES (?1)",
        "UPDATE value SET value_annotation_id = ?1 WHERE id = ?2",
        "INSERT INTO value (resource_id, property_id, type, value, is_public)
         SELECT ?1, 1, 'literal', 'a remark', 1 WHERE ?2 > 0",
    ] {
        sqlx::query(sql)
            .bind(note)
            .bind(value)
            .execute(&site.pool)
            .await
            .unwrap();
    }
    note as u64
}

async fn media(site: &Site, item: u64, name: &str) -> u64 {
    let body = json!({
        "o:ingester": "html", "html": "<p>note</p>", "o:item": { "o:id": item },
        "dcterms:title": title(name),
    });
    let (status, media) = admin(site, "POST", "/api/media", Some(body)).await;
    assert_eq!(status, 200, "{media}");
    media["o:id"].as_u64().unwrap()
}

/// Every value, annotation, record and search row, each as one line of text.
async fn stored(site: &Site) -> Vec<String> {
    let mut lines = Vec::new();
    for sql in [
        "SELECT 'value ' || json_array(id, resource_id, property_id, value_resource_id,
             value_annotation_id, type, lang, value, uri, is_public) FROM value ORDER BY id",
        "SELECT 'annotation ' || id FROM value_annotation ORDER BY id",
        "SELECT 'record ' || json_array(id, title, modified, is_public) FROM resource ORDER BY id",
        "SELECT 'search ' || json_array(id, resource, title, text) FROM fulltext_search
         ORDER BY id",
    ] {
        let rows: Vec<String> = sqlx::query_scalar(sql).fetch_all(&site.pool).await.unwrap();
        lines.extend(rows);
    }
    lines
}

async fn index(site: &Site, items: &[u64], media: &[u64], sets: &[u64]) {
    let index = FulltextRepo::new(&site.pool);
    for id in media {
        let target = ImportResource::Media(MediaId(*id));
        index.index(target).await.unwrap();
    }
    for id in items {
        let target = ImportResource::Item(ItemId(*id));
        index.index(target).await.unwrap();
    }
    for id in sets {
        let target = ImportResource::ItemSet((*id).into());
        index.index(target).await.unwrap();
    }
}

async fn has(site: &Site, value: i64) -> bool {
    let found: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM value WHERE id = ?")
        .bind(value)
        .fetch_one(&site.pool)
        .await
        .unwrap();
    found == 1
}

/// A finished delete of `ids`, which are items, or records of the kind `of` names.
async fn trashed(site: &Site, ids: &[u64], of: Option<&str>) -> u64 {
    let mut change = json!({ "kind": "delete" });
    if let Some(of) = of {
        change["of"] = json!(of);
    }
    let previewed = preview(site, json!({ "id": ids }), change).await;
    let id = previewed["id"].as_u64().unwrap();
    let done = run(site, id).await;
    assert_eq!(done["status"], "done", "{done}");
    assert_eq!(done["counts"]["done"], ids.len(), "{done}");
    id
}

/// What the run says of each record: `(record, reason)`.
fn notes(run: &Value) -> Vec<(u64, String)> {
    run["failures"]
        .as_array()
        .unwrap()
        .iter()
        .map(|note| {
            assert!(note["message"].is_string(), "{note}");
            let reason = note["reason"].as_str().unwrap().to_string();
            (note["item"].as_u64().unwrap(), reason)
        })
        .collect()
}

async fn shown_run(site: &Site, run: u64) -> Value {
    let (status, run) = admin(site, "GET", &format!("/api/romeka/bulk/{run}"), None).await;
    assert_eq!(status, 200, "{run}");
    run
}

async fn run_status(site: &Site, id: u64) -> String {
    run(site, id).await["status"].as_str().unwrap().to_string()
}

async fn patch(site: &Site, item: u64, body: Value) {
    let (status, answer) = admin(site, "PATCH", &format!("/api/items/{item}"), Some(body)).await;
    assert_eq!(status, 200, "{answer}");
}

async fn history(site: &Site, item: u64) -> Vec<Value> {
    let path = format!("/api/romeka/items/{item}/history");
    let (status, answer) = admin(site, "GET", &path, None).await;
    assert_eq!(status, 200, "{answer}");
    answer["entries"].as_array().unwrap().clone()
}

/// How many links the relation field shows before and after an entry of an item's history.
fn relations(entry: &Value) -> (usize, usize) {
    let changes = entry["changes"].as_array().unwrap();
    let of = |side: &Value| side.as_array().map_or(0, Vec::len);
    changes
        .iter()
        .find(|change| change["field"] == "values" && change["label"] == "Relation")
        .map_or((0, 0), |change| {
            (of(&change["before"]), of(&change["after"]))
        })
}

#[tokio::test(flavor = "multi_thread")]
async fn every_link_among_the_items_of_a_run_comes_back_as_it_was() {
    let site = site().await;
    let set = item_set(&site, "Letters").await;
    let mut items = Vec::new();
    for name in ["Anna", "Bruno", "Clara", "Dora", "Emil", "Frida", "Gustav"] {
        items.push(item(&site, name, &[set]).await);
    }
    let &[a, b, c, d, e, f, g] = &items[..] else {
        unreachable!()
    };
    let outside = item(&site, "Outside", &[]).await;
    let scans = [
        media(&site, a, "Front").await,
        media(&site, g, "Back").await,
    ];

    // A chain each way, a ring, an item that names itself and its own media.
    for (on, to) in [(a, b), (b, c), (g, f), (f, e), (c, d), (d, c), (e, e)] {
        link(&site, on, to).await;
    }
    link_as(&site, a, scans[0], "resource:media").await;
    // Media at either end, a set, a record that stays, and one that stays and links in.
    link_as(&site, b, scans[1], "resource:media").await;
    link_as(&site, g, scans[0], "resource:media").await;
    link(&site, scans[0], g).await;
    link(&site, scans[1], a).await;
    link_as(&site, c, set, "resource:itemset").await;
    link(&site, set, a).await;
    link(&site, d, outside).await;
    link(&site, outside, d).await;
    // Term lists built from a set store a link under the list's name.
    link_as(&site, a, g, "customvocab:1").await;
    link_as(&site, g, a, "customvocab:1").await;
    // Links that carry an annotation, and annotations that link, older to newer and back.
    for (on, to) in [(b, f), (f, b), (outside, b)] {
        let value = link(&site, on, to).await;
        let note = annotate(&site, value).await;
        link(&site, note, to).await;
        link(&site, note, c).await;
    }
    // Two links in one field keep their order, and a private one stays private.
    let hidden = link(&site, a, c).await;
    sqlx::query("UPDATE value SET is_public = 0, lang = 'de' WHERE id = ?")
        .bind(hidden)
        .execute(&site.pool)
        .await
        .unwrap();
    index(&site, &items, &scans, &[set]).await;
    index(&site, &[outside], &[], &[]).await;

    let before = stored(&site).await;
    let run = trashed(&site, &items, None).await;
    assert_ne!(stored(&site).await, before);
    let undone = undo(&site, run, false).await;
    assert_eq!(undone["status"], "undone", "{undone}");
    assert_eq!(stored(&site).await, before);
    assert_eq!(notes(&undone), [], "{undone}");

    // The newest entry of each item says that it came back with all its links.
    for (item, links) in [(a, 4), (b, 3), (c, 2), (d, 2), (e, 1), (f, 2), (g, 3)] {
        let entries = history(&site, item).await;
        assert_eq!(entries[0]["source"]["kind"], "bulk_undo", "{entries:?}");
        assert_eq!(relations(&entries[0]), (0, links), "{item}: {}", entries[0]);
    }
    assert_eq!(relations(&history(&site, outside).await[0]), (0, 2));
}

#[tokio::test(flavor = "multi_thread")]
async fn links_among_media_and_among_sets_come_back() {
    let site = site().await;
    let (a, b) = (
        item(&site, "Anna", &[]).await,
        item(&site, "Bruno", &[]).await,
    );
    let scans = [
        media(&site, a, "Front").await,
        media(&site, a, "Back").await,
        media(&site, b, "Envelope").await,
    ];
    let sets = [
        item_set(&site, "Letters").await,
        item_set(&site, "Photographs").await,
        item_set(&site, "Maps").await,
    ];
    for of in [scans, sets] {
        for (on, to) in [(0, 1), (1, 2), (2, 0), (2, 1)] {
            link_as(&site, of[on], of[to], "resource").await;
        }
        link_as(&site, a, of[0], "resource").await;
        link_as(&site, of[2], a, "resource").await;
    }
    index(&site, &[a, b], &scans, &sets).await;
    let before = stored(&site).await;
    for (of, ids) in [("media", scans), ("item_sets", sets)] {
        let run = trashed(&site, &ids, Some(of)).await;
        let undone = undo(&site, run, false).await;
        assert_eq!(undone["status"], "undone", "{undone}");
        assert_eq!(stored(&site).await, before, "{of}");
        assert_eq!(notes(&undone), [], "{of}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_runs_undone_in_either_order_leave_no_link_out() {
    let site = site().await;
    let linked = item(&site, "Anna", &[]).await;
    let links = item(&site, "Index card", &[]).await;
    let value = link(&site, links, linked).await;
    let note = annotate(&site, value).await;
    link(&site, note, linked).await;
    index(&site, &[linked, links], &[], &[]).await;
    let before = stored(&site).await;

    for first in [linked, links] {
        for undone_first in [0, 1] {
            let second = if first == linked { links } else { linked };
            let runs = [
                trashed(&site, &[first], None).await,
                trashed(&site, &[second], None).await,
            ];
            let case = format!("{first} went first, run {undone_first} is undone first");
            let one = undo(&site, runs[undone_first], false).await;
            let back = [first, second][undone_first];
            // The record that comes back first says that a link waits when its snapshot has it.
            let holds = undone_first == 0;
            let waits = vec![(back, "linksAway".to_string())];
            assert_eq!(notes(&one), if holds { waits } else { vec![] }, "{case}");
            assert!(!has(&site, value).await, "{case}");

            let two = undo(&site, runs[1 - undone_first], false).await;
            assert_eq!(stored(&site).await, before, "{case}");
            assert_eq!(notes(&two), [], "{case}");
            assert_eq!(notes(&shown_run(&site, runs[undone_first]).await), []);
            let entries = history(&site, links).await;
            assert_eq!(relations(&entries[0]).1, 1, "{case}: {}", entries[0]);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_record_that_stays_in_the_trash_gets_its_links_when_a_later_undo_brings_it_back() {
    let site = site().await;
    let mut items = Vec::new();
    for name in ["Anna", "Bruno", "Clara"] {
        items.push(item(&site, name, &[]).await);
    }
    let [a, b, c] = items[..] else { unreachable!() };
    for (on, to) in [(a, b), (b, a), (b, c), (c, b), (a, c)] {
        link(&site, on, to).await;
    }
    index(&site, &items, &[], &[]).await;
    let before = stored(&site).await;
    let b_title: i64 = sqlx::query_scalar("SELECT MIN(id) FROM value WHERE resource_id = ?")
        .bind(b as i64)
        .fetch_one(&site.pool)
        .await
        .unwrap();
    let run = trashed(&site, &items, None).await;
    // Another record holds an id that the middle one needs.
    let other = item(&site, "Dora", &[]).await;
    sqlx::query("UPDATE value SET id = ? WHERE resource_id = ?")
        .bind(b_title)
        .bind(other as i64)
        .execute(&site.pool)
        .await
        .unwrap();
    let kept = undo(&site, run, false).await;
    assert_eq!(kept["status"], "partly_undone", "{kept}");
    // The links from the third one are in the snapshot of the one that is still in the trash.
    let away = (a, "linksAway".to_string());
    assert_eq!(notes(&kept), [away, (b, "idTaken".to_string())], "{kept}");
    let (status, _) = admin(&site, "DELETE", &format!("/api/items/{other}"), None).await;
    assert_eq!(status, 200);
    let undone = undo(&site, run, false).await;
    assert_eq!(undone["status"], "undone", "{undone}");
    assert_eq!(stored(&site).await, before);
    assert_eq!(notes(&undone), []);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_record_its_asker_may_not_put_back_gets_its_links_when_another_person_undoes() {
    let site = site().await;
    let author = Person::new(&site, "author").await;
    let mut items = Vec::new();
    for name in ["Anna", "Bruno"] {
        let body = json!({ "dcterms:title": title(name) });
        let (status, item) = author.send("POST", "/api/items", Some(body)).await;
        assert_eq!(status, 200, "{item}");
        items.push(item["o:id"].as_u64().unwrap());
    }
    let [a, b] = items[..] else { unreachable!() };
    link(&site, a, b).await;
    link(&site, b, a).await;
    index(&site, &items, &[], &[]).await;
    // The second one belongs to the administrator, who deletes both.
    sqlx::query("UPDATE resource SET owner_id = 1 WHERE id = ?")
        .bind(b as i64)
        .execute(&site.pool)
        .await
        .unwrap();
    let before = stored(&site).await;
    let run = trashed(&site, &items, None).await;
    sqlx::query("UPDATE romeka_bulk SET owner_id = (SELECT id FROM user WHERE role = 'author')")
        .execute(&site.pool)
        .await
        .unwrap();
    let path = format!("/api/romeka/bulk/{run}/undo");
    let (status, answer) = author.send("POST", &path, Some(json!({}))).await;
    assert_eq!(status, 200, "{answer}");
    let partly = settled(&site, run).await;
    assert_eq!(partly["status"], "partly_undone", "{partly}");
    assert_eq!(
        notes(&partly),
        [(a, "linksAway".to_string()), (b, "undoDenied".to_string())]
    );
    let undone = undo(&site, run, false).await;
    assert_eq!(undone["status"], "undone", "{undone}");
    assert_eq!(notes(&undone), []);
    assert_eq!(stored(&site).await, before);
}

/// Each postcard links to the next one and to the one before it.
async fn chained(site: &Site) -> Vec<u64> {
    let items = postcards(site, &[]).await;
    let mut tx = site.pool.begin().await.unwrap();
    for pair in items.windows(2) {
        for (on, to) in [(pair[0], pair[1]), (pair[1], pair[0])] {
            sqlx::query(
                "INSERT INTO value (resource_id, property_id, value_resource_id, type, is_public)
                 VALUES (?, ?, ?, 'resource:item', 1)",
            )
            .bind(on as i64)
            .bind(RELATION)
            .bind(to as i64)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
    }
    tx.commit().await.unwrap();
    index(site, &items, &[], &[]).await;
    items
}

#[tokio::test(flavor = "multi_thread")]
async fn an_undo_that_is_stopped_and_goes_on_brings_back_every_link() {
    let site = site().await;
    let items = chained(&site).await;
    let before = stored(&site).await;
    let run = trashed(&site, &items, None).await;
    let path = format!("/api/romeka/bulk/{run}");
    let start = admin(&site, "POST", &format!("{path}/undo"), Some(json!({}))).await;
    assert_eq!(start.0, 200, "{start:?}");
    let (status, _) = admin(&site, "POST", &format!("{path}/stop"), None).await;
    assert_eq!(status, 202);
    let stopped = settled(&site, run).await;
    assert_eq!(stopped["status"], "partly_undone", "{stopped}");
    assert!(stopped["counts"]["done"].as_u64().unwrap() > 0);
    let undone = undo(&site, run, false).await;
    assert_eq!(undone["status"], "undone", "{undone}");
    assert_eq!(stored(&site).await, before);
    assert_eq!(notes(&undone), []);
}

/// Put `records` back as the undo of `run` would, and end there, as a job does that is killed.
async fn killed_undo(site: &Site, run: u64, records: &[u64]) {
    let bulk = BulkRepo::new(&site.pool);
    assert!(bulk.start(BulkId(run), BulkPhase::Undo).await.unwrap());
    let stamp = HistoryStamp {
        user: None,
        source: HistorySource::BulkUndo(BulkId(run)),
    };
    for record in records {
        let back = bulk
            .untrash_target(BulkId(run), ItemId(*record), &BTreeSet::new(), &stamp)
            .await
            .unwrap();
        assert!(matches!(back, Untrashed::Restored { .. }), "{back:?}");
    }
    sqlx::query("UPDATE romeka_bulk SET status = 'partly_undone' WHERE id = ?")
        .bind(run as i64)
        .execute(&site.pool)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_undo_killed_at_any_record_goes_on_and_brings_back_every_link() {
    let site = site().await;
    let mut items = Vec::new();
    for name in ["Anna", "Bruno", "Clara", "Dora"] {
        items.push(item(&site, name, &[]).await);
    }
    for on in &items {
        for to in &items {
            link(&site, *on, *to).await;
        }
    }
    // The search rows are the job's work, which these undos do not reach.
    let records = async || {
        let mut lines = stored(&site).await;
        lines.retain(|line| !line.starts_with("search"));
        lines
    };
    let before = records().await;
    // In any order, and with all records back but not yet their links.
    let [a, b, c, d] = items[..] else {
        unreachable!()
    };
    for back in [
        &[a][..],
        &[d],
        &[b, c],
        &[a, b, c],
        &[a, b, c, d],
        &[c, a, d, b],
        &[d, c, b, a],
    ] {
        let run = trashed(&site, &items, None).await;
        killed_undo(&site, run, back).await;
        let undone = undo(&site, run, false).await;
        assert_eq!(undone["status"], "undone", "{undone}");
        assert_eq!(records().await, before, "{back:?} came back first");
        assert_eq!(notes(&undone), [], "{back:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_of_a_record_edited_before_the_other_came_back_stays_out_and_says_so() {
    let site = site().await;
    let anna = item(&site, "Anna", &[]).await;
    let card = item(&site, "Index card", &[]).await;
    let note = item(&site, "Note", &[]).await;
    let first = link(&site, card, anna).await;
    let second = link(&site, note, anna).await;
    let cards = trashed(&site, &[card, note], None).await;
    let annas = trashed(&site, &[anna], None).await;
    let waits = undo(&site, cards, false).await;
    let away = |item: u64| (item, "linksAway".to_string());
    assert_eq!(notes(&waits), [away(card), away(note)]);
    next_second().await;
    patch(
        &site,
        card,
        json!({ "dcterms:title": title("Index card, revised") }),
    )
    .await;

    let undone = undo(&site, annas, false).await;
    assert_eq!(undone["status"], "undone", "{undone}");
    assert!(!has(&site, first).await, "the edit decided the values");
    assert!(has(&site, second).await);
    assert_eq!(
        notes(&shown_run(&site, cards).await),
        [(card, "linksEdited".to_string())]
    );
    let (_, doc) = admin(&site, "GET", &format!("/api/items/{card}"), None).await;
    assert_eq!(doc["dcterms:title"][0]["@value"], "Index card, revised");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_on_an_annotation_goes_by_the_edits_of_the_annotated_record() {
    let site = site().await;
    let anna = item(&site, "Anna", &[]).await;
    let (card, slip) = (
        item(&site, "Index card", &[]).await,
        item(&site, "Slip", &[]).await,
    );
    let mut links = Vec::new();
    for on in [card, slip] {
        let title: i64 = sqlx::query_scalar("SELECT id FROM value WHERE resource_id = ?")
            .bind(on as i64)
            .fetch_one(&site.pool)
            .await
            .unwrap();
        let note = annotate(&site, title).await;
        links.push(link(&site, note, anna).await);
    }
    let run = trashed(&site, &[anna], None).await;

    next_second().await;
    patch(
        &site,
        card,
        json!({ "dcterms:title": title("Index card, revised") }),
    )
    .await;
    let undone = undo(&site, run, false).await;
    assert_eq!(notes(&undone), [(anna, "linksLeft".to_string())]);
    assert!(!has(&site, links[0]).await);
    assert!(has(&site, links[1]).await);
    // The history of an item covers its annotations.
    let entries = history(&site, slip).await;
    let sources = entries.iter().map(|entry| entry["source"]["kind"].as_str());
    let sources: Vec<_> = sources.flatten().collect();
    assert_eq!(sources, ["bulk_undo", "bulk", "edit"], "{entries:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_in_a_field_that_was_deleted_stays_out_and_says_so() {
    let site = site().await;
    let anna = item(&site, "Anna", &[]).await;
    let card = item(&site, "Index card", &[]).await;
    let kept = link(&site, card, anna).await;
    for (on, to) in [(card, anna), (anna, card)] {
        let value = link(&site, on, to).await;
        sqlx::query("UPDATE value SET property_id = (SELECT MAX(id) FROM property) WHERE id = ?")
            .bind(value)
            .execute(&site.pool)
            .await
            .unwrap();
    }
    let run = trashed(&site, &[anna, card], None).await;
    sqlx::query("DELETE FROM property WHERE id = (SELECT MAX(id) FROM property)")
        .execute(&site.pool)
        .await
        .unwrap();
    let undone = undo(&site, run, false).await;
    assert_eq!(undone["status"], "undone", "{undone}");
    assert!(has(&site, kept).await);
    let gone = "linksFieldGone".to_string();
    assert_eq!(
        notes(&undone),
        [(anna, gone)],
        "each lost link is told once"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_to_a_record_deleted_for_good_stays_out_and_says_so() {
    let site = site().await;
    let anna = item(&site, "Anna", &[]).await;
    let card = item(&site, "Index card", &[]).await;
    link(&site, card, anna).await;
    let run = trashed(&site, &[card], None).await;
    let (status, _) = admin(&site, "DELETE", &format!("/api/items/{anna}"), None).await;
    assert_eq!(status, 200);
    let undone = undo(&site, run, false).await;
    assert_eq!(undone["status"], "undone", "{undone}");
    assert_eq!(notes(&undone), [(card, "linksAway".to_string())]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_record_that_very_many_link_to_gets_all_of_them_back() {
    let site = site().await;
    let anna = item(&site, "Anna", &[]).await;
    let mut cards = Vec::new();
    for n in 0..90 {
        let card = item(&site, &format!("Card {n}"), &[]).await;
        link(&site, card, anna).await;
        cards.push(card);
    }
    index(&site, &cards, &[], &[]).await;
    let before = stored(&site).await;
    let run = trashed(&site, &[anna], None).await;
    let undone = undo(&site, run, false).await;
    assert_eq!(undone["status"], "undone", "{undone}");
    assert_eq!(stored(&site).await, before);
    assert_eq!(notes(&undone), []);
    assert_eq!(relations(&history(&site, cards[89]).await[0]), (0, 1));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_undone_delete_undone_again_puts_back_links_that_are_still_out() {
    let site = site().await;
    let anna = item(&site, "Anna", &[]).await;
    let card = item(&site, "Index card", &[]).await;
    link(&site, card, anna).await;
    link(&site, anna, card).await;
    index(&site, &[anna, card], &[], &[]).await;
    let before = stored(&site).await;
    let run = trashed(&site, &[anna, card], None).await;
    assert_eq!(undo(&site, run, false).await["status"], "undone");
    for sql in [
        "DELETE FROM value WHERE value_resource_id IS NOT NULL",
        "UPDATE romeka_bulk_target SET error = NULL",
    ] {
        sqlx::query(sql).execute(&site.pool).await.unwrap();
    }
    let again = undo(&site, run, false).await;
    assert_eq!(again["status"], "undone", "{again}");
    assert_eq!(stored(&site).await, before);

    // A link that a person took out since does not come back, and nothing is said of it.
    next_second().await;
    patch(&site, card, json!({ "dcterms:relation": [] })).await;
    let edited = stored(&site).await;
    let again = undo(&site, run, false).await;
    assert_eq!(stored(&site).await, edited);
    assert_eq!(notes(&again), []);

    // An undone edit has nothing that waits.
    let change = json!({ "kind": "edit", "isPublic": false });
    let edit = preview(&site, json!({ "id": [card] }), change).await["id"].clone();
    let edit = edit.as_u64().unwrap();
    assert_eq!(run_status(&site, edit).await, "done");
    assert_eq!(undo(&site, edit, false).await["status"], "undone");
    let path = format!("/api/romeka/bulk/{edit}/undo");
    let (status, refused) = admin(&site, "POST", &path, Some(json!({}))).await;
    assert_eq!((status, &refused["code"]), (409, &json!("cannotUndo")));
}
