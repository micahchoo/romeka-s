//! Two people open one record, and the second save is from the copy before the first
//! (`omeka_api::revision`). SQLite, or MySQL and MariaDB with `ROMEKA_MYSQL_URL`
//! (`common/engine.rs`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use axum::Router;
use axum::http::StatusCode;
use common::{AUTHOR_KEY, Seed, append_key, json_request, request, seeded_engine_pool, send};
use omeka_db::{DbPool, with_db};
use serde_json::{Value, json};

const READ: &str = "romeka_revision";
const REPLACES: &str = "romeka_replaces";

struct Office {
    pool: DbPool,
    app: Router,
    seed: Seed,
}

impl Office {
    /// Two people who may save everything: "Admin" and "Author".
    async fn open() -> Self {
        let (pool, seed) = seeded_engine_pool().await;
        let author = common::author(&pool).await;
        let office = Self {
            app: common::router(pool.clone()),
            pool,
            seed,
        };
        office
            .run(&format!(
                "UPDATE user SET role = 'global_admin' WHERE id = {}",
                author.0
            ))
            .await;
        office
    }

    async fn run(&self, sql: &str) {
        with_db!(&self.pool, |db| sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(db)
            .await
            .map(|_| ()))
        .unwrap();
    }

    async fn read(&self, path: &str) -> Value {
        let answer = send(self.app.clone(), request("GET", &append_key(path))).await;
        assert_eq!(answer.status, StatusCode::OK, "{path}: {}", answer.body);
        answer.json()
    }

    /// A save by Admin.
    async fn save(&self, method: &str, path: &str, body: &Value) -> (StatusCode, Value) {
        let request = json_request(method, &append_key(path), &body.to_string());
        let answer = send(self.app.clone(), request).await;
        (answer.status, answer.json())
    }

    /// A save by Author.
    async fn save_other(&self, method: &str, path: &str, body: &Value) -> (StatusCode, Value) {
        let request = json_request(method, &format!("{path}?{AUTHOR_KEY}"), &body.to_string());
        let answer = send(self.app.clone(), request).await;
        (answer.status, answer.json())
    }

