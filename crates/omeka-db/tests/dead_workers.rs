//! What a caller writes once it knows that a worker is dead. Every test runs on SQLite and, with
//! the `mysql` feature, on MySQL.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;

use import_db::on_both;
use omeka_db::ids::JobId;
use omeka_db::repos::{BulkRepo, ItemRepo, JobRepo, MediaDerivativeRepo, MediaRepo};
use omeka_db::rows::{
    Applied, BeforeImage, BulkKind, BulkPhase, BulkStatus, DerivativeKind, DerivativeState,
    Described, HistorySource, HistoryStamp, NewBulk, NewDerivative, NewItem, NewJob, NewMedia,
    Restore, Reverted, ValueWrites, Verdict, Written,
};
use serde_json::json;

fn job(class: &str) -> NewJob {
    NewJob {
        owner_id: None,
        pid: Some("4194305".to_string()),
        status: Some("in_progress".to_string()),
        class: class.to_string(),
        args: None,
        log: None,
        started: None,
    }
}

on_both!(
    a_job_is_composed_unless_one_of_its_class_is_active,
    |pool| {
        let jobs = JobRepo::<Db>::new(pool);
        let first = jobs.create_unless_active(&job("Film")).await.unwrap();
        let first = first.expect("the first").id;
        assert_eq!(jobs.create_unless_active(&job("Film")).await.unwrap(), None);
        let other = jobs.create_unless_active(&job("Check")).await.unwrap();
        assert!(other.is_some(), "another class");

        jobs.finish(first, "error").await.unwrap();
        let next = jobs.create_unless_active(&job("Film")).await.unwrap();
        let next = next.expect("the first has ended").id;
        assert_eq!(jobs.get(next).await.unwrap().unwrap().class, "Film");
    }
);

on_both!(
    a_running_file_waits_again_until_it_has_had_its_runs,
    |pool| {
        let item = ItemRepo::<Db>::new(pool)
            .create(&NewItem::default())
            .await
            .unwrap()
            .id();
        let repo = MediaDerivativeRepo::<Db>::new(pool);
        let mut files = Vec::new();
        for name in ["cut-off", "waiting"] {
            let media = MediaRepo::<Db>::new(pool)
                .create(&NewMedia {
                    item_id: item,
                    ingester: "upload".to_string(),
                    renderer: "file".to_string(),
                    storage_id: Some(name.to_string()),
                    ..NewMedia::default()
                })
                .await
                .unwrap()
                .id();
            files.push(media);
        }
        let kind = DerivativeKind::Thumbnail;
        let new = |media_id| NewDerivative { media_id, kind };
        repo.enqueue(&new(files[0])).await.unwrap();
        assert_eq!(repo.take_back(2, "cut off").await.unwrap(), 0);

        repo.claim_next(&["ffmpeg"]).await.unwrap().unwrap();
        assert_eq!(repo.take_back(2, "cut off").await.unwrap(), 1);
        let row = repo.get(files[0], kind).await.unwrap().unwrap();
        assert_eq!((row.state, row.attempts), (DerivativeState::Pending, 1));
        assert_eq!((row.progress, row.started), (None, None));

        repo.claim_next(&["ffmpeg"]).await.unwrap().unwrap();
        repo.enqueue(&new(files[1])).await.unwrap();
        assert_eq!(repo.take_back(2, "cut off").await.unwrap(), 1);
        let row = repo.get(files[0], kind).await.unwrap().unwrap();
        assert_eq!(row.state, DerivativeState::Failed);
        assert_eq!(row.reason.as_deref(), Some("cut off"));
        assert!(row.finished.is_some());
        let other = repo.get(files[1], kind).await.unwrap().unwrap();
        assert_eq!(other.state, DerivativeState::Pending);
    }
);

