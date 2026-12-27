//! Structural router tests: routing, method handling, the error shapes, and
//! the endpoints that answer without rows.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use axum::http::{StatusCode, header};
use common::{empty_router, get, header as header_value, json_request, request, send};
use omeka_server::JSONLD_CONTENT_TYPE;

#[tokio::test]
async fn health_is_200() {
    let answer = send(empty_router().await, request("GET", "/health")).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.body, r#"{"status":"ok"}"#);
    assert_eq!(
        header_value(&answer, "content-type"),
        Some("application/json")
    );
}

#[tokio::test]
async fn get_items_on_an_empty_database_is_an_empty_list() {
    let answer = send(empty_router().await, get("/api/items", false)).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.json(), serde_json::json!([]));
    assert_eq!(
        header_value(&answer, "content-type"),
        Some(JSONLD_CONTENT_TYPE)
    );
    assert_eq!(header_value(&answer, "omeka-s-total-results"), Some("0"));
    assert_eq!(
        header_value(&answer, "link"),
        Some(
            "<http://localhost/api/items?sort_by_default=&sort_order_default=&sort_by=id&sort_order=asc&page=1>; rel=\"first\""
        )
    );
    assert_eq!(
        header_value(&answer, "omeka-s-version"),
        Some("4.3.0-alpha")
    );
}

/// `DELETE` on a member reaches the delete handler. An anonymous caller has no
/// `delete` grant on `UserAdapter`, so the answer is the adapter refusal rather
/// than the 501 a resource with no handler still gives.
#[tokio::test]
async fn delete_on_a_member_reaches_the_delete_handler() {
    let answer = send(empty_router().await, request("DELETE", "/api/users/2")).await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    assert_eq!(
        answer.body,
        r#"{"errors":{"error":"Permission denied for the current user to delete the Omeka\\Api\\Adapter\\UserAdapter resource."}}"#
    );
}

#[tokio::test]
async fn a_request_no_route_serves_is_refused_in_the_error_shape() {
    for (case, request, status, allow, body, is_json_ld) in [
        (
            "an unknown resource",
            request("POST", "/api/nonsense"),
            StatusCode::NOT_FOUND,
            None,
            Some(r#"{"errors":{"error":"The API does not support the \"nonsense\" resource."}}"#),
            true,
        ),
        (
            "PUT on a collection",
            request("PUT", "/api/items"),
            StatusCode::METHOD_NOT_ALLOWED,
            Some("GET, POST"),
            None,
            true,
        ),
        (
            "HEAD on a member",
            request("HEAD", "/api/items/1"),
            StatusCode::METHOD_NOT_ALLOWED,
            Some("GET, POST, PUT, PATCH, DELETE"),
            None,
            false,
        ),
        // Laminas maps POST with an identifier to create. An anonymous caller has no create
        // grant, so the call reaches the create path and is denied.
        (
            "POST on a member",
            json_request("POST", "/api/media/5", "{}"),
            StatusCode::FORBIDDEN,
            None,
            Some(
                r#"{"errors":{"error":"Permission denied for the current user to create the Omeka\\Api\\Adapter\\MediaAdapter resource."}}"#,
            ),
            false,
        ),
        (
            "POST without a JSON content type",
            request("POST", "/api/items"),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            None,
            Some(
                r#"{"errors":{"error":"Invalid Content-Type header. Expecting \"application/json\", got \"none\"."}}"#,
            ),
            false,
        ),
        (
            "a path outside the routes",
            request("GET", "/nonsense"),
            StatusCode::NOT_FOUND,
            None,
            Some(r#"{"errors":{"error":"Not Found"}}"#),
            true,
        ),
    ] {
        let answer = send(empty_router().await, request).await;
        assert_eq!(answer.status, status, "{case}");
        if let Some(allow) = allow {
            assert_eq!(answer.headers.get(header::ALLOW).unwrap(), allow, "{case}");
        }
        if let Some(body) = body {
            assert_eq!(answer.body, body, "{case}");
        }
        if is_json_ld {
            assert_eq!(
                header_value(&answer, "content-type"),
                Some(JSONLD_CONTENT_TYPE),
                "{case}"
            );
        }
    }
}

#[tokio::test]
async fn api_root_lists_every_registered_resource() {
    let answer = send(empty_router().await, get("/api", false)).await;
    assert_eq!(answer.status, StatusCode::OK);
    let documents = answer.json();
    let documents = documents.as_array().unwrap();
    assert_eq!(documents.len(), omeka_api::adapters::ADAPTERS.len());
    assert_eq!(documents[0]["o:id"], "api_resources");
    assert_eq!(
        documents[0]["@id"],
        "http://localhost/api/api_resources/api_resources"
    );
    assert_eq!(documents[0]["@type"], "o:ApiResource");
}

#[tokio::test]
async fn api_context_is_the_context_document() {
    let answer = send(empty_router().await, get("/api-context", false)).await;
    assert_eq!(answer.status, StatusCode::OK);
    let document = answer.json();
    assert_eq!(document["@context"]["o"], "http://omeka.org/s/vocabs/o#");
    assert_eq!(
        document["@context"]["o-time"],
        "http://www.w3.org/2006/time#"
    );
}

#[tokio::test]
async fn anonymous_users_search_is_permission_denied() {
    let answer = send(empty_router().await, get("/api/users", false)).await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    assert_eq!(
        answer.body,
        r#"{"errors":{"error":"Permission denied for the current user to search the Omeka\\Api\\Adapter\\UserAdapter resource."}}"#
    );
}

#[tokio::test]
async fn a_key_that_does_not_verify_stays_anonymous() {
    let answer = send(
        empty_router().await,
        request(
            "GET",
            "/api/users?key_identity=0123456789abcdef0123456789abcdef&key_credential=wrong",
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
}

/// Upstream's admin lives under `/admin`, so an old bookmark lands there. The
/// SPA here is served at the root and its assets are relative, so `/admin/`
/// would load a blank shell; both spellings send the browser to the root.
#[tokio::test]
async fn admin_path_redirects_to_the_root() {
    for path in ["/admin", "/admin/"] {
        let answer = send(empty_router().await, request("GET", path)).await;
        assert_eq!(answer.status, StatusCode::FOUND, "{path}");
        assert_eq!(
            header_value(&answer, "location"),
            Some("http://localhost/"),
            "{path}"
        );
    }
    let deeper = send(empty_router().await, request("GET", "/admin/items")).await;
    assert_eq!(deeper.status, StatusCode::NOT_FOUND);
}