    /// Both open `path`. Author saves `theirs`, then Admin saves `mine` from the old copy, is
    /// refused, and saves it again over what the refusal names. Answers the stored record after
    /// the refusal, and after the second try.
    async fn both_save(&self, path: &str, theirs: Value, mine: Value) -> [Value; 2] {
        let opened = self.read(path).await;
        let claim = &opened[READ];
        assert!(claim.is_string(), "{path} has a revision: {opened}");
        let with = |body: &Value, claim: &Value| {
            let mut body = body.clone();
            body[REPLACES] = claim.clone();
            body
        };

        let (status, answer) = self.save_other("PATCH", path, &with(&theirs, claim)).await;
        assert_eq!(status, StatusCode::OK, "{path}: {answer}");
        assert_ne!(&answer[READ], claim, "{path}");

        let (status, refused) = self.save("PATCH", path, &with(&mine, claim)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{path}: {refused}");
        let refused = &refused["errors"];
        assert_eq!(refused["o:user"]["o:name"], "Author", "{path}: {refused}");
        assert!(refused["o:modified"]["@value"].is_string(), "{refused}");
        let kept = self.read(path).await;
        assert_eq!(kept[READ], answer[READ], "{path}");

        let (status, answer) = self.save("PATCH", path, &with(&mine, &refused[READ])).await;
        assert_eq!(status, StatusCode::OK, "{path}: {answer}");
        // The answer's revision is good for the next save of the same form.
        let (status, answer) = self.save("PATCH", path, &with(&mine, &answer[READ])).await;
        assert_eq!(status, StatusCode::OK, "{path}: {answer}");
        [kept, self.read(path).await]
    }
}

#[tokio::test]
async fn an_item_saved_since_is_kept() {
    let office = Office::open().await;
    let path = format!("/api/items/{}", office.seed.item.0);
    let [kept, saved] = office
        .both_save(
            &path,
            json!({"o:is_public": false}),
            json!({"o:is_public": true}),
        )
        .await;
    assert_eq!(kept["o:is_public"], false);
    assert_eq!(saved["o:is_public"], true);
}

#[tokio::test]
async fn an_item_set_saved_since_is_kept() {
    let office = Office::open().await;
    let path = format!("/api/item_sets/{}", office.seed.item_set.0);
    let [kept, saved] = office
        .both_save(
            &path,
            json!({"o:is_open": false}),
            json!({"o:is_open": true}),
        )
        .await;
    assert_eq!(kept["o:is_open"], false);
    assert_eq!(saved["o:is_open"], true);
}

#[tokio::test]
async fn a_media_saved_since_is_kept() {
    let office = Office::open().await;
    let path = format!("/api/media/{}", office.seed.media.0);
    let [kept, saved] = office
        .both_save(
            &path,
            json!({"o:alt_text": "theirs"}),
            json!({"o:alt_text": "mine"}),
        )
        .await;
    assert_eq!(kept["o:alt_text"], "theirs");
    assert_eq!(saved["o:alt_text"], "mine");
}

#[tokio::test]
async fn a_site_saved_since_is_kept() {
    let office = Office::open().await;
    let path = format!("/api/sites/{}", office.seed.site);
    let [kept, saved] = office
        .both_save(
            &path,
            json!({"o:title": "Theirs"}),
            json!({"o:title": "Mine"}),
        )
        .await;
    assert_eq!(kept["o:title"], "Theirs");
    assert_eq!(saved["o:title"], "Mine");
}

/// All of it happens within a second or two, which the date of a page does not tell apart.
#[tokio::test]
async fn a_page_saved_since_is_kept() {
    let office = Office::open().await;
    let new = json!({"o:site": {"o:id": office.seed.site}, "o:title": "About", "o:slug": "about"});
    let (status, page) = office.save("POST", "/api/site_pages", &new).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let path = format!("/api/site_pages/{}", page["o:id"]);
    let [kept, saved] = office
        .both_save(
            &path,
            json!({"o:title": "Theirs"}),
            json!({"o:title": "Mine"}),
        )
        .await;
    assert_eq!(kept["o:title"], "Theirs");
    assert_eq!(saved["o:title"], "Mine");
}

/// A script reads a document once, and sends the whole of it back after each change.
#[tokio::test]
async fn a_whole_document_sent_back_twice_is_stored_twice() {
    let office = Office::open().await;
    let path = format!("/api/items/{}", office.seed.item.0);
    let mut document = office.read(&path).await;
    for public in [false, true] {
        document["o:is_public"] = json!(public);
        let (status, answer) = office.save("PUT", &path, &document).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(office.read(&path).await["o:is_public"], public);
    }
}

/// Omeka S, a bulk change and an import do not count, and set the date. Nobody is named for them.
#[tokio::test]
async fn an_item_changed_by_another_program_is_kept() {
    let office = Office::open().await;
    let id = office.seed.item.0;
    let path = format!("/api/items/{id}");
    let opened = office.read(&path).await;
    let mut mine = json!({"o:is_public": true, REPLACES: opened[READ]});
    let (status, answer) = office.save("PATCH", &path, &mine).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    mine[REPLACES] = answer[READ].clone();
    office
        .run(&format!(
            "UPDATE resource SET is_public = 0, modified = '2031-05-06 07:08:09' WHERE id = {id}"
        ))
        .await;

    let (status, refused) = office.save("PATCH", &path, &mine).await;

    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    let refused = &refused["errors"];
    assert_eq!(refused["o:user"], Value::Null);
    assert_eq!(refused["o:modified"]["@value"], "2031-05-06T07:08:09+00:00");
    assert_eq!(office.read(&path).await["o:is_public"], false);
}

#[tokio::test]
async fn a_text_that_is_no_revision_is_a_validation_error() {
    let office = Office::open().await;
    let path = format!("/api/items/{}", office.seed.item.0);
    for wrong in [json!("today"), json!(7), json!({})] {
        let (status, answer) = office
            .save(
                "PATCH",
                &path,
                &json!({"o:is_public": false, REPLACES: wrong}),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{answer}");
        assert!(answer["errors"][REPLACES].is_array(), "{answer}");
    }
    assert_eq!(office.read(&path).await["o:is_public"], true);
}

/// Only a save needs the revision, so only the read a form opens with carries it.
#[tokio::test]
async fn a_visitor_and_a_list_get_the_document_without_a_revision() {
    let office = Office::open().await;
    let path = format!("/api/items/{}", office.seed.item.0);
    let visited = send(office.app.clone(), request("GET", &path)).await;
    assert_eq!(visited.status, StatusCode::OK);
    assert_eq!(visited.json()[READ], Value::Null);
    let list = office.read("/api/items").await;
    assert!(list[0]["o:id"].is_number());
    assert_eq!(list[0][READ], Value::Null);
}
