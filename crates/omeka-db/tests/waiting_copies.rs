//! The question an office worker asks each minute, and what it then queues. Every test runs on
//! SQLite and, with the `mysql` feature, on MySQL.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;
use crate::import_db;

use import_db::on_both;
use omeka_db::repos::{ItemRepo, MediaDerivativeRepo, MediaRepo};
use omeka_db::rows::{DerivativeKind, DerivativeState, NewDerivative, NewItem, NewMedia};

on_both!(only_a_copy_that_lacked_a_tool_we_have_is_queued, |pool| {
    let item = ItemRepo::<Db>::new(pool)
        .create(&NewItem::default())
        .await
        .unwrap()
        .id();
    let repo = MediaDerivativeRepo::<Db>::new(pool);
    let kind = DerivativeKind::AccessCopy;
    let mut files = Vec::new();
    for (name, state, tool) in [
        ("word", DerivativeState::None, Some("soffice")),
        ("raw", DerivativeState::None, Some("dcraw_emu")),
        ("jpeg", DerivativeState::None, None),
        ("film", DerivativeState::Pending, Some("ffmpeg")),
    ] {
        let media_id = MediaRepo::<Db>::new(pool)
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
        let new = NewDerivative { media_id, kind };
        repo.plan(&new, state, None, tool).await.unwrap();
        files.push(media_id);
    }
    let [word, raw, jpeg, film] = files[..] else {
        panic!("four files")
    };
    let state = async |media| repo.get(media, kind).await.unwrap().unwrap().state;

    assert!(!repo.work_waits(&[], 3).await.unwrap());
    assert!(!repo.work_waits(&["vips"], 3).await.unwrap());
    assert!(repo.work_waits(&["ffmpeg"], 3).await.unwrap());
    assert!(repo.work_waits(&["vips", "soffice"], 3).await.unwrap());

    assert_eq!(repo.queue_for_tools(&["vips"], 3).await.unwrap(), 0);
    assert_eq!(repo.queue_for_tools(&["soffice"], 3).await.unwrap(), 1);
    assert_eq!(state(word).await, DerivativeState::Pending);
    assert_eq!(state(raw).await, DerivativeState::None);
    assert_eq!(state(jpeg).await, DerivativeState::None);

    // A running row can be a dead worker's, whatever tool it names.
    repo.claim_next(&["ffmpeg"]).await.unwrap().unwrap();
    assert_eq!(state(film).await, DerivativeState::Running);
    assert!(repo.work_waits(&["vips"], 3).await.unwrap());
    repo.finish(
        film,
        kind,
        DerivativeState::Failed,
        None,
        Some("ffmpeg".into()),
    )
    .await
    .unwrap();
    assert!(!repo.work_waits(&["ffmpeg"], 3).await.unwrap(), "failed");

    // A copy that a worker itself settles for want of a tool comes back only so often.
    for run in 1..=2 {
        repo.claim_next(&["soffice"]).await.unwrap().unwrap();
        let none = DerivativeState::None;
        repo.finish(word, kind, none, None, Some("soffice".into()))
            .await
            .unwrap();
        let again = repo.queue_for_tools(&["soffice"], 2).await.unwrap();
        assert_eq!(again, u64::from(run < 2), "after run {run}");
    }
    assert!(!repo.work_waits(&["soffice"], 2).await.unwrap());
});