on_both!(a_dead_bulk_run_ends_its_job, |pool| {
    let item = ItemRepo::<Db>::new(pool)
        .create(&NewItem::default())
        .await
        .unwrap()
        .id();
    let bulk = BulkRepo::<Db>::new(pool);
    let new = NewBulk {
        owner_id: None,
        kind: BulkKind::Edit,
        query: json!({}),
        change: json!({}),
        items: vec![item],
    };
    let run = bulk.create(&new).await.unwrap().id;
    let jobs = JobRepo::<Db>::new(pool);
    let worker: JobId = jobs.create(&job("Bulk")).await.unwrap().id;
    bulk.set_job(run, worker).await.unwrap();
    sqlx::query(
        "UPDATE romeka_bulk SET status = 'running', heartbeat = '2000-01-01 00:00:00'
         WHERE id = ?",
    )
    .bind(run.0 as i64)
    .execute(pool)
    .await
    .unwrap();

    assert_eq!(bulk.settle_dead().await.unwrap(), [run]);

    assert_eq!(
        bulk.get(run).await.unwrap().unwrap().status,
        BulkStatus::Stopped
    );
    let ended = jobs.get(worker).await.unwrap().unwrap();
    assert_eq!(ended.status.as_deref(), Some("error"));
    assert!(ended.ended.is_some());
    assert!(ended.log.unwrap().contains("The bulk change is stopped."));
});

on_both!(the_job_of_a_bulk_change_at_work_stays, |pool| {
    let bulk = BulkRepo::<Db>::new(pool);
    let new = NewBulk {
        owner_id: None,
        kind: BulkKind::Edit,
        query: json!({}),
        change: json!({}),
        items: Vec::new(),
    };
    let jobs = JobRepo::<Db>::new(pool);
    let mut at_work = Vec::new();
    for status in BulkStatus::ALL {
        let run = bulk.create(&new).await.unwrap().id;
        let worker = jobs.create(&job("Bulk")).await.unwrap().id;
        bulk.set_job(run, worker).await.unwrap();
        sqlx::query("UPDATE romeka_bulk SET status = ? WHERE id = ?")
            .bind(status.as_str())
            .bind(run.0 as i64)
            .execute(pool)
            .await
            .unwrap();
        if !jobs.delete_unless_held(worker).await.unwrap() {
            at_work.push(*status);
        }
    }
    assert_eq!(at_work, BulkStatus::LIVE);

    let working = bulk.working().await.unwrap();
    let working: Vec<_> = working.iter().map(|run| run.status).collect();
    assert_eq!(working, [BulkStatus::Running, BulkStatus::Undoing]);
});

on_both!(
    a_worker_that_outlived_its_run_changes_no_more_items,
    |pool| {
        let bulk = BulkRepo::<Db>::new(pool);
        let new = ItemRepo::<Db>::new(pool).create(&NewItem::default()).await;
        let item = new.unwrap().id();
        let new = NewBulk {
            owner_id: None,
            kind: BulkKind::Edit,
            query: json!({}),
            change: json!({}),
            items: vec![item],
        };
        let run = bulk.create(&new).await.unwrap().id;
        let stamp = HistoryStamp {
            user: None,
            source: HistorySource::Bulk(run),
        };
        let grow_old = async || {
            sqlx::query("UPDATE romeka_bulk SET heartbeat = '2000-01-01 00:00:00'")
                .execute(pool)
                .await
                .unwrap();
            assert_eq!(bulk.settle_dead().await.unwrap(), [run]);
        };
        let publish = |image: &BeforeImage| {
            let mut fields = Described::of_image(image).unwrap();
            fields.is_public = !fields.is_public;
            Verdict::Write(Written {
                fields,
                values: ValueWrites::default(),
            })
        };

        assert!(bulk.start(run, BulkPhase::Run).await.unwrap());
        grow_old().await;
        let late = bulk.apply_target(run, item, &stamp, publish).await;
        assert_eq!(late.unwrap(), Applied::Settled);

        assert!(bulk.start(run, BulkPhase::Run).await.unwrap());
        let written = bulk.apply_target(run, item, &stamp, publish).await;
        assert_eq!(written.unwrap(), Applied::Written);
        let back = |_: &BeforeImage, kept| Restore::Image(kept);
        let early = bulk.revert_target(run, item, false, &stamp, back).await;
        assert_eq!(early.unwrap(), Reverted::Settled, "the run is not undoing");
        grow_old().await;

        assert!(bulk.start(run, BulkPhase::Undo).await.unwrap());
        grow_old().await;
        let late = bulk.revert_target(run, item, false, &stamp, back).await;
        assert_eq!(late.unwrap(), Reverted::Settled);
        assert!(bulk.start(run, BulkPhase::Undo).await.unwrap());
        let undone = bulk.revert_target(run, item, false, &stamp, back).await;
        assert_eq!(undone.unwrap(), Reverted::Restored);
    }
);
