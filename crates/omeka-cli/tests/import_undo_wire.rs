//! The undo report as the admin's TypeScript client reads it: each outcome an
//! undo can end in is driven once, and the import's history row (which holds
//! `undoReport`) is the fixture `web/admin/tests/fixtures/import/undo-report-<name>.json`.
//!
//! The server's wire test cannot drive an undo job, so these files are written
//! here and by `import_undo.rs` (kept, forced, error).
//! `UPDATE_FIXTURES=1 cargo test -p omeka-cli --test suite import_undo`
//! rewrites them; without it a file that differs fails the test. The server's
//! recorder leaves the `undo-report-` files alone.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::import_site;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use import_site::{Site, history_row, jpeg, record, rule, site, tiff};
use omeka_api::import::undo::{
    ApiRemoval, Force, Removal, Removed, UNDO_JOB, UndoEnd, undo_import,
};
use omeka_db::ids::ImportId;
use omeka_db::repos::{ImportRepo, JobRepo, Seen, StartOutcome};
use omeka_db::rows::{ImportStatus, ImportTarget, NewJob};
use serde_json::{Value, json};

const BHC_PATTERN: &str = r"^(?<set>[^/]+)/(?:[^/]+/)*(?<identifier>BHC_006_[A-Z]{2}_\d{3})(?:_(?<part>[a-z0-9]+))?\.(?:jpg|tif)$";

fn bhc_006(site: &Site) {
    let (jpeg, tiff) = (jpeg(), tiff());
    for n in 1..=4 {
        site.write_object(&format!("Artifacts/BHC_006_AF_00{n}_front.jpg"), &jpeg);
        site.write_object(&format!("Artifacts/BHC_006_AF_00{n}_back.jpg"), &jpeg);
        site.write_object(&format!("Photographs/1950s/BHC_006_PH_10{n}.tif"), &tiff);
    }
    for page in ["p1", "p2", "p10"] {
        site.write_object(&format!("Scans/BHC_006_SC_001_{page}.tif"), &tiff);
    }
}

fn bhc_plan(plan: &mut Value) {
    plan["grouping"]["pattern"] = json!(BHC_PATTERN);
    plan["slots"]["item"]["sets"] = rule(json!([{ "from": "group", "name": "set" }]), "first");
}

/// Press Undo with `force` and wait for the import to stop undoing.
async fn undo(site: &Site, id: u64, force: Option<Value>) {
    let body = force.map(|force| json!({ "force": force }));
    let started = site
        .send("POST", &format!("/api/romeka/imports/{id}/undo"), body)
        .await;
    assert_eq!(started.status, 200, "{}", started.body);
    let deadline = Instant::now() + Duration::from_secs(60);
    while site.row(id).await.status == ImportStatus::Undoing {
        assert!(Instant::now() < deadline, "import {id} stayed undoing");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn an_artifact(site: &Site) -> omeka_db::rows::ItemRow {
    for item in site.items().await {
        if site.media_of(&item).await.len() == 2 {
            return item;
        }
    }
    panic!("no artifact item");
}

async fn imported(site: &Site) -> u64 {
    bhc_006(site);
    let id = site.draft(bhc_plan).await;
    assert_eq!(site.run(id).await.status, ImportStatus::Done);
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn a_later_import_keeps_what_it_changed() {
    let site = site().await;
    let first = imported(&site).await;
    site.a_second_later().await;
    let second = site
        .draft(|plan| {
            bhc_plan(plan);
            plan["action"]["action"] = json!("revise");
            plan["action"]["match"]["item"]["scope"] = json!("all");
            plan["slots"]["item"]["dcterms:title"] = rule(
                json!([{ "from": "constant", "value": "Retitled" }]),
                "first",
            );
        })
        .await;
    assert_eq!(site.run(second).await.status, ImportStatus::Done);

    undo(&site, first, None).await;

    record("later-import", history_row(&site, first).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_already_gone_is_skipped() {
    let site = site().await;
    let id = imported(&site).await;
    let gone = an_artifact(&site).await;
    let removed = site
        .send("DELETE", &format!("/api/items/{}", gone.id().0), None)
        .await;
    assert_eq!(removed.status, 200, "{}", removed.body);

    undo(&site, id, None).await;

    assert_eq!(site.row(id).await.status, ImportStatus::Undone);
    record("skipped", history_row(&site, id).await);
}

/// The API's deletes, asking for a stop after the `stop_at`-th, as a cataloguer would.
struct Interfering<'a> {
    inner: ApiRemoval<'a>,
    pool: &'a sqlx::SqlitePool,
    import: u64,
    calls: AtomicUsize,
    stop_at: Option<usize>,
}

impl Removal for Interfering<'_> {
    fn remove<'a>(
        &'a self,
        target: ImportTarget,
        seen: Option<&'a Seen>,
    ) -> Pin<Box<dyn Future<Output = Result<Removed, String>> + Send + 'a>> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if Some(call) == self.stop_at {
            return Box::pin(async move {
                // The stop route answers only for a running import, so the request is written as
                // the run's own stop would be.
                sqlx::query("UPDATE romeka_import SET stop_requested = 1 WHERE id = ?")
                    .bind(i64::try_from(self.import).unwrap())
                    .execute(self.pool)
                    .await
                    .map_err(|error| error.to_string())?;
                self.inner.remove(target, seen).await
            });
        }
        self.inner.remove(target, seen)
    }
}

/// Start an undo by hand and drive it with `removal`, then close its job as a
/// dead worker's would be.
async fn undo_by_hand(site: &Site, id: u64, stop_at: Option<usize>) {
    let imports = ImportRepo::new(&site.pool);
    assert_eq!(
        imports.start_undo(ImportId(id)).await.unwrap(),
        StartOutcome::Started
    );
    let job = JobRepo::new(&site.pool)
        .create(&NewJob {
            owner_id: None,
            pid: None,
            status: Some("in_progress".to_string()),
            class: UNDO_JOB.to_string(),
            args: Some(json!({ "importId": id, "operator": true })),
            log: None,
            started: None,
        })
        .await
        .unwrap();
    imports.set_job(ImportId(id), job.id).await.unwrap();
    let base = omeka_api::jsonld::BaseUrl::parse("http://localhost").unwrap();
    let pool = omeka_db::DbPool::from(site.pool.clone());
    let api = omeka_api::read::Api::load_with_store(
        &pool,
        base,
        omeka_api::auth::Actor::new(omeka_db::ids::UserId(0), "global_admin"),
        Some(Arc::clone(&site.store) as Arc<dyn omeka_media::store::Store>),
    )
    .await
    .unwrap();
    let removal = Interfering {
        inner: ApiRemoval { api: &api },
        pool: &site.pool,
        import: id,
        calls: AtomicUsize::new(0),
        stop_at,
    };
    let end = undo_import(&site.pool, &removal, ImportId(id), job.id, Force::Nothing)
        .await
        .unwrap();
    assert!(matches!(end, UndoEnd::Failed(_)), "{end:?}");
    JobRepo::new(&site.pool)
        .finish(job.id, "error")
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_ends_the_undo_after_the_record_in_hand() {
    let site = site().await;
    let id = imported(&site).await;

    undo_by_hand(&site, id, Some(3)).await;

    assert_eq!(site.row(id).await.status, ImportStatus::UndoFailed);
    record("stopped", history_row(&site, id).await);
}
