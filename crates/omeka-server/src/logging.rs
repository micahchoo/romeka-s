//! Structured request logs.
//!
//! One `tracing` event per request carries the method, the path, the status and
//! the duration in milliseconds. The path is logged without its query string, so
//! an API key passed as `key_credential` never reaches the log. The event is at
//! INFO, except for a health probe or a file check that passed, which is at DEBUG,
//! and a request the server failed to answer, which is at ERROR with the reason
//! ([`failed`]).
//!
//! [`init_logging`] installs the subscriber that prints those events to stdout.
//! The subscriber is plain text with the fields on one line, which is what a log
//! collector reads; `tracing-subscriber`'s `json` feature would produce JSON from
//! the same events if a deployment wants it.

use std::time::Instant;

use axum::extract::Request;
use axum::http::StatusCode;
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

/// [`init_logging`] for a `romeka` command that works through jobs: the lines go to stderr, because
/// stdout holds the answer of the command. The level is the server's, `ROMEKA_LOG`.
pub fn init_job_logging() {
    let level = crate::Config::load().map_or(LevelFilter::INFO, |config| config.log_level);
    let _ = tracing_subscriber::fmt()
        .with_max_level(level)
        .with_ansi(false)
        .with_target(false)
        .with_writer(std::io::stderr)
        .try_init();
}

/// Why the server could not answer, carried by the response to [`log_request`].
#[derive(Debug, Clone)]
struct Reason(String);

/// `response`, with the reason its request failed for the log. A reader of the site gets the
/// generic words, so the log is the only place that says what broke.
pub(crate) fn failed(mut response: Response, reason: impl std::fmt::Display) -> Response {
    let reason = Reason(without_values(&reason.to_string()));
    response.extensions_mut().insert(reason);
    response
}

/// The longest reason the log keeps, in characters.
const MOST_REASON: usize = 300;

/// `text` with everything between its first and its last quote mark taken out. A database and a
/// JSON parser put the value they refuse in quotes (`Duplicate entry 'ann@example.org' for key`),
/// and a value can hold a quote mark itself, so no pair in between can be trusted. A log is read
/// by more people than a record is.
#[must_use]
pub fn without_values(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default();
    let quote = |at: char| matches!(at, '"' | '\'' | '`');
    let kept = match (line.find(quote), line.rfind(quote)) {
        (Some(first), Some(last)) if first < last => {
            format!("{}...{}", &line[..=first], &line[last..])
        }
        _ => line.to_string(),
    };
    kept.chars().take(MOST_REASON).collect()
}

/// Log one event per request once its response exists.
pub(crate) async fn log_request(request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let started = Instant::now();
    let response = next.run(request).await;
    let status = response.status();
    let duration_ms = started.elapsed().as_millis() as u64;
    if status.is_server_error() && status != StatusCode::NOT_IMPLEMENTED {
        let reason = response.extensions().get::<Reason>();
        let reason = reason.map_or("not recorded", |reason| reason.0.as_str());
        tracing::error!(method = %method, path = %path, status = status.as_u16(), duration_ms, %reason, "request");
    } else if status.is_success() && is_routine(&path) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reason_keeps_the_fault_and_drops_the_value() {
        for (said, kept) in [
            (
                "error returned from database: (code: 1) no such table: site_page",
                "error returned from database: (code: 1) no such table: site_page",
            ),
            (
                "1062 (23000): Duplicate entry 'ann@example.org' for key 'user.email'",
                "1062 (23000): Duplicate entry '...'",
            ),
            (
                "Duplicate entry 'O'Neil's letters' for key 'title'",
                "Duplicate entry '...'",
            ),
            (
                "invalid type: string \"secret\", expected u64",
                "invalid type: string \"...\", expected u64",
            ),
            ("one 'quote", "one 'quote"),
            ("first line\nsecond line", "first line"),
        ] {
            assert_eq!(without_values(said), kept);
        }
        assert_eq!(without_values(&"é".repeat(400)).chars().count(), 300);
    }
}
