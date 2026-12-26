//! An installation on a new MySQL or MariaDB database, its server in process, and the import
//! requests of the tests that need one. `ROMEKA_MYSQL_URL` names the server (no database).

#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::import_site::{col, rule, sheet_plan, v2_plan, write};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::header::{CONTENT_TYPE, COOKIE, ORIGIN, SET_COOKIE};
use axum::http::{Request, StatusCode};
use omeka_api::import::archive::ArchiveRoots;
use omeka_api::jsonld::BaseUrl;
use omeka_cli::commands::install::{InstallOptions, run as install};
use omeka_cli::jobs::{JobEnv, Runner};
use omeka_db::ids::JobId;
use omeka_db::{DbPool, Location};
use omeka_media::store::{FileStore, Store};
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

pub struct Site {
    app: Router,
    /// Connections of the test's own.
    pub pool: MySqlPool,
    cookie: String,
    pub archive: PathBuf,
    /// What the server has: its connections and its files.
    pub served: DbPool,
    pub store: Arc<dyn Store>,
    dir: tempfile::TempDir,
    admin: MySqlPool,
    name: String,
}

impl Site {
    /// An installation on a new database, or nothing without a server.
    pub async fn new(test: &str) -> Option<Self> {
        Self::behind(test, |url| url).await
    }

    /// The same, whose server reaches the database at the URL that `through` answers.
    pub async fn behind(test: &str, through: impl FnOnce(String) -> String) -> Option<Self> {
        let Ok(base) = std::env::var("ROMEKA_MYSQL_URL") else {
            println!("SKIP {test}: ROMEKA_MYSQL_URL is not set");
            return None;
        };
        let name = format!("romeka_beside_{}_{test}", std::process::id());
        let DbPool::MySql(admin) = Location::parse(&base).open().await.unwrap() else {
            panic!("ROMEKA_MYSQL_URL must be a mysql:// URL");
        };
        let made = format!("CREATE DATABASE `{name}` CHARACTER SET utf8mb4");
        sqlx::query(sqlx::AssertSqlSafe(made))
            .execute(&admin)
            .await
            .unwrap();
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
        let DbPool::MySql(rows) = database.open().await.unwrap() else {
            unreachable!("a mysql:// URL");
        };
        let pool = Location::parse(&through(url)).open().await.unwrap();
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
        let store = env.store.clone();
        let services = Services::new(store.clone()).with_jobs(Arc::new(InProcess {
            pool: pool.clone(),
            env,
        }));
        let mut site = Self {
            app: omeka_server::build_router_with_services(pool.clone(), &config, services),
            pool: rows,
            cookie: String::new(),
            archive,
            served: pool,
            store,
            dir,
            admin,
            name,
        };
        let who = json!({ "email": EMAIL, "password": PASSWORD });
        site.cookie = site.ask("POST", "/api/login", who).await.1;
        Some(site)
    }

    pub async fn drop(self) {
        let gone = format!("DROP DATABASE `{}`", self.name);
        self.pool.close().await;
        self.served.close().await;
        sqlx::query(sqlx::AssertSqlSafe(gone))
            .execute(&self.admin)
            .await
            .unwrap();
    }

    /// The status, the text and the cookie of an answer.
    pub async fn raw(
        &self,
        method: &str,
        path: &str,
        kind: &str,
        body: Vec<u8>,
    ) -> (StatusCode, String, String) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(ORIGIN, HOST)
            .header(CONTENT_TYPE, kind)
            .header(COOKIE, &self.cookie)
            .body(Body::from(body))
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
        (status, text, cookie.unwrap_or_default())
    }

    /// The answer, and the cookie it sets.
    async fn ask(&self, method: &str, path: &str, body: Value) -> (Value, String) {
        let body = body.to_string().into_bytes();
        let (status, text, cookie) = self.raw(method, path, "application/json", body).await;
        assert!(status.is_success(), "{method} {path}: {status} {text}");
        (serde_json::from_str(&text).unwrap_or(Value::Null), cookie)
    }

    pub async fn send(&self, method: &str, path: &str, body: Value) -> Value {
        self.ask(method, path, body).await.0
    }

    pub async fn get(&self, path: &str) -> Value {
        self.send("GET", path, Value::Null).await
    }

    /// Wait until no job works on the run or import at `path`, and answer it.
    pub async fn settled(&self, path: &str) -> Value {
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

    pub async fn title(&self, item: u64) -> Value {
        self.get(&format!("/api/items/{item}")).await["o:title"].clone()
    }

    /// A draft that gives each letter the title its register holds, ready to run. Answers its id
    /// and the body that runs it.
    pub async fn draft(&self, action: Option<&str>, title: &str) -> (u64, Value) {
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
