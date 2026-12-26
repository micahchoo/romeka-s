//! An import and its undo while other people save the same records.
//!
//! MySQL and MariaDB end one of two writes that wait for each other. Each test makes that happen
//! to the run: another write holds the search row of a record, and asks for the record once the
//! run has it. SQLite has one writer at a time, so these run only when `ROMEKA_MYSQL_URL` names a
//! server (no database); they print `SKIP` otherwise.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod import_site;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::Request;
use axum::http::header::{CONTENT_TYPE, COOKIE, ORIGIN, SET_COOKIE};
use import_site::{col, jpeg, rule, sheet_plan, v2_plan, write};
use omeka_api::import::archive::ArchiveRoots;
use omeka_api::jsonld::BaseUrl;
use omeka_cli::commands::install::{InstallOptions, run as install};
use omeka_cli::jobs::{JobEnv, Runner};
use omeka_db::ids::JobId;
use omeka_db::{DbPool, Location};
use omeka_media::store::FileStore;
use omeka_server::{Config, DispatchError, JobDispatch, Services};
use serde_json::{Value, json};
use sqlx::MySqlPool;
use tower::ServiceExt;

const HOST: &str = "http://localhost";
const EMAIL: &str = "admin@example.org";
const PASSWORD: &str = "a long test password";
const PATTERN: &str = r"^(?<set>[^/]+)/(?<identifier>letter-\d+)_(?<part>[a-z]+)\.jpg$";

/// Runs each job on the test's runtime.
struct InProcess {
    pool: DbPool,
    env: JobEnv,
}

impl JobDispatch for InProcess {
    fn start(&self, job: JobId) -> Result<(), DispatchError> {
        let (pool, env) = (self.pool.clone(), self.env.clone());
        tokio::spawn(async move { Runner::with_env(&pool, env).run(job).await });
        Ok(())
    }
}

struct Site {
    app: Router,
    pool: MySqlPool,
    cookie: String,
    archive: PathBuf,
    _dir: tempfile::TempDir,
    server: MySqlPool,
    name: String,
}

impl Site {
    /// An installation on a new database, or nothing without a server.
    async fn new(test: &str) -> Option<Self> {
        let Ok(base) = std::env::var("ROMEKA_MYSQL_URL") else {
            println!("SKIP {test}: ROMEKA_MYSQL_URL is not set");
            return None;
        };
        let name = format!("romeka_beside_{}_{test}", std::process::id());
        let DbPool::MySql(server) = Location::parse(&base).open().await.unwrap() else {
            panic!("ROMEKA_MYSQL_URL must be a mysql:// URL");
        };
        let made = format!("CREATE DATABASE `{name}` CHARACTER SET utf8mb4");
        sqlx::query(&made).execute(&server).await.unwrap();
        let (address, query) = base.split_once('?').unwrap_or((base.as_str(), ""));
        let url = format!("{}/{name}?{query}", address.trim_end_matches('/'));
        let database = Location::parse(&url);
        install(&InstallOptions {
            database: database.clone(),
            email: EMAIL.to_string(),
            name: "Admin".to_string(),
            password: PASSWORD.to_string(),
            title: "Test".to_string(),
            time_zone: "UTC".to_string(),
            locale: "en".to_string(),
        })
        .await
        .unwrap();
        let pool = database.open().await.unwrap();
        let DbPool::MySql(rows) = pool.clone() else {
            unreachable!("a mysql:// URL");
        };
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().canonicalize().unwrap().join("archive");
        std::fs::create_dir_all(&archive).unwrap();
        let roots = ArchiveRoots::new([("archive".to_string(), archive.clone())]).unwrap();
        let config = Config {
            base_url: BaseUrl::parse(HOST).unwrap(),
            archive_roots: roots.clone(),
            ..Config::default()
        };
        let env = JobEnv {
            store: Arc::new(FileStore::new(dir.path().join("files"), "/files")),
            base_url: BaseUrl::parse(HOST).unwrap(),
            archive_roots: roots,
            jobs: None,
        };
        let services = Services::new(env.store.clone()).with_jobs(Arc::new(InProcess {
            pool: pool.clone(),
            env,
        }));
        let mut site = Self {
            app: omeka_server::build_router_with_services(pool, &config, services),
            pool: rows,
            cookie: String::new(),
            archive,
            _dir: dir,
            server,
            name,
        };
        let who = json!({ "email": EMAIL, "password": PASSWORD });
        site.cookie = site.ask("POST", "/api/login", who).await.1;
        Some(site)
    }

    async fn drop(self) {
        let gone = format!("DROP DATABASE `{}`", self.name);
        self.pool.close().await;
        sqlx::query(&gone).execute(&self.server).await.unwrap();
    }

