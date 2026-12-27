//! Bulk edit of items through `/api/romeka/bulk`, with the run and undo jobs run in process by
//! the same `Runner` that `romeka job run` uses (`briefs/items-bulk-edit-design.md`, phase 1).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::bulk_site;

use std::time::{Duration, Instant};

use bulk_site::*;
use omeka_db::repos::FulltextRepo;
use serde_json::{Value, json};

#[tokio::test(flavor = "multi_thread")]
async fn a_search_query_touches_only_the_items_it_matches() {
    let site = site().await;
    let anna = item(&site, "Letter to Anna", &[]).await;
    let bob = item(&site, "Letter to Bob", &[]).await;
    let photo = item(&site, "Harbour photograph", &[]).await;

    let previewed = preview(
        &site,
        json!({ "search": "Letter" }),
        json!({ "kind": "edit", "isPublic": false }),
    )
    .await;
    assert_eq!(previewed["total"], 2);
    assert_eq!(previewed["unchanged"], 0);
    assert_eq!(previewed["samples"].as_array().unwrap().len(), 2);

    let ran = run(&site, previewed["id"].as_u64().unwrap()).await;
    assert_eq!(ran["status"], "done", "{ran}");
    assert_eq!(ran["counts"]["done"], 2);
    assert!(!shown(&site, anna).await.public);
    assert!(!shown(&site, bob).await.public);
    assert!(
        shown(&site, photo).await.public,
        "the photograph is not a letter"
    );
}

/// The `fulltext_search` row of an item: its visibility, which a search by an anonymous reader
/// filters on.
async fn indexed_public(site: &Site, id: u64) -> bool {
    FulltextRepo::new(&site.pool)
        .list()
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.resource == "items" && row.id.0 == id)
        .expect("an index row")
        .is_public
}

