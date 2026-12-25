//! The request log: which level each answer is logged at.
//!
//! Each test captures through a subscriber of its own thread, not the global one.
//! Every test in this file must install one before it builds a router: `tracing`
//! remembers whether anybody listens to a log statement, and a thread with no
//! subscriber can record "nobody" for the others. That is why these tests have a
//! file, and so a process, to themselves.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use common::{get, router, seeded_pool, send};
use tracing::level_filters::LevelFilter;
use tracing::subscriber::DefaultGuard;

/// What the subscriber printed, one line per event.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Captured {
    /// Print this thread's events at DEBUG and above here, until the guard drops.
    fn install() -> (Self, DefaultGuard) {
        let captured = Self::default();
        let writer = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(LevelFilter::DEBUG)
            .with_ansi(false)
            .with_target(false)
            .without_time()
            .with_writer(move || writer.clone())
            .finish();
        (captured, tracing::subscriber::set_default(subscriber))
    }

    /// The request lines, each without its duration, which differs per run.
    fn requests(&self) -> Vec<String> {
        String::from_utf8(self.0.lock().unwrap().clone())
            .unwrap()
            .lines()
            .filter(|line| line.contains(" request method="))
            .map(|line| {
                let (rest, duration) = line.split_once(" duration_ms=").unwrap();
                duration.parse::<u64>().unwrap();
                rest.trim_start().to_string()
            })
            .collect()
    }
}

#[tokio::test]
async fn a_passing_probe_is_logged_at_debug_only() {
    let (log, _guard) = Captured::install();
    let (pool, _) = seeded_pool().await;
    let app = router(pool);
    for path in ["/health", "/ready"] {
        assert_eq!(
            send(app.clone(), get(path, false)).await.status,
            StatusCode::OK
        );
    }
    assert_eq!(
        log.requests(),
        [
            "DEBUG request method=GET path=/health status=200",
            "DEBUG request method=GET path=/ready status=200",
        ]
    );
}

#[tokio::test]
async fn a_failing_probe_is_logged_at_info() {
    let (log, _guard) = Captured::install();
    let (pool, _) = seeded_pool().await;
    let app = router(pool.clone());
    pool.close().await;
    let answer = send(app, get("/ready", false)).await;
    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        log.requests(),
        ["INFO request method=GET path=/ready status=503"]
    );
}

#[tokio::test]
async fn any_other_request_is_logged_at_info() {
    let (log, _guard) = Captured::install();
    let (pool, _) = seeded_pool().await;
    let answer = send(router(pool), get("/api/items", false)).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(
        log.requests(),
        ["INFO request method=GET path=/api/items status=200"]
    );
}
