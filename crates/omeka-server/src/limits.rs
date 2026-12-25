//! Request limits: the body size cap and the request timeout, each answered
//! with the API error document.
//!
//! The size cap is axum's [`DefaultBodyLimit`](axum::extract::DefaultBodyLimit),
//! applied as a layer in [`crate::build_app`]; it makes the body extractor fail,
//! and [`Payload`] turns that failure into the typed document. The timeout is a
//! layer over the whole router, so it bounds every route including the site
//! pages.
//!
//! Upstream has no 408 and no 413; both are boundary decisions of the port, so
//! they carry the port's own sentence in the same `{"errors":{"error":...}}`
//! shape the API uses for every other failure.

use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{FromRequest, Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use omeka_api::messages;

/// The request body, capped by [`axum::extract::DefaultBodyLimit`] and rejected
/// with the typed document.
pub(crate) struct Payload(pub Bytes);

impl<S> FromRequest<S> for Payload
where
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Bytes::from_request(request, state).await {
            Ok(bytes) => Ok(Self(bytes)),
            Err(rejection) => Err(limit_error(rejection.status())),
        }
    }
}

/// Answer 408 when a request runs past the configured timeout.
///
/// Dropping a read also stops its query, here and when the browser disconnects. A write is left to
/// end or roll back by itself ([`omeka_db::stop_reads_when_dropped`]).
pub(crate) async fn timeout_request(
    State(timeout): State<Duration>,
    request: Request,
    next: Next,
) -> Response {
    let reads = matches!(*request.method(), Method::GET | Method::HEAD);
    let answer = async move {
        if reads {
            omeka_db::stop_reads_when_dropped(next.run(request)).await
        } else {
            next.run(request).await
        }
    };
    match tokio::time::timeout(timeout, answer).await {
        Ok(response) => response,
        Err(_) => error_document(StatusCode::REQUEST_TIMEOUT, messages::REQUEST_TIMEOUT),
    }
}

/// A limit failure carries the shape every API failure carries.
fn limit_error(status: StatusCode) -> Response {
    let message = if status == StatusCode::PAYLOAD_TOO_LARGE {
        messages::BODY_TOO_LARGE
    } else {
        messages::BAD_REQUEST
    };
    error_document(status, message)
}

fn error_document(status: StatusCode, message: &str) -> Response {
    crate::document_response(status, &omeka_api::errors::ErrorDocument::general(message))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::sync::Arc;

    use super::*;
    use axum::Router;
    use axum::routing::get;
    use http_body_util::BodyExt;
    use tokio::sync::Notify;
    use tower::ServiceExt;

    #[tokio::test]
    async fn a_slow_request_is_408_with_the_error_document() {
        async fn slow() -> &'static str {
            tokio::time::sleep(Duration::from_secs(30)).await;
            "late"
        }
        let app =
            Router::new()
                .route("/slow", get(slow))
                .layer(axum::middleware::from_fn_with_state(
                    Duration::from_millis(20),
                    timeout_request,
                ));
        let request = Request::builder()
            .uri("/slow")
            .body(axum::body::Body::empty())
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::REQUEST_TIMEOUT);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(
            String::from_utf8(body.to_vec()).unwrap(),
            r#"{"errors":{"error":"Request Timeout"}}"#
        );
    }

    #[tokio::test]
    async fn a_fast_request_passes_through() {
        async fn quick() -> &'static str {
            "ok"
        }
        let app =
            Router::new()
                .route("/quick", get(quick))
                .layer(axum::middleware::from_fn_with_state(
                    Duration::from_secs(5),
                    timeout_request,
                ));
        let request = Request::builder()
            .uri("/quick")
            .body(axum::body::Body::empty())
            .unwrap();
        assert_eq!(app.oneshot(request).await.unwrap().status(), StatusCode::OK);
    }

    /// Work that gives no row before its end: seconds for the first bound, and far
    /// longer than a test waits for the second.
    const COUNT: &str =
        "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < ?)";
    const SECONDS: i64 = 10_000_000;
    const ENDLESS: i64 = 200_000_000;

    /// A router over a file database whose one slow route reads on GET and writes on POST. It
    /// says when the POST has its connection and starts to write.
    async fn slow_database(
        file: &std::path::Path,
        timeout: Duration,
    ) -> (Router, sqlx::SqlitePool, Arc<Notify>) {
        let pool = omeka_db::open_file(file).await.unwrap();
        sqlx::query("CREATE TABLE counted (n INTEGER)")
            .execute(&pool)
            .await
            .unwrap();
        let (read, write) = (pool.clone(), pool.clone());
        let writing = Arc::new(Notify::new());
        let begun = Arc::clone(&writing);
        let app = Router::new()
            .route(
                "/slow",
                get(|| async move {
                    let sql = format!("{COUNT} SELECT count(*) FROM c");
                    let read = sqlx::query(&sql).bind(ENDLESS).fetch_one(&read);
                    read.await.unwrap();
                })
                .post(|| async move {
                    let sql = format!("INSERT INTO counted {COUNT} SELECT count(*) FROM c");
                    let mut conn = write.acquire().await.unwrap();
                    begun.notify_one();
                    let write = sqlx::query(&sql).bind(SECONDS).execute(&mut *conn);
                    write.await.unwrap();
                }),
            )
            .layer(axum::middleware::from_fn_with_state(
                timeout,
                timeout_request,
            ));
        (app, pool, writing)
    }

    async fn status(app: &Router, method: &str) -> StatusCode {
        let request = Request::builder().method(method).uri("/slow");
        let request = request.body(axum::body::Body::empty()).unwrap();
        app.clone().oneshot(request).await.unwrap().status()
    }

    /// Wait until no connection runs a statement any more. `Pool::close` may return before that.
    async fn all_back(pool: &sqlx::SqlitePool) {
        while pool.num_idle() < pool.size() as usize {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_slow_read_that_times_out_gives_its_connection_back() {
        let dir = tempfile::tempdir().unwrap();
        let timeout = Duration::from_millis(200);
        let (app, pool, _) = slow_database(&dir.path().join("db.sqlite"), timeout).await;
        assert_eq!(status(&app, "GET").await, StatusCode::REQUEST_TIMEOUT);
        let back = tokio::time::timeout(Duration::from_secs(5), all_back(&pool)).await;
        assert!(
            back.is_ok(),
            "the timed out read still holds its connection"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_slow_write_whose_browser_leaves_is_not_cut_short() {
        let dir = tempfile::tempdir().unwrap();
        let timeout = Duration::from_secs(60);
        let (app, pool, writing) = slow_database(&dir.path().join("db.sqlite"), timeout).await;
        tokio::select! {
            _ = status(&app, "POST") => panic!("the write ended before the browser left"),
            () = async {
                writing.notified().await;
                tokio::time::sleep(Duration::from_millis(100)).await;
            } => {}
        }
        all_back(&pool).await;
        let written: i64 = sqlx::query_scalar("SELECT count(*) FROM counted")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(written, 1);
    }
}
