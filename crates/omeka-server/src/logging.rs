//! Structured request logs.
//!
//! One `tracing` event per request carries the method, the path, the status and
//! the duration in milliseconds. The path is logged without its query string, so
//! an API key passed as `key_credential` never reaches the log. The event is at
//! INFO, except for a health probe or a file check that passed, which is at DEBUG.
//!
//! [`init_logging`] installs the subscriber that prints those events to stdout.
//! The subscriber is plain text with the fields on one line, which is what a log
//! collector reads; `tracing-subscriber`'s `json` feature would produce JSON from
//! the same events if a deployment wants it.

use std::time::Instant;

use axum::extract::Request;
use axum::middleware::Next;
use axum::response::Response;
use tracing::level_filters::LevelFilter;

/// Install the stdout subscriber at `level`.
///
/// Calling it more than once in a process is harmless: the second call is
/// ignored, because `tracing` keeps one global subscriber.
pub fn init_logging(level: LevelFilter) {
    let _ = tracing_subscriber::fmt()
        .with_max_level(level)
        .with_ansi(false)
        .with_target(false)
        .try_init();
}

/// Log one event per request once its response exists.
pub(crate) async fn log_request(request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let started = Instant::now();
    let response = next.run(request).await;
    let status = response.status();
    let duration_ms = started.elapsed().as_millis() as u64;
    if status.is_success() && is_routine(&path) {
        tracing::debug!(method = %method, path = %path, status = status.as_u16(), duration_ms, "request");
    } else {
        tracing::info!(method = %method, path = %path, status = status.as_u16(), duration_ms, "request");
    }
    response
}

/// A path whose passing requests would bury the real ones, so only a failure is worth INFO. A
/// container asks for its health twice a minute, all day. The proxy asks before every stored file
/// it serves, once per picture on a page, and that line does not name the file.
fn is_routine(path: &str) -> bool {
    matches!(path, "/health" | "/ready" | "/api/romeka/files/allow")
}
