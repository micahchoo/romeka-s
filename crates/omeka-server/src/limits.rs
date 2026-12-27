//! Request limits: the body size cap and the request timeout, each answered
//! with the API error document.
//!
//! The size cap is axum's [`DefaultBodyLimit`](axum::extract::DefaultBodyLimit),
//! applied as a layer in [`crate::build_app`]; it makes the body extractor fail,
//! and [`Payload`] turns that failure into the typed document. The timeout is a
//! layer over the whole router, so it bounds every route including the site
//! pages. An upload from a signed-in caller gets its time again while it keeps
//! arriving ([`Arriving`]), so a slow line is not a timeout. A media create gets
//! it again while it copies a staged upload into the store.
//!
//! Upstream has no 408 and no 413; both are boundary decisions of the port, so
//! they carry the port's own sentence in the same `{"errors":{"error":...}}`
//! shape the API uses for every other failure.

use std::pin::pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{FromRequest, Request, State};
use axum::http::{Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;
use http_body_util::BodyExt;
use omeka_api::messages;
use omeka_api::uploads::CLAIM_STALE;
use omeka_api::write::media::STAGED_UPLOAD;
use serde_json::{Map, Value};
use tokio::time::Instant;

use crate::AppState;

/// The bytes that start an upload's time again. A slow line brings them in seconds; a line that has
/// all but stopped does not.
const STEP: usize = 64 * 1024;

/// How often [`Arriving::keep`] starts the time again. Shorter than any useful request timeout.
const LOOK: Duration = Duration::from_millis(200);

/// When the request's time last started, shared with [`timeout_request`]. A handler that takes a
/// file from a signed-in caller reads the body through [`Arriving::watch`].
#[derive(Clone)]
pub(crate) struct Arriving(Arc<Mutex<Instant>>);

impl Arriving {
    fn now() -> Self {
        Self(Arc::new(Mutex::new(Instant::now())))
    }

    fn since(&self) -> Instant {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn again(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
    }

    /// The answer of `work`, with the request's time started again while it runs. `most` bounds
    /// that, so work that never ends is still a timeout.
    async fn keep<F: Future>(&self, work: F, most: Duration) -> F::Output {
        let mut work = pin!(work);
        let begun = Instant::now();
        while begun.elapsed() < most {
            self.again();
            if let Ok(done) = tokio::time::timeout(LOOK, &mut work).await {
                return done;
            }
        }
        work.await
    }

    /// `body`, starting the request's time again at every [`STEP`] read from it.
    pub(crate) fn watch(self, body: Body) -> Body {
        let mut step = 0;
        Body::new(body.map_frame(move |frame| {
            step += frame.data_ref().map_or(0, Bytes::len);
            if step >= STEP {
                step = 0;
                self.again();
            }
            frame
        }))
    }
}

/// The request body, capped by [`axum::extract::DefaultBodyLimit`] and rejected
/// with the typed document.
pub(crate) struct Payload(pub Bytes, Option<Arriving>);

impl Payload {
    /// Whether the body is JSON that names a staged upload.
    pub(crate) fn names_upload(&self) -> bool {
        serde_json::from_slice::<Map<String, Value>>(&self.0)
            .is_ok_and(|body| body.contains_key(STAGED_UPLOAD))
    }

    /// The answer of a create that copies a staged upload into the store, which takes as long as
    /// the disk or the bucket needs. It runs in a task of its own, so it ends the same way when
    /// the client no longer waits.
    pub(crate) async fn store_upload<F>(self, create: F) -> Response
    where
        F: Future<Output = Response> + Send + 'static,
    {
        let create = tokio::spawn(create);
        let done = match &self.1 {
            Some(arriving) => {
                let most = CLAIM_STALE.to_std().unwrap_or_default();
                arriving.keep(create, most).await
            }
            None => create.await,
        };
        done.unwrap_or_else(|_| crate::empty_internal_error())
    }
}

impl FromRequest<AppState> for Payload {
    type Rejection = Response;

    async fn from_request(request: Request, state: &AppState) -> Result<Self, Self::Rejection> {
        let arriving = request.extensions().get::<Arriving>().cloned();
        let request = watch_form(request, state).await;
        match Bytes::from_request(request, state).await {
            Ok(bytes) => Ok(Self(bytes, arriving)),
            Err(rejection) => Err(limit_error(rejection.status())),
        }
    }
}

/// A form carries a file, so a signed-in caller's may take the time its line needs.
async fn watch_form(request: Request, state: &AppState) -> Request {
    let is_form = request
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|value| value.as_bytes().starts_with(b"multipart/form-data"));
    if !is_form {
        return request;
    }
    let Some(arriving) = request.extensions().get::<Arriving>().cloned() else {
        return request;
    };
    match crate::actor_for(state, request.uri(), request.headers()).await {
        Ok(actor) if actor.user().is_some() => request.map(|body| arriving.watch(body)),
        _ => request,
    }
}

/// Answer 408 when a request runs past the configured timeout, counted from its start or from the
/// last [`STEP`] of an upload.
///
/// Dropping a read also stops its query, here and when the browser disconnects. A write is left to
/// end or roll back by itself ([`omeka_db::stop_reads_when_dropped`]).
pub(crate) async fn timeout_request(
    State(timeout): State<Duration>,
    mut request: Request,
    next: Next,
) -> Response {
    let arriving = Arriving::now();
    request.extensions_mut().insert(arriving.clone());
    let reads = matches!(*request.method(), Method::GET | Method::HEAD);
    let mut answer = pin!(async move {
        if reads {
            omeka_db::stop_reads_when_dropped(next.run(request)).await
        } else {
            next.run(request).await
        }
    });
    let mut since = arriving.since();
    loop {
        let left = timeout.saturating_sub(since.elapsed());
        if let Ok(response) = tokio::time::timeout(left, &mut answer).await {
            return response;
        }
        let latest = arriving.since();
        if latest == since {
            return error_document(StatusCode::REQUEST_TIMEOUT, messages::REQUEST_TIMEOUT);
        }
        since = latest;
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

    use super::*;
    use axum::Router;
    use axum::routing::get;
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

    #[tokio::test]
    async fn work_that_never_ends_gets_more_time_but_not_for_ever() {
        const MOST: Duration = Duration::from_secs(1);
        let app = Router::new()
            .route(
                "/stuck",
                get(|request: Request| async move {
                    let arriving = request.extensions().get::<Arriving>().unwrap().clone();
                    arriving.keep(std::future::pending::<()>(), MOST).await;
                }),
            )
            .layer(axum::middleware::from_fn_with_state(
                MOST / 2,
                timeout_request,
            ));
        let begun = Instant::now();
        let request = Request::builder().uri("/stuck").body(Body::empty());
        let answer = app.oneshot(request.unwrap()).await.unwrap();
        assert_eq!(answer.status(), StatusCode::REQUEST_TIMEOUT);
        assert!(begun.elapsed() >= MOST);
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
                    let read = sqlx::query(sqlx::AssertSqlSafe(sql))
                        .bind(ENDLESS)
                        .fetch_one(&read);
                    read.await.unwrap();
                })
                .post(|| async move {
                    let sql = format!("INSERT INTO counted {COUNT} SELECT count(*) FROM c");
                    let mut conn = write.acquire().await.unwrap();
                    begun.notify_one();
                    let write = sqlx::query(sqlx::AssertSqlSafe(sql))
                        .bind(SECONDS)
                        .execute(&mut *conn);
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
