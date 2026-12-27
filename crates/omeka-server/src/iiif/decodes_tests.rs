#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use futures_util::future::join_all;
use omeka_media::iiif_image::ImageRequest;
use omeka_media::store::FileStore;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::*;

#[path = "../../tests/common/watched_store.rs"]
mod watched_store;
use watched_store::WatchedStore;

/// Two SVG drawings, `a` and `b`, behind `on_read`, and a budget for the
/// decodes. The drawing keeps the files small; each test states its own cost.
fn decodes(
    budget_mib: u32,
    on_read: impl Fn() + Send + Sync + 'static,
) -> (Arc<Decodes>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let inner = FileStore::new(dir.path(), "/files");
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><rect width="64" height="64" fill="red"/></svg>"#;
    for path in ["a", "b"] {
        inner.put(svg, path, None).unwrap();
    }
    let store = WatchedStore {
        on_delete: None,
        inner,
        on_range: |_| {},
        on_read: move |_: &str| on_read(),
        on_write: None,
    };
    (
        Arc::new(Decodes::with_budget(Arc::new(store), budget_mib)),
        dir,
    )
}

async fn cut(decodes: Arc<Decodes>, path: &'static str, decode_mib: u64) -> Option<Vec<u8>> {
    let plan = ImageRequest::parse("full", "32,", "0", "default.jpg")
        .unwrap()
        .plan(64, 64)
        .unwrap();
    decodes
        .render(path, decode_mib * MIB, plan, ImageFormat::Jpg, |_| {})
        .await
}

/// A read that tells the test it started, then waits to be released.
fn gate() -> (
    impl Fn() + Send + Sync + 'static,
    UnboundedReceiver<()>,
    mpsc::Sender<()>,
) {
    let (started, starts) = unbounded_channel();
    let (release, released) = mpsc::channel();
    let released = Mutex::new(released);
    let on_read = move || {
        started.send(()).unwrap();
        released.lock().unwrap().recv().unwrap();
    };
    (on_read, starts, release)
}

/// All of the budget is free again, within a moment.
async fn all_free(decodes: &Decodes) {
    let all = tokio::time::timeout(
        Duration::from_secs(5),
        decodes.budget.acquire_many(decodes.budget_mib),
    );
    drop(all.await.expect("the budget is given back").unwrap());
}

/// The most reads that ran at one time while `a` and `b` were asked for
/// together, each at a cost of `decode_mib` and its small file.
async fn most_at_once(budget_mib: u32, decode_mib: u64) -> usize {
    let (now, most) = (AtomicUsize::new(0), Arc::new(AtomicUsize::new(0)));
    let seen = Arc::clone(&most);
    let (decodes, _dir) = decodes(budget_mib, move || {
        seen.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(300));
        now.fetch_sub(1, Ordering::SeqCst);
    });
    let answers = join_all(["a", "b"].map(|path| cut(Arc::clone(&decodes), path, decode_mib)));
    assert!(answers.await.iter().all(Option::is_some));
    all_free(&decodes).await;
    most.load(Ordering::SeqCst)
}

#[tokio::test]
async fn pictures_over_the_budget_do_not_decode_together() {
    for (case, budget_mib, decode_mib, most) in [
        ("one fits", 10, 5, 1),
        ("both fit", 12, 5, 2),
        (
            "a picture that needs more than the whole budget is answered, alone",
            10,
            5000,
            1,
        ),
    ] {
        assert_eq!(most_at_once(budget_mib, decode_mib).await, most, "{case}");
    }
}

/// The pixels hold only their own size of the budget once they are decoded.
#[tokio::test]
async fn a_finished_decode_gives_back_what_the_pixels_do_not_take() {
    let (decodes, _dir) = decodes(10, || {});
    let decode = decodes.decode("a", 9 * MIB);
    let pixels = decode.clone().await;
    assert!(pixels.is_some());
    assert_eq!(decodes.budget.available_permits(), 9);
    drop((pixels, decode));
    assert_eq!(decodes.budget.available_permits(), 10);
}

/// The first request of a shared decode is dropped: the other still gets its
/// answer, from the same read. When all are dropped the budget is free again.
#[tokio::test]
async fn a_dropped_request_gives_its_permits_back() {
    let (on_read, mut starts, release) = gate();
    let (decodes, _dir) = decodes(10, on_read);
    let first = tokio::spawn(cut(Arc::clone(&decodes), "a", 9));
    starts.recv().await.unwrap();
    let second = tokio::spawn(cut(Arc::clone(&decodes), "a", 9));
    let waiting = tokio::spawn(cut(Arc::clone(&decodes), "b", 9));
    tokio::time::sleep(Duration::from_millis(50)).await;
    first.abort();
    waiting.abort();
    release.send(()).unwrap();
    assert!(second.await.unwrap().is_some());
    all_free(&decodes).await;

    let only = tokio::spawn(cut(Arc::clone(&decodes), "b", 9));
    starts.recv().await.unwrap();
    only.abort();
    assert!(only.await.unwrap_err().is_cancelled());
    release.send(()).unwrap();
    all_free(&decodes).await;
    assert!(starts.try_recv().is_err(), "no other read started");
}

/// A panic in a decode fails the requests that share it, and no other.
#[tokio::test]
async fn a_panic_in_a_decode_fails_only_its_requests() {
    let broken = Arc::new(AtomicBool::new(true));
    let breaks = Arc::clone(&broken);
    let (decodes, _dir) = decodes(10, move || {
        std::thread::sleep(Duration::from_millis(100));
        assert!(!breaks.load(Ordering::SeqCst), "a decoder's panic");
    });
    let answers = join_all([1, 2].map(|_| cut(Arc::clone(&decodes), "a", 9)));
    assert_eq!(answers.await, [None, None]);
    broken.store(false, Ordering::SeqCst);
    assert!(cut(Arc::clone(&decodes), "a", 9).await.is_some());
    all_free(&decodes).await;
}

/// The decodes that are over leave the map when another starts.
#[tokio::test]
async fn finished_decodes_do_not_pile_up() {
    let (decodes, _dir) = decodes(10, || {});
    for path in ["a", "b", "missing", "a"] {
        let answer = cut(Arc::clone(&decodes), path, 1).await;
        assert_eq!(answer.is_some(), path != "missing");
        assert_eq!(decodes.running.lock().unwrap().len(), 1);
    }
}