    /// The answer, and the cookie it sets.
    async fn ask(&self, method: &str, path: &str, body: Value) -> (Value, String) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(ORIGIN, HOST)
            .header(CONTENT_TYPE, "application/json")
            .header(COOKIE, &self.cookie)
            .body(Body::from(body.to_string()))
            .unwrap();
        let from = ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 1)));
        request.extensions_mut().insert(from);
        let answer = self.app.clone().oneshot(request).await.unwrap();
        let status = answer.status();
        let cookie = answer.headers().get(SET_COOKIE).map(|set| {
            let set = set.to_str().unwrap();
            set.split(';').next().unwrap().to_string()
        });
        let body = to_bytes(answer.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8_lossy(&body).into_owned();
        assert!(status.is_success(), "{method} {path}: {status} {text}");
        let body = serde_json::from_str(&text).unwrap_or(Value::Null);
        (body, cookie.unwrap_or_default())
    }

    async fn send(&self, method: &str, path: &str, body: Value) -> Value {
        self.ask(method, path, body).await.0
    }

    async fn get(&self, path: &str) -> Value {
        self.send("GET", path, Value::Null).await
    }

    /// Wait until no job works on the run or import at `path`, and answer it.
    async fn settled(&self, path: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let row = self.get(path).await;
            let live = ["queued", "running", "stopping", "undoing", "undo_stopping"];
            if !live.contains(&row["status"].as_str().unwrap()) {
                return row;
            }
            assert!(Instant::now() < deadline, "{path} stayed {}", row["status"]);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Start a job at `path` and let its write of `item` meet another one that it loses to.
    async fn loses(&self, item: u64, path: &str, body: Value) {
        let mut other = self.pool.begin().await.unwrap();
        // The server ends the write that has changed the fewest rows.
        for row in 0..300 {
            sqlx::query("INSERT INTO session (id, modified, data) VALUES (?, 0, '')")
                .bind(format!("{path} {row}"))
                .execute(&mut *other)
                .await
                .unwrap();
        }
        let search =
            "SELECT id FROM fulltext_search WHERE id = ? AND resource = 'items' FOR UPDATE";
        let held = sqlx::query(search).bind(item).fetch_all(&mut *other).await;
        assert_eq!(held.unwrap().len(), 1);
        self.send("POST", path, body).await;
        let deadline = Instant::now() + Duration::from_secs(30);
        let free = "SELECT id FROM resource WHERE id = ? FOR UPDATE SKIP LOCKED";
        while let [_] = &sqlx::query(free)
            .bind(item)
            .fetch_all(&self.pool)
            .await
            .unwrap()[..]
        {
            assert!(Instant::now() < deadline, "the run never took the item");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        sqlx::query("SELECT id FROM resource WHERE id = ? FOR UPDATE")
            .bind(item)
            .execute(&mut *other)
            .await
            .expect("the run is the one that loses");
        other.commit().await.unwrap();
    }

    async fn title(&self, item: u64) -> Value {
        self.get(&format!("/api/items/{item}")).await["o:title"].clone()
    }

    /// A draft that gives each letter the title its register holds, ready to run. Answers its id
    /// and the body that runs it.
    async fn draft(&self, action: Option<&str>, title: &str) -> (u64, Value) {
        let register = format!("Id,Title\nletter-1,{title}\n");
        write(&self.archive, "register.csv", register.as_bytes());
        let folder = json!({ "kind": "folder", "id": "s1", "root": "archive", "path": "" });
        let draft = json!({ "sources": [folder] });
        let draft = self.send("POST", "/api/romeka/imports", draft).await;
        let id = draft["id"].as_u64().unwrap();
        let mut plan = v2_plan(&draft["plan"]["sources"]);
        plan["grouping"]["pattern"] = json!(PATTERN);
        plan["sheets"] = json!([sheet_plan("register", &["Id", "Title"])]);
        plan["sheets"][0]["join"] = json!({
            "on": "identifier", "column": { "index": 0, "header": "Id" },
            "normalize": { "caseFold": false, "leadingZeros": false, "separators": false }
        });
        plan["slots"]["item"]["dcterms:title"] =
            rule(json!([col("register", 1, "Title")]), "first");
        if let Some(action) = action {
            plan["action"]["action"] = json!(action);
            plan["action"]["match"]["item"]["scope"] = json!("all");
        }
        let path = format!("/api/romeka/imports/{id}");
        let saved = json!({ "plan": plan, "revision": draft["revision"] });
        self.send("PUT", &path, saved).await;
        self.send("POST", &format!("{path}/scan"), Value::Null)
            .await;
        let check = json!({ "include": ["check"] });
        let check = self.send("POST", &format!("{path}/preview"), check).await;
        assert_eq!(check["check"]["canRun"], true, "{check}");
        (id, json!({ "digest": check["check"]["digest"] }))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_import_and_its_undo_go_on() {
    let Some(site) = Site::new("import").await else {
        return;
    };
    write(&site.archive, "Letters/letter-1_front.jpg", &jpeg());
    let (id, go) = site.draft(None, "First").await;
    let path = format!("/api/romeka/imports/{id}");
    site.send("POST", &format!("{path}/run"), go).await;
    let made = site.settled(&path).await;
    assert_eq!(made["status"], "done", "{made}");
    let item = site.get("/api/items").await[0]["o:id"].as_u64().unwrap();
    assert_eq!(site.title(item).await, "First");

    let (id, go) = site.draft(Some("update"), "Second").await;
    let path = format!("/api/romeka/imports/{id}");
    site.loses(item, &format!("{path}/run"), go).await;
    let updated = site.settled(&path).await;
    assert_eq!(updated["status"], "done", "{updated}");
    assert_eq!(updated["summary"]["failures"], json!([]), "{updated}");
    assert_eq!(site.title(item).await, "Second");

    site.loses(item, &format!("{path}/undo"), json!({ "force": "all" }))
        .await;
    let undone = site.settled(&path).await;
    assert_eq!(undone["status"], "undone", "{undone}");
    assert_eq!(site.title(item).await, "First");
    site.drop().await;
}