#[tokio::test(flavor = "multi_thread")]
async fn the_search_index_follows_a_visibility_change_and_its_undo() {
    let site = site().await;
    let anna = item(&site, "Letter to Anna", &[]).await;
    assert!(indexed_public(&site, anna).await);
    let previewed = preview(
        &site,
        json!({ "id": [anna] }),
        json!({ "kind": "edit", "isPublic": false }),
    )
    .await;
    let id = previewed["id"].as_u64().unwrap();

    assert_eq!(run(&site, id).await["status"], "done");
    assert!(!indexed_public(&site, anna).await, "the run hid the item");

    assert_eq!(undo(&site, id, false).await["status"], "undone");
    assert!(
        indexed_public(&site, anna).await,
        "the undo showed it again"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_run_touches_the_previewed_items_even_when_one_is_added_after_the_preview() {
    let site = site().await;
    item(&site, "Letter to Anna", &[]).await;
    item(&site, "Letter to Bob", &[]).await;
    let previewed = preview(
        &site,
        json!({ "search": "Letter" }),
        json!({ "kind": "edit", "isPublic": false }),
    )
    .await;
    let later = item(&site, "Letter to Cleo", &[]).await;

    let ran = run(&site, previewed["id"].as_u64().unwrap()).await;

    assert_eq!(previewed["total"], ran["total"]);
    assert_eq!(ran["counts"]["done"], previewed["total"]);
    assert!(
        shown(&site, later).await.public,
        "Cleo came after the preview"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn undo_restores_the_class_the_visibility_and_the_sets() {
    let site = site().await;
    let (letters, archive) = (
        item_set(&site, "Letters").await,
        item_set(&site, "Archive").await,
    );
    let letter = class(&site, "bibo:Letter").await;
    let items = [
        item(&site, "Letter to Anna", &[letters]).await,
        item(&site, "Letter to Bob", &[letters]).await,
    ];
    let before = shown(&site, items[0]).await;
    let previewed = preview(
        &site,
        json!({ "id": items }),
        json!({
            "kind": "edit", "isPublic": false, "class": letter,
            "itemSets": { "add": [archive], "remove": [letters] },
        }),
    )
    .await;
    let id = previewed["id"].as_u64().unwrap();
    assert_eq!(run(&site, id).await["status"], "done");
    let changed = Shown {
        public: false,
        class: Some(letter),
        sets: [archive].into(),
    };
    for item in items {
        assert_eq!(shown(&site, item).await, changed);
    }

    let undone = undo(&site, id, false).await;

    assert_eq!(undone["status"], "undone", "{undone}");
    assert_eq!(undone["counts"]["restored"], 2);
    for item in items {
        assert_eq!(shown(&site, item).await, before);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn undo_keeps_an_item_edited_after_the_run_and_force_restores_it() {
    let site = site().await;
    let (letter, person) = (
        class(&site, "bibo:Letter").await,
        class(&site, "foaf:Person").await,
    );
    let edited = item(&site, "Letter to Anna", &[]).await;
    let other = item(&site, "Letter to Bob", &[]).await;
    let previewed = preview(
        &site,
        json!({ "id": [edited, other] }),
        json!({ "kind": "edit", "class": letter }),
    )
    .await;
    let id = previewed["id"].as_u64().unwrap();
    assert_eq!(run(&site, id).await["status"], "done");
    next_second().await;
    let (status, patched) = admin(
        &site,
        "PATCH",
        &format!("/api/items/{edited}"),
        Some(json!({ "o:resource_class": { "o:id": person } })),
    )
    .await;
    assert_eq!(status, 200, "{patched}");

    let (status, would) = admin(
        &site,
        "POST",
        &format!("/api/romeka/bulk/{id}/undo/preview"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{would}");
    assert_eq!(would["restore"], 1);
    assert_eq!(would["editedItems"], json!([edited]));

    let kept = undo(&site, id, false).await;
    assert_eq!(kept["status"], "partly_undone", "{kept}");
    assert_eq!(kept["counts"]["kept"], 1);
    assert_eq!(shown(&site, edited).await.class, Some(person));
    assert_eq!(shown(&site, other).await.class, None);

    let forced = undo(&site, id, true).await;
    assert_eq!(forced["status"], "undone", "{forced}");
    assert_eq!(shown(&site, edited).await.class, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rerun_after_a_crash_applies_each_item_once_and_undo_still_restores_it() {
    let site = site().await;
    let (letters, archive) = (
        item_set(&site, "Letters").await,
        item_set(&site, "Archive").await,
    );
    let items = postcards(&site, &[letters]).await;
    let previewed = preview(
        &site,
        json!({ "id": items }),
        json!({ "kind": "edit", "itemSets": { "add": [archive], "remove": [letters] } }),
    )
    .await;
    let id = previewed["id"].as_u64().unwrap();
    start(&site, id).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let (_, run) = admin(&site, "GET", &format!("/api/romeka/bulk/{id}"), None).await;
        if run["counts"]["done"].as_u64().unwrap() > 0 {
            break;
        }
        assert!(Instant::now() < deadline, "the run never began");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    site.jobs.kill().await;
    // The worker is gone; let its heartbeat age past the dead line.
    sqlx::query("UPDATE romeka_bulk SET heartbeat = '2000-01-01 00:00:00' WHERE id = ?")
        .bind(id as i64)
        .execute(&site.pool)
        .await
        .unwrap();
    let crashed = settled(&site, id).await;
    assert_eq!(crashed["status"], "stopped", "{crashed}");
    assert!(
        crashed["counts"]["pending"].as_u64().unwrap() > 0,
        "the crash came before the end: {crashed}"
    );

    let rerun = run(&site, id).await;

    assert_eq!(rerun["status"], "done", "{rerun}");
    assert_eq!(rerun["counts"]["done"], items.len());
    assert_eq!(members(&site).await, [(archive, items.len() as u64)].into());
    assert_eq!(undo(&site, id, false).await["status"], "undone");
    assert_eq!(
        members(&site).await,
        [(letters, items.len() as u64)].into(),
        "each before-image is the one the first write kept"
    );
}

/// How many items each item set holds.
async fn members(site: &Site) -> std::collections::BTreeMap<u64, u64> {
    let rows: Vec<(i64, i64)> =
        sqlx::query_as("SELECT item_set_id, COUNT(*) FROM item_item_set GROUP BY item_set_id")
            .fetch_all(&site.pool)
            .await
            .unwrap();
    rows.into_iter()
        .map(|(set, count)| (set as u64, count as u64))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_mid_run_leaves_a_stopped_run_that_undo_reverses() {
    let site = site().await;
    let items = postcards(&site, &[]).await;
    let previewed = preview(
        &site,
        json!({ "id": items }),
        json!({ "kind": "edit", "isPublic": false }),
    )
    .await;
    let id = previewed["id"].as_u64().unwrap();
    start(&site, id).await;
    let (status, _) = admin(&site, "POST", &format!("/api/romeka/bulk/{id}/stop"), None).await;
    assert_eq!(status, 202);

    let stopped = settled(&site, id).await;

    assert_eq!(stopped["status"], "stopped", "{stopped}");
    let done = stopped["counts"]["done"].as_u64().unwrap();
    assert!(done > 0 && done < items.len() as u64, "{stopped}");
    assert_eq!(
        done + stopped["counts"]["pending"].as_u64().unwrap(),
        items.len() as u64
    );
    assert_eq!(
        private_items(&site).await,
        done,
        "each done target is one written item"
    );

    assert_eq!(undo(&site, id, false).await["status"], "undone");
    assert_eq!(private_items(&site).await, 0);
}

async fn private_items(site: &Site) -> u64 {
    let private: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM resource JOIN item ON item.id = resource.id WHERE is_public = 0",
    )
    .fetch_one(&site.pool)
    .await
    .unwrap();
    private as u64
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reviewer_edits_all_an_author_only_ticked_items_and_a_researcher_nothing() {
    let site = site().await;
    let theirs = item(&site, "Letter to Anna", &[]).await;
    let all =
        json!({ "query": { "search": "Letter" }, "change": { "kind": "edit", "isPublic": false } });

    let reviewer = Person::new(&site, "reviewer").await;
    let (status, previewed) = reviewer
        .send("POST", "/api/romeka/bulk", Some(all.clone()))
        .await;
    assert_eq!(status, 201, "{previewed}");

    let author = Person::new(&site, "author").await;
    let (status, refused) = author.send("POST", "/api/romeka/bulk", Some(all)).await;
    assert_eq!(status, 403, "{refused}");
    let (status, own) = author
        .send(
            "POST",
            "/api/items",
            Some(json!({ "dcterms:title": title("Author's letter"), "o:is_public": true })),
        )
        .await;
    assert_eq!(status, 200, "{own}");
    let own = own["o:id"].as_u64().unwrap();
    let ticked = json!({
        "query": { "id": [own, theirs] },
        "change": { "kind": "edit", "isPublic": false },
    });
    let (status, previewed) = author
        .send("POST", "/api/romeka/bulk", Some(ticked.clone()))
        .await;
    assert_eq!(status, 201, "{previewed}");
    assert_eq!(
        previewed["denied"], 1,
        "the author may not update the admin's item"
    );
    let id = previewed["id"].as_u64().unwrap();
    let (status, _) = author
        .send("POST", &format!("/api/romeka/bulk/{id}/run"), None)
        .await;
    assert_eq!(status, 200);
    let ran = settled(&site, id).await;
    assert_eq!(ran["status"], "done", "{ran}");
    assert_eq!(
        ran["failures"],
        json!([{
            "item": theirs,
            "reason": "denied",
            "message": "The person who started this change may not edit this item.",
        }])
    );
    assert!(!shown(&site, own).await.public);
    assert!(shown(&site, theirs).await.public);

    let researcher = Person::new(&site, "researcher").await;
    let (status, refused) = researcher
        .send("POST", "/api/romeka/bulk", Some(ticked))
        .await;
    assert_eq!(status, 403, "{refused}");
    let (status, _) = researcher
        .send("POST", &format!("/api/romeka/bulk/{id}/run"), None)
        .await;
    assert_eq!(
        status, 404,
        "a run belongs to the person who previewed it, and is not shown to others"
    );
}

#[tokio::test]
async fn the_recent_list_shows_no_one_else_s_runs_to_a_signed_out_or_ordinary_caller() {
    let site = site().await;
    item(&site, "Letter to Anna", &[]).await;
    preview(
        &site,
        json!({ "search": "Letter" }),
        json!({ "kind": "edit", "isPublic": false }),
    )
    .await;
    let (status, runs) = admin(&site, "GET", "/api/romeka/bulk", None).await;
    assert_eq!((status, runs.as_array().unwrap().len()), (200, 1), "{runs}");

    let signed_out = Person {
        addr: site.addr,
        cookie: String::new(),
    };
    let (status, runs) = signed_out.send("GET", "/api/romeka/bulk", None).await;
    assert_eq!(
        (status, runs),
        (200, json!([])),
        "a signed-out caller has no runs"
    );

    let researcher = Person::new(&site, "researcher").await;
    let (status, runs) = researcher.send("GET", "/api/romeka/bulk", None).await;
    assert_eq!(
        (status, runs),
        (200, json!([])),
        "only the admin made a run"
    );
}

/// A list of classes or types selects the items of any of them, for an edit and for a delete; read
/// as nothing it would select every item.
#[tokio::test(flavor = "multi_thread")]
async fn a_selection_by_a_list_of_classes_takes_those_items_alone() {
    let site = site().await;
    let letter = class(&site, "bibo:Letter").await;
    let book = class(&site, "bibo:Book").await;
    let map = class(&site, "bibo:Map").await;
    let mut items = Vec::new();
    for (name, class) in [
        ("A letter", Some(letter)),
        ("A book", Some(book)),
        ("A map", Some(map)),
        ("A thing", None),
    ] {
        let id = item(&site, name, &[]).await;
        if let Some(class) = class {
            let (status, changed) = admin(
                &site,
                "PATCH",
                &format!("/api/items/{id}"),
                Some(json!({ "o:resource_class": { "o:id": class } })),
            )
            .await;
            assert_eq!(status, 200, "{changed}");
        }
        items.push(id);
    }

    let edit = json!({ "kind": "edit", "isPublic": false });
    let two = json!({ "resource_class_id": [letter, book] });
    let previewed = preview(&site, two, edit).await;
    assert_eq!(previewed["total"], 2, "{previewed}");
    run(&site, previewed["id"].as_u64().unwrap()).await;
    let mut public = Vec::new();
    for id in &items {
        public.push(shown(&site, *id).await.public);
    }
    assert_eq!(public, [false, false, true, true]);

    let delete = json!({ "kind": "delete" });
    let previewed = preview(&site, json!({ "resource_class_id": [map] }), delete).await;
    assert_eq!(previewed["total"], 1, "{previewed}");
    run(&site, previewed["id"].as_u64().unwrap()).await;
    let mut left = Vec::new();
    for id in &items {
        left.push(
            admin(&site, "GET", &format!("/api/items/{id}"), None)
                .await
                .0,
        );
    }
    assert_eq!(left, [200, 200, 404, 200]);
}

/// A filter the server does not know would drop out and leave every item selected.
#[tokio::test(flavor = "multi_thread")]
async fn a_selection_by_a_name_the_server_does_not_know_is_refused() {
    let site = site().await;
    item(&site, "A letter", &[]).await;
    for change in [
        json!({ "kind": "edit", "isPublic": false }),
        json!({ "kind": "delete" }),
    ] {
        for query in [
            json!({ "resource_class": [3] }),
            json!({ "search": "letter", "itemSetId": 2 }),
        ] {
            let body = json!({ "query": query, "change": change });
            let (status, refused) = admin(&site, "POST", "/api/romeka/bulk", Some(body)).await;
            assert_eq!(status, 422, "{query}: {refused}");
            let name = query
                .as_object()
                .unwrap()
                .keys()
                .find(|key| *key != "search");
            assert!(refused.to_string().contains(name.unwrap()), "{refused}");
        }
    }
}

/// A filter that is named and gives the items list nothing to narrow by would leave every item
/// selected. Each case is alone, or beside a filter that works.
#[tokio::test(flavor = "multi_thread")]
async fn a_selection_by_a_filter_with_no_usable_value_is_refused() {
    let site = site().await;
    let letter = class(&site, "bibo:Letter").await;
    item(&site, "A letter", &[]).await;
    let row = |property: Value, kind: &str, text: Value| json!({ "property": property, "type": kind, "text": text });
    let works = row(json!(1), "eq", json!("A letter"));
    for (query, named) in [
        (json!({ "resource_class_id": [] }), "resource_class_id"),
        (json!({ "resource_class_id": null }), "resource_class_id"),
        (json!({ "resource_class_id": "" }), "resource_class_id"),
        (
            json!({ "resource_class_id": "letter" }),
            "resource_class_id",
        ),
        (json!({ "resource_class_id": -1 }), "resource_class_id"),
        (
            json!({ "resource_template_id": ["x"] }),
            "resource_template_id[0]",
        ),
        // One bad value in a list: it would widen "not in", so every list refuses it.
        (
            json!({ "resource_class_id": [letter, "x"] }),
            "resource_class_id[1]",
        ),
        (
            json!({ "not_item_set_id": [1, null] }),
            "not_item_set_id[1]",
        ),
        (json!({ "item_set_id[]": "" }), "item_set_id[]"),
        (json!({ "owner_id": -1 }), "owner_id"),
        (json!({ "site_id": "museum" }), "site_id"),
        (json!({ "is_public": "maybe" }), "is_public"),
        (json!({ "has_media": null }), "has_media"),
        (json!({ "has_media_kind": [] }), "has_media_kind"),
        (json!({ "search": " " }), "search"),
        // The items list reads a lone "0" as no text, as PHP does.
        (json!({ "search": "0" }), "search"),
        (json!({ "fulltext_search": "" }), "fulltext_search"),
        (json!({ "id": [1], "search": "" }), "search"),
        (json!({ "romeka_no_item_set": 0 }), "romeka_no_item_set"),
        (
            json!({ "site_attachments_only": 1 }),
            "site_attachments_only",
        ),
        (json!({ "property": [] }), "property"),
        (
            json!({ "property": [works, row(json!(1), "eq", json!(""))] }),
            "property[1]",
        ),
        (
            json!({ "property": [row(json!(1), "like", json!("a"))] }),
            "property[0]",
        ),
        (
            json!({ "property": [{ "type": "eq", "text": "a" }] }),
            "property[0]",
        ),
        // No such field, so "has no value" would be true of every item.
        (
            json!({ "property": [row(json!("dcterms:titel"), "nex", json!(null))] }),
            "property[0]",
        ),
        (
            json!({ "property[3][property]": 1, "property[3][type]": "eq" }),
            "property[3]",
        ),
    ] {
        for change in [
            json!({ "kind": "edit", "isPublic": false }),
            json!({ "kind": "delete" }),
        ] {
            let body = json!({ "query": query, "change": change });
            let (status, refused) = admin(&site, "POST", "/api/romeka/bulk", Some(body)).await;
            assert_eq!(status, 422, "{query}: {refused}");
            let names: Vec<_> = refused["errors"].as_object().unwrap().keys().collect();
            assert_eq!(names, [named], "{query}");
        }
    }
}

/// What the admin sends: no filter for every item, and the filters of its items list.
#[tokio::test(flavor = "multi_thread")]
async fn a_selection_takes_every_filter_the_admin_sends() {
    let site = site().await;
    let set = item_set(&site, "Letters").await;
    item(&site, "A letter", &[set]).await;
    let linked = item(&site, "A book", &[]).await;
    for (query, total) in [
        (json!({}), 2),
        (json!({ "sort_by": "title", "page": 3 }), 2),
        (json!({ "id": [linked] }), 1),
        (
            json!({ "search": "letter", "is_public": 1, "in_sites": 0, "has_media": 0 }),
            1,
        ),
        (json!({ "item_set_id": set, "owner_id": 1 }), 1),
        (
            json!({ "romeka_no_item_set": 1, "romeka_no_resource_template": 1 }),
            1,
        ),
        (json!({ "romeka_changed_by_others_since": "2026-01-01" }), 0),
        (json!({ "has_media_kind": ["audio", "video"] }), 0),
        // The links of a record through any field: an empty field is a choice here.
        (
            json!({ "property[0][property]": "", "property[0][type]": "res", "property[0][text]": linked.to_string() }),
            0,
        ),
        (
            json!({ "property[1][property]": "1", "property[1][type]": "ex" }),
            2,
        ),
        (
            json!({ "property[1][property]": "1", "property[1][type]": "eq", "property[1][text]": "A book" }),
            1,
        ),
        // A class nobody uses selects nothing, which is no danger.
        (json!({ "resource_class_id": 999_999 }), 0),
    ] {
        for change in [
            json!({ "kind": "edit", "isPublic": false }),
            json!({ "kind": "delete" }),
        ] {
            let previewed = preview(&site, query.clone(), change).await;
            assert_eq!(previewed["total"], total, "{query}: {previewed}");
        }
    }
}

/// A run that works, its worker then killed: the id, and the job it had.
async fn cut_run(site: &Site, items: &[u64]) -> (u64, i64) {
    let change = json!({ "kind": "edit", "isPublic": false });
    let previewed = preview(site, json!({ "id": items }), change).await;
    let id = previewed["id"].as_u64().unwrap();
    start(site, id).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let (_, run) = admin(site, "GET", &format!("/api/romeka/bulk/{id}"), None).await;
        if run["counts"]["done"].as_u64().unwrap() > 0 {
            break;
        }
        assert!(Instant::now() < deadline, "the run never began");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    site.jobs.kill().await;
    (id, job_of(site, id).await)
}

async fn job_of(site: &Site, id: u64) -> i64 {
    sqlx::query_scalar("SELECT job_id FROM romeka_bulk WHERE id = ?")
        .bind(id as i64)
        .fetch_one(&site.pool)
        .await
        .unwrap()
}

async fn age_heartbeats(site: &Site) {
    sqlx::query("UPDATE romeka_bulk SET heartbeat = '2000-01-01 00:00:00'")
        .execute(&site.pool)
        .await
        .unwrap();
}

/// What the server does at its start with the runs it finds at work.
fn restarted(site: &Site) -> tokio::task::JoinHandle<()> {
    let (pool, jobs) = (site.pool.clone().into(), site.jobs.clone());
    tokio::spawn(async move {
        let jobs: std::sync::Arc<dyn omeka_server::JobDispatch> = jobs;
        omeka_server::resume_bulk_runs(&pool, &jobs, Duration::from_millis(20)).await;
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_a_restart_cut_short_goes_on_by_itself_once_its_worker_counts_as_dead() {
    let site = site().await;
    let items = postcards(&site, &[]).await;
    let (id, job) = cut_run(&site, &items).await;

    let resuming = restarted(&site);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(job_of(&site, id).await, job, "its worker may still live");

    age_heartbeats(&site).await;
    resuming.await.unwrap();
    assert_ne!(job_of(&site, id).await, job);
    let run = settled(&site, id).await;
    assert_eq!(run["status"], "done", "{run}");
    assert_eq!(run["counts"]["done"], items.len(), "{run}");
}

/// The run then holds its new job, and lets go of the one that died.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_went_on_after_a_restart_keeps_its_new_job_and_not_the_dead_one() {
    let site = site().await;
    let items = postcards(&site, &[]).await;
    let (id, dead) = cut_run(&site, &items).await;
    let delete = async |job: i64| admin(&site, "DELETE", &format!("/api/jobs/{job}"), None).await;
    let (status, refused) = delete(dead).await;
    assert_eq!(status, 409, "its worker may still live: {refused}");

    age_heartbeats(&site).await;
    restarted(&site).await.unwrap();
    let working = job_of(&site, id).await;
    let (status, refused) = delete(working).await;
    assert_eq!(status, 409, "{refused}");
    let (status, deleted) = delete(dead).await;
    assert_eq!(status, 200, "{deleted}");

    let run = settled(&site, id).await;
    assert_eq!(run["status"], "done", "{run}");
    assert_eq!(run["counts"]["done"], items.len(), "{run}");
    site.jobs_ended().await;
    assert_eq!(delete(working).await.0, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_a_person_stopped_stays_stopped_after_a_restart() {
    let site = site().await;
    let items = postcards(&site, &[]).await;
    let (id, job) = cut_run(&site, &items).await;
    let (status, _) = admin(&site, "POST", &format!("/api/romeka/bulk/{id}/stop"), None).await;
    assert_eq!(status, 202);
    age_heartbeats(&site).await;

    restarted(&site).await.unwrap();

    assert_eq!(job_of(&site, id).await, job);
    assert_eq!(settled(&site, id).await["status"], "stopped");
}
