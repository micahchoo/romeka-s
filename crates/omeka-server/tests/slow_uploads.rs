//! An upload on a slow line: the request timeout starts again while the file of
//! a signed-in caller keeps arriving.
//!
//! The timeout is one second here and the bodies take longer than that, in
//! steps far shorter than it, so the times keep their order on a busy machine.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{Request, StatusCode};
use common::{append_key, login_cookie, multipart_asset_request, seeded_pool, send};
use futures_util::stream;
use http_body_util::BodyExt;
use omeka_api::jsonld::BaseUrl;
use omeka_db::repos::UserRepo;
use omeka_db::rows::NewUser;
use omeka_media::store::FileStore;
use omeka_server::{Config, Services};

const TIMEOUT: Duration = Duration::from_secs(1);
/// The bytes that arrive at once, and how often.
const PIECE: usize = 64 * 1024;
const EVERY: Duration = Duration::from_millis(200);
/// Ten pieces take twice the timeout.
const PIECES: usize = 10;

const ORIGIN: &str = "http://localhost";
const EMAIL: &str = "made-up@example.org";
const PASSWORD: &str = "made-up-password";

async fn server(files: &std::path::Path) -> Router {
    let (pool, _) = seeded_pool().await;
    UserRepo::new(&pool)
        .create(&NewUser {
            email: EMAIL.to_string(),
            name: "Made up".to_string(),
            password_hash: Some(bcrypt::hash(PASSWORD, 4).unwrap()),
            role: "editor".to_string(),
            is_active: true,
            created: None,
        })
        .await
        .unwrap();
    let config = Config {
        base_url: BaseUrl::parse(ORIGIN).unwrap(),
        request_timeout: TIMEOUT,
        ..Config::default()
    };
    let store = FileStore::new(files, omeka_server::FILES_URI);
    omeka_server::build_router_with_services(
        pool,
        &config,
        Services::new(std::sync::Arc::new(store)),
    )
}

/// `bytes`, `piece` of them every [`EVERY`]. With `stall` the line then goes silent.
fn slow(bytes: Vec<u8>, piece: usize, stall: bool) -> Body {
    Body::from_stream(stream::unfold(
        Bytes::from(bytes),
        move |mut left| async move {
            if left.is_empty() {
                if stall {
                    std::future::pending::<()>().await;
                }
                return None;
            }
            tokio::time::sleep(EVERY).await;
            let next = left.split_to(piece.min(left.len()));
            Some((Ok::<_, std::io::Error>(next), left))
        },
    ))
}

/// Start an upload of `length` bytes and answer its path.
async fn create(app: &Router, length: usize) -> String {
    let request = Request::post(append_key("/api/romeka/uploads"))
        .header("tus-resumable", "1.0.0")
        .header("upload-length", length)
        .header("upload-metadata", "filename YS50eHQ=")
        .body(Body::empty())
        .unwrap();
    let made = send(app.clone(), request).await;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.body);
    made.headers["location"].to_str().unwrap().to_string()
}

async fn patch(app: &Router, upload: &str, offset: usize, body: Body) -> common::Answer {
    let request = Request::patch(append_key(upload))
        .header("tus-resumable", "1.0.0")
        .header("content-type", "application/offset+octet-stream")
        .header("upload-offset", offset)
        .body(body)
        .unwrap();
    send(app.clone(), request).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chunk_that_keeps_arriving_outlives_the_request_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let app = server(dir.path()).await;
    let length = PIECE * PIECES;
    let upload = create(&app, length).await;
    let answer = patch(&app, &upload, 0, slow(vec![b'x'; length], PIECE, false)).await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT, "{}", answer.body);
    assert_eq!(answer.headers["upload-offset"], length.to_string());
}

/// A picture for the assets, sent slowly to `uri` with `cookie`.
async fn slow_form(app: &Router, uri: &str, cookie: Option<&str>) -> common::Answer {
    let mut picture = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01".to_vec();
    picture.resize(PIECE * PIECES, 0);
    let form = multipart_asset_request(uri, "a.png", &picture, r#"{"o:name":"A"}"#);
    let (head, body) = form.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes().to_vec();
    let mut request = Request::from_parts(head, slow(bytes, PIECE, false));
    if let Some(cookie) = cookie {
        with_session(&mut request, cookie);
    }
    send(app.clone(), request).await
}

fn with_session(request: &mut Request<Body>, cookie: &str) {
    let headers = request.headers_mut();
    headers.insert("cookie", cookie.parse().unwrap());
    headers.insert("origin", ORIGIN.parse().unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_form_that_keeps_arriving_outlives_the_request_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let app = server(dir.path()).await;
    let session = login_cookie(app.clone(), EMAIL, PASSWORD).await;
    let with_key = append_key("/api/assets");
    let (key, session) = tokio::join!(
        slow_form(&app, &with_key, None),
        slow_form(&app, "/api/assets", Some(&session)),
    );
    for (who, answer) in [("an API key", key), ("a session", session)] {
        assert_eq!(answer.status, StatusCode::OK, "{who}: {}", answer.body);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_signed_in_caller_gets_more_time_for_a_form() {
    let dir = tempfile::tempdir().unwrap();
    let app = server(dir.path()).await;
    let session = login_cookie(app.clone(), EMAIL, PASSWORD).await;
    let mut logout = Request::post("/api/logout").body(Body::empty()).unwrap();
    with_session(&mut logout, &session);
    let ended = send(app.clone(), logout).await;
    assert_eq!(ended.status, StatusCode::NO_CONTENT, "{}", ended.body);
    let (nobody, signed_out) = tokio::join!(
        slow_form(&app, "/api/assets", None),
        slow_form(&app, "/api/assets", Some(&session)),
    );
    for (who, answer) in [("nobody", nobody), ("a signed-out caller", signed_out)] {
        assert_eq!(answer.status, StatusCode::REQUEST_TIMEOUT, "{who}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_line_that_goes_silent_or_nearly_so_is_408() {
    let dir = tempfile::tempdir().unwrap();
    let app = server(dir.path()).await;
    let length = PIECE * PIECES;
    let send = async |body| {
        let upload = create(&app, length).await;
        tokio::time::timeout(TIMEOUT * 10, patch(&app, &upload, 0, body)).await
    };
    let (silent, nearly) = tokio::join!(
        send(slow(vec![b'x'; PIECE], PIECE, true)),
        send(slow(vec![b'x'; length], 16, false)),
    );
    for (what, answer) in [("goes silent", silent), ("is nearly silent", nearly)] {
        let answer = answer.unwrap_or_else(|_| panic!("a line that {what} got no answer"));
        assert_eq!(answer.status, StatusCode::REQUEST_TIMEOUT, "{what}");
    }
}
