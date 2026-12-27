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

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{get, router, seeded_pool, send};
use omeka_db::repos::AssetRepo;
use omeka_db::rows::NewAsset;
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
                let (start, end) = line.split_once(" duration_ms=").unwrap();
                let (duration, reason) = end.split_once(' ').unwrap_or((end, ""));
                duration.parse::<u64>().unwrap();
                format!("{start} {reason}").trim().to_string()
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
async fn a_failing_probe_is_logged_as_an_error_with_its_reason() {
    let (log, _guard) = Captured::install();
    let (pool, _) = seeded_pool().await;
    let app = router(pool.clone());
    pool.close().await;
    let answer = send(app, get("/ready", false)).await;
    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        log.requests(),
        [
            "ERROR request method=GET path=/ready status=503 reason=database error: attempted to \
             acquire a connection on a closed pool"
        ]
    );
}

/// A visitor gets the generic words, so the log alone says what broke, and it does so once.
#[tokio::test]
async fn a_request_that_fails_on_the_database_is_logged_with_the_reason() {
    let (log, _guard) = Captured::install();
    let (pool, _) = seeded_pool().await;
    let app = router(pool.clone());
    sqlx::query("ALTER TABLE site RENAME TO site_gone")
        .execute(&pool)
        .await
        .unwrap();
    for path in ["/s/any", "/api/sites"] {
        let answer = send(app.clone(), get(path, false)).await;
        assert_eq!(answer.status, StatusCode::INTERNAL_SERVER_ERROR, "{path}");
    }
    let reason = "error returned from database: (code: 1) no such table: site";
    assert_eq!(
        log.requests(),
        [
            format!(
                "ERROR request method=GET path=/s/any status=500 reason=database error: {reason}"
            ),
            format!(
                "ERROR request method=GET path=/api/sites status=500 reason=database error: {reason}"
            ),
        ]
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

#[tokio::test]
async fn a_file_check_is_logged_at_info_only_when_it_does_not_pass() {
    let (log, _guard) = Captured::install();
    let (pool, _) = seeded_pool().await;
    AssetRepo::new(&pool)
        .create(&NewAsset {
            owner_id: None,
            name: "logo.png".to_string(),
            media_type: "image/png".to_string(),
            storage_id: "logo".to_string(),
            extension: Some("png".to_string()),
            alt_text: None,
        })
        .await
        .unwrap();
    let app = router(pool.clone());
    let ask = |file: &str| {
        Request::get("/api/romeka/files/allow")
            .header("X-Forwarded-Uri", file)
            .body(Body::empty())
            .unwrap()
    };
    for (file, status) in [
        ("/files/asset/logo.png", StatusCode::NO_CONTENT),
        ("/files/asset/gone.png", StatusCode::NOT_FOUND),
        ("/files/../romeka.db", StatusCode::FORBIDDEN),
    ] {
        assert_eq!(send(app.clone(), ask(file)).await.status, status, "{file}");
    }
    pool.close().await;
    let failed = send(app, ask("/files/asset/logo.png")).await.status;
    assert!(failed.is_server_error(), "{failed}");
    let line = |level: &str, status: u16| {
        format!("{level} request method=GET path=/api/romeka/files/allow status={status}")
    };
    assert_eq!(
        log.requests(),
        [
            line("DEBUG", 204),
            line("INFO", 404),
            line("INFO", 403),
            format!(
                "{} reason=database error: attempted to acquire a connection on a closed pool",
                line("ERROR", failed.as_u16())
            ),
        ]
    );
}
