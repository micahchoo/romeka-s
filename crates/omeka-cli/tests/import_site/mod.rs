//! The import v2 run tests' shared ground: an installed database file, the
//! server's routes over a real socket, an archive root and a file store in a
//! tempdir, and the import jobs run by an in-process dispatcher through the
//! same `Runner` that `romeka job run` uses.

#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

use std::io::Read;
use std::net::SocketAddr;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use omeka_api::import::archive::ArchiveRoots;
use omeka_api::jsonld::BaseUrl;
use omeka_cli::commands::install::{InstallOptions, run as install};
use omeka_cli::jobs::{JobEnv, Runner};
use omeka_db::ids::{ImportId, JobId};
use omeka_db::repos::{
    ImportRepo, ImportResourceRepo, ItemFilter, ItemRepo, ItemSetFilter, ItemSetRepo, MediaFilter,
    MediaRepo, Paging,
};
use omeka_db::rows::{ImportResourceRow, ImportRow, ItemRow, ItemSetRow, MediaRow};
use omeka_media::store::{Access, FileStore, ListedFile, Spare, Store, StoreError};
use omeka_server::{Config, DispatchError, JobDispatch, Services};
use serde_json::{Map, Value, json};
use sqlx::SqlitePool;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::JoinHandle;

pub const PNG: &[u8] = include_bytes!("../fixtures/tiny.png");
const ORIGIN: &str = "http://localhost";

/// A real JPEG: the thumbnailer's square derivative of the PNG fixture.
pub fn jpeg() -> Vec<u8> {
    omeka_media::ImageThumbnailer::new()
        .derivative_bytes(PNG, Some("image/png"))
        .unwrap()
        .remove(0)
        .1
}

/// A real 4 by 4 grey TIFF, uncompressed: header, one IFD, then the pixels.
pub fn tiff() -> Vec<u8> {
    let (width, height) = (4u16, 4u16);
    let entries: [(u16, u16, u32); 8] = [
        (256, 3, u32::from(width)),
        (257, 3, u32::from(height)),
        (258, 3, 8),
        (259, 3, 1),
        (262, 3, 1),
        (273, 4, 0),
        (278, 3, u32::from(height)),
        (279, 4, u32::from(width) * u32::from(height)),
    ];
    let data_at = 8 + 2 + entries.len() as u32 * 12 + 4;
    let mut bytes = b"II*\0".to_vec();
    bytes.extend(8u32.to_le_bytes());
    bytes.extend((entries.len() as u16).to_le_bytes());
    for (tag, kind, value) in entries {
        bytes.extend(tag.to_le_bytes());
        bytes.extend(kind.to_le_bytes());
        bytes.extend(1u32.to_le_bytes());
        let value = if tag == 273 { data_at } else { value };
        if kind == 3 {
            bytes.extend((value as u16).to_le_bytes());
            bytes.extend([0, 0]);
        } else {
            bytes.extend(value.to_le_bytes());
        }
    }
    bytes.extend(0u32.to_le_bytes());
    bytes.extend((0..u32::from(width) * u32::from(height)).map(|n| (n * 16) as u8));
    bytes
}

/// A store that can be told to hold the n-th original it is given, as a
/// worker killed in the middle of a file would: the put blocks until the
/// test lets go, then fails, so the held file never lands. A test that sends on
/// `release`, in place of dropping it, has a slow worker: the put goes on.
#[derive(Debug)]
pub struct GatedStore {
    inner: Arc<dyn Store>,
    gate: Mutex<Option<Gate>>,
    /// Originals left to pass before one is slowed, and by how much.
    slow: Mutex<Option<(usize, Duration)>>,
    tile: Mutex<Option<TileGate>>,
    /// Refuse to delete a folder.
    pub keeps_folders: AtomicBool,
    /// Refuse to wait for the disk, as one that is full or broken does.
    pub never_settles: AtomicBool,
    /// Held in the next read of an original whose name ends so.
    reading: Mutex<Option<ReadGate>>,
    /// Held in the next wait for the disk.
    settling: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
}

/// The end of the name it waits for, and the two ends of the gate.
type ReadGate = (&'static str, mpsc::Sender<()>, mpsc::Receiver<()>);

#[derive(Debug)]
struct TileGate {
    reached: mpsc::Sender<()>,
    release: mpsc::Receiver<()>,
    stored: mpsc::Sender<()>,
}

/// The test's end of a held tile. Dropping `release` lets the tile go.
pub struct HeldTile {
    pub reached: mpsc::Receiver<()>,
    pub release: mpsc::Sender<()>,
    pub stored: mpsc::Receiver<()>,
}

#[derive(Debug)]
struct Gate {
    left: usize,
    reached: mpsc::Sender<()>,
    release: Arc<Mutex<mpsc::Receiver<()>>>,
}

/// The test's end of a gate.
pub struct GateHandle {
    pub reached: mpsc::Receiver<()>,
    pub release: mpsc::Sender<()>,
}

impl GatedStore {
    /// Hold the original put after `after` have passed.
    pub fn hold_after(&self, after: usize) -> GateHandle {
        let (reached_tx, reached_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        *self.gate.lock().unwrap() = Some(Gate {
            left: after,
            reached: reached_tx,
            release: Arc::new(Mutex::new(release_rx)),
        });
        GateHandle {
            reached: reached_rx,
            release: release_tx,
        }
    }

    /// Hold the next wait for the disk until the test sends on `release` or drops it.
    pub fn hold_settle(&self) -> GateHandle {
        let (reached_tx, reached) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        *self.settling.lock().unwrap() = Some((reached_tx, release_rx));
        GateHandle { reached, release }
    }

    /// Hold the next read of an original whose name ends with `suffix`, as a film that takes long
    /// to look at does, until the test sends on `release` or drops it.
    pub fn hold_read(&self, suffix: &'static str) -> GateHandle {
        let (reached_tx, reached) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        *self.reading.lock().unwrap() = Some((suffix, reached_tx, release_rx));
        GateHandle { reached, release }
    }

    fn reads(&self, path: &str) {
        let held = self
            .reading
            .lock()
            .unwrap()
            .take_if(|(suffix, ..)| path.starts_with("original/") && path.ends_with(*suffix));
        if let Some((_, reached, release)) = held {
            let _ = reached.send(());
            let _ = release.recv();
        }
    }

    /// Slow the original put after `after` have passed by `by`, so the run
    /// spends a measurable time between two records.
    pub fn slow_after(&self, after: usize, by: Duration) {
        *self.slow.lock().unwrap() = Some((after, by));
    }

    /// Hold the next picture tile, made and not yet stored.
    pub fn hold_tile(&self) -> HeldTile {
        let (reached_tx, reached) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        let (stored_tx, stored) = mpsc::channel();
        *self.tile.lock().unwrap() = Some(TileGate {
            reached: reached_tx,
            release: release_rx,
            stored: stored_tx,
        });
        HeldTile {
            reached,
            release,
            stored,
        }
    }

    fn disk(&self, paths: &[String]) -> Result<(), StoreError> {
        if self.never_settles.load(Ordering::SeqCst) {
            return Err(StoreError::Remote {
                path: paths.join(" "),
                message: "the disk is broken".to_string(),
            });
        }
        Ok(())
    }

    fn pass(&self, path: &str) -> Result<(), StoreError> {
        if !path.starts_with("original/") {
            return Ok(());
        }
        let slow = {
            let mut slow = self.slow.lock().unwrap();
            match slow.as_mut() {
                Some((left, _)) if *left > 0 => {
                    *left -= 1;
                    None
                }
                Some(_) => slow.take().map(|(_, by)| by),
                None => None,
            }
        };
        if let Some(by) = slow {
            std::thread::sleep(by);
        }
        let held = {
            let mut gate = self.gate.lock().unwrap();
            match gate.as_mut() {
                Some(open) if open.left > 0 => {
                    open.left -= 1;
                    None
                }
                Some(_) => gate.take(),
                None => None,
            }
        };
        let Some(gate) = held else {
            return Ok(());
        };
        let _ = gate.reached.send(());
        if gate.release.lock().unwrap().recv().is_ok() {
            return Ok(());
        }
        Err(StoreError::IllegalPath("the worker was killed".into()))
    }
}

impl Store for GatedStore {
    fn put(&self, bytes: &[u8], path: &str, media_type: Option<&str>) -> Result<(), StoreError> {
        self.pass(path)?;
        let held = path
            .starts_with("iiif/")
            .then(|| self.tile.lock().unwrap().take())
            .flatten();
        if let Some(gate) = &held {
            let _ = gate.reached.send(());
            let _ = gate.release.recv();
        }
        let put = self.inner.put(bytes, path, media_type);
        if let Some(gate) = held {
            let _ = gate.stored.send(());
        }
        put
    }
    fn put_stream(
        &self,
        reader: &mut dyn Read,
        size_hint: Option<u64>,
        path: &str,
        media_type: Option<&str>,
    ) -> Result<u64, StoreError> {
        self.pass(path)?;
        self.inner.put_stream(reader, size_hint, path, media_type)
    }
    fn read(&self, path: &str) -> Result<Vec<u8>, StoreError> {
        self.reads(path);
        self.inner.read(path)
    }
    fn read_range(&self, path: &str, range: Range<u64>) -> Result<Vec<u8>, StoreError> {
        self.reads(path);
        self.inner.read_range(path, range)
    }
    fn delete(&self, path: &str) -> Result<bool, StoreError> {
        self.inner.delete(path)
    }
    fn delete_all(&self, paths: &[String]) -> Result<(), StoreError> {
        self.inner.delete_all(paths)
    }
    fn move_all(&self, moves: &[(String, String)], spare: Spare) -> Result<(), StoreError> {
        self.inner.move_all(moves, spare)
    }
    fn settle(&self, paths: &[String]) -> Result<(), StoreError> {
        self.disk(paths)?;
        let held = self.settling.lock().unwrap().take();
        if let Some((reached, release)) = held {
            let _ = reached.send(());
            let _ = release.recv();
        }
        self.inner.settle(paths)
    }
    fn settle_names(&self, paths: &[String]) -> Result<(), StoreError> {
        self.disk(paths)?;
        self.inner.settle_names(paths)
    }
    fn exists(&self, path: &str) -> Result<bool, StoreError> {
        self.inner.exists(path)
    }
    fn size(&self, path: &str) -> Result<Option<u64>, StoreError> {
        self.inner.size(path)
    }
    fn list(&self, prefix: &str) -> Result<Vec<ListedFile>, StoreError> {
        self.inner.list(prefix)
    }
    fn list_folders(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        self.inner.list_folders(prefix)
    }
    fn delete_folder(&self, folder: &str) -> Result<(), StoreError> {
        if self.keeps_folders.load(Ordering::SeqCst) {
            return Err(StoreError::Remote {
                path: folder.to_string(),
                message: "refused".to_string(),
            });
        }
        self.inner.delete_folder(folder)
    }
    fn url(&self, path: &str, access: Access) -> String {
        self.inner.url(path, access)
    }
    fn url_ttl(&self) -> Duration {
        self.inner.url_ttl()
    }
}

/// Runs each job on the test's runtime, as `romeka job run` would in a
/// child, and keeps the task so a test can kill the worker. The jobs have
/// their own connections, as a child does.
pub struct InProcess {
    database: PathBuf,
    pool: Mutex<SqlitePool>,
    env: JobEnv,
    pub tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl InProcess {
    /// What a worker of this install has, for a job that a test runs itself.
    pub fn env(&self) -> JobEnv {
        self.env.clone()
    }

    /// End every job as the death of its process would. The connections close
    /// too: a job cancelled while it opens a transaction can leave the write
    /// lock held on its connection, and a dead process holds no lock.
    pub async fn kill(&self) {
        let tasks = std::mem::take(&mut *self.tasks.lock().unwrap());
        for task in tasks {
            task.abort();
            let _ = task.await;
        }
        let fresh = omeka_db::open_file(&self.database).await.unwrap();
        let dead = std::mem::replace(&mut *self.pool.lock().unwrap(), fresh);
        dead.close().await;
    }
}

impl JobDispatch for InProcess {
    fn start(&self, job: JobId) -> Result<(), DispatchError> {
        let pool = self.pool.lock().unwrap().clone().into();
        let env = self.env.clone();
        let task = tokio::spawn(async move {
            let _ = Runner::with_env(&pool, env).run(job).await;
        });
        self.tasks.lock().unwrap().push(task);
        Ok(())
    }
}

pub struct Site {
    pub dir: TempDir,
    pub addr: SocketAddr,
    cookie: String,
    pub pool: SqlitePool,
    pub archive: PathBuf,
    pub files: PathBuf,
    pub store: Arc<GatedStore>,
    pub jobs: Arc<InProcess>,
}

/// A file that nobody may open until this drops.
#[cfg(unix)]
pub struct Unreadable(PathBuf);

#[cfg(unix)]
impl Unreadable {
    fn new(path: PathBuf) -> Self {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert!(
            std::fs::File::open(&path).is_err(),
            "run this as another user than root"
        );
        Self(path)
    }
}

#[cfg(unix)]
impl Drop for Unreadable {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o600));
    }
}

pub struct Reply {
    pub status: u16,
    pub set_cookie: Option<String>,
    pub body: String,
}

impl Reply {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|_| panic!("not JSON: {}", self.body))
    }
}

/// The plan a draft on `sources` started with before the admin wrote v3, as
/// v2 JSON: these tests edit its v2 members, and the server reads it through
/// the lift.
pub fn v2_plan(sources: &Value) -> Value {
    let mut plan: Value = serde_json::from_str(include_str!(
        "../../../omeka-api/src/import/fixtures/default.json"
    ))
    .unwrap();
    plan["sources"] = sources.clone();
    plan
}

pub fn write(root: &Path, relative: &str, bytes: &[u8]) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// A site whose store is a local folder at `files` in the tempdir.
pub async fn site() -> Site {
    site_with(|files| Arc::new(FileStore::new(files, omeka_server::FILES_URI))).await
}

/// A site whose store is the one `store` makes; it is handed the local
/// `files` folder, which an object store leaves empty.
pub async fn site_with(store: impl FnOnce(&Path) -> Arc<dyn Store>) -> Site {
    site_that_answers_within(Config::default().request_timeout, store).await
}

/// [`site_with`], whose requests may take `timeout`.
pub async fn site_that_answers_within(
    timeout: Duration,
    store: impl FnOnce(&Path) -> Arc<dyn Store>,
) -> Site {
    let dir = tempfile::tempdir().unwrap();
    install(&InstallOptions {
        database: dir.path().join("romeka.db").into(),
        email: "admin@example.org".to_string(),
        name: "Admin".to_string(),
        password: "a long test password".to_string(),
        title: "Test".to_string(),
        time_zone: "UTC".to_string(),
        locale: "en".to_string(),
    })
    .await
    .expect("install");
    let mut site = serve_folder(dir, timeout, store).await;
    let login = site
        .send(
            "POST",
            "/api/login",
            Some(json!({ "email": "admin@example.org", "password": "a long test password" })),
        )
        .await;
    assert_eq!(login.status, 200, "{}", login.body);
    site.cookie = login
        .set_cookie
        .expect("a session cookie")
        .split(';')
        .next()
        .unwrap()
        .to_string();
    site
}

/// Serve the installation in `dir`. Nobody is signed in yet.
async fn serve_folder(
    dir: tempfile::TempDir,
    timeout: Duration,
    store: impl FnOnce(&Path) -> Arc<dyn Store>,
) -> Site {
    let database = dir.path().join("romeka.db");
    let archive = dir.path().join("archive");
    std::fs::create_dir_all(&archive).unwrap();
    let archive = archive.canonicalize().unwrap();
    let files = dir.path().join("files");
    let pool = omeka_db::open_file(&database).await.unwrap();
    let base = BaseUrl::parse(ORIGIN).unwrap();
    let roots = ArchiveRoots::new([("archive".to_string(), archive.clone())]).unwrap();
    let config = Config {
        base_url: base.clone(),
        archive_roots: roots.clone(),
        request_timeout: timeout,
        ..Config::default()
    };
    let store = Arc::new(GatedStore {
        inner: store(&files),
        gate: Mutex::new(None),
        slow: Mutex::new(None),
        tile: Mutex::new(None),
        keeps_folders: AtomicBool::new(false),
        never_settles: AtomicBool::new(false),
        reading: Mutex::new(None),
        settling: Mutex::new(None),
    });
    let env = JobEnv {
        store: store.clone(),
        base_url: base,
        archive_roots: roots,
        jobs: None,
    };
    let jobs = Arc::new(InProcess {
        pool: Mutex::new(omeka_db::open_file(&database).await.unwrap()),
        database,
        env: env.clone(),
        tasks: Mutex::new(Vec::new()),
    });
    let services = Services::new(env.store.clone()).with_jobs(jobs.clone());
    let app = omeka_server::build_router_with_services(pool.clone(), &config, services);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    Site {
        dir,
        addr,
        cookie: String::new(),
        pool,
        archive,
        files,
        store,
        jobs,
    }
}

fn copy_folder(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_folder(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), to).unwrap();
        }
    }
}

impl Site {
    /// Another site that starts as this one is now: its records, its files, its archive and who is
    /// signed in. For a test that needs one start for many cases, because to make it takes longer.
    pub async fn copy(&self) -> Site {
        self.jobs_ended().await;
        let dir = tempfile::tempdir().unwrap();
        sqlx::query("VACUUM INTO ?")
            .bind(dir.path().join("romeka.db").to_str().unwrap())
            .execute(&self.pool)
            .await
            .unwrap();
        copy_folder(&self.archive, &dir.path().join("archive"));
        if self.files.exists() {
            copy_folder(&self.files, &dir.path().join("files"));
        }
        let mut site = serve_folder(dir, Config::default().request_timeout, |files| {
            Arc::new(FileStore::new(files, omeka_server::FILES_URI))
        })
        .await;
        site.cookie.clone_from(&self.cookie);
        site
    }

    /// Make every stored time a second older, as if a second had passed. Times are whole seconds,
    /// so an edit in the second of the write before it does not read as a later one. Not for a test
    /// that brings a record back from a stored copy: the copy keeps the times it has inside it.
    pub async fn a_second_later(&self) {
        let columns: Vec<(String, String)> = sqlx::query_as(
            "SELECT t.name, c.name FROM sqlite_master t, pragma_table_info(t.name) c
             WHERE t.type = 'table' AND c.type = 'TEXT' AND c.name IN
                 ('created', 'modified', 'started', 'ended', 'written', 'heartbeat', 'purged')",
        )
        .fetch_all(&self.pool)
        .await
        .unwrap();
        assert!(!columns.is_empty(), "the schema has no times");
        for (table, column) in columns {
            let aged = format!(
                r#"UPDATE "{table}" SET {column} = datetime({column}, '-1 second')
                   WHERE {column} IS NOT NULL"#
            );
            sqlx::query(sqlx::AssertSqlSafe(aged))
                .execute(&self.pool)
                .await
                .unwrap();
        }
    }

    /// Wait for the next second of the clock, where [`Self::a_second_later`] cannot stand for it.
    /// Stored times are whole seconds, so what is written then is later than all before it.
    pub async fn wait_a_second(&self) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        let rest = Duration::from_nanos(u64::from(1_000_000_000 - now.subsec_nanos()));
        tokio::time::sleep(rest + Duration::from_millis(5)).await;
    }

    pub async fn send(&self, method: &str, path: &str, body: Option<Value>) -> Reply {
        let body = body.map(|body| body.to_string()).unwrap_or_default();
        self.send_raw(method, path, "application/json", body.as_bytes())
            .await
    }

    /// Uploads `bytes` as the one file of a multipart form to the import's
    /// `POST …/sheets`.
    pub async fn upload_list(&self, id: u64, name: &str, bytes: &[u8]) -> Reply {
        const BOUNDARY: &str = "romeka-list-boundary";
        let mut body = format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: text/csv\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
        self.send_raw(
            "POST",
            &format!("/api/romeka/imports/{id}/sheets"),
            &format!("multipart/form-data; boundary={BOUNDARY}"),
            &body,
        )
        .await
    }

    pub async fn send_raw(
        &self,
        method: &str,
        path: &str,
        content_type: &str,
        body: &[u8],
    ) -> Reply {
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nOrigin: {ORIGIN}\r\nConnection: close\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n",
            body.len()
        );
        if !self.cookie.is_empty() {
            request.push_str(&format!("Cookie: {}\r\n", self.cookie));
        }
        request.push_str("\r\n");
        let mut request = request.into_bytes();
        request.extend_from_slice(body);
        let mut stream = tokio::net::TcpStream::connect(self.addr).await.unwrap();
        stream.write_all(&request).await.unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.unwrap();
        let raw = String::from_utf8_lossy(&raw).into_owned();
        let (head, body) = raw.split_once("\r\n\r\n").expect("a head");
        let header = |name: &str| {
            head.lines()
                .find(|line| line.to_ascii_lowercase().starts_with(&format!("{name}:")))
                .map(|line| line[name.len() + 1..].trim().to_string())
        };
        let chunked = header("transfer-encoding").is_some_and(|value| value == "chunked");
        Reply {
            status: head[9..12].parse().unwrap(),
            set_cookie: header("set-cookie"),
            body: if chunked {
                unchunk(body)
            } else {
                body.to_string()
            },
        }
    }

    /// Ask for a tile of every media that has them. Answers how many do.
    pub async fn view_every_picture(&self) -> usize {
        for media in self.media().await {
            let tile = format!("/iiif/image/3/{}/full/max/0/default.jpg", media.id().0);
            self.send("GET", &tile, None).await;
        }
        let pictures = self.pictures_with_tiles();
        assert!(pictures > 0);
        pictures
    }

    /// How many pictures have a folder of tiles in the store.
    pub fn pictures_with_tiles(&self) -> usize {
        self.store.list_folders("iiif/v2").unwrap().len()
    }

    pub fn write(&self, relative: &str, bytes: &[u8]) {
        write(&self.archive, relative, bytes);
    }

    /// Write the file with its path after its bytes. Files of distinct
    /// objects never share their bytes, and the derive keeps only one of
    /// identical files (`anomalies.identical: keepOne`).
    pub fn write_object(&self, relative: &str, bytes: &[u8]) {
        self.write(relative, &[bytes, relative.as_bytes()].concat());
    }

    /// A draft on the whole archive root with `edit` applied to its plan,
    /// saved and scanned. Answers the import id.
    pub async fn draft(&self, edit: impl FnOnce(&mut Value)) -> u64 {
        let made = self
            .send(
                "POST",
                "/api/romeka/imports",
                Some(json!({ "sources": [{ "kind": "folder", "id": "s1", "root": "archive", "path": "" }] })),
            )
            .await;
        assert_eq!(made.status, 201, "{}", made.body);
        let draft = made.json();
        let id = draft["id"].as_u64().unwrap();
        let mut plan = v2_plan(&draft["plan"]["sources"]);
        edit(&mut plan);
        let saved = self
            .send(
                "PUT",
                &format!("/api/romeka/imports/{id}"),
                Some(json!({ "plan": plan, "revision": draft["revision"] })),
            )
            .await;
        assert_eq!(saved.status, 200, "{}", saved.body);
        let scanned = self
            .send("POST", &format!("/api/romeka/imports/{id}/scan"), None)
            .await;
        assert_eq!(scanned.status, 200, "{}", scanned.body);
        id
    }

    /// Until the answer drops, nobody can open the log of the database, so no wait for the disk to
    /// have it ends well. The connections made here have it open already and go on.
    #[cfg(unix)]
    pub async fn log_cannot_settle(&self) -> Unreadable {
        let jobs = self.jobs.pool.lock().unwrap().clone();
        for pool in [&self.pool, &jobs] {
            let mut open = Vec::new();
            for _ in 0..pool.options().get_max_connections() {
                open.push(pool.acquire().await.unwrap());
            }
        }
        Unreadable::new(self.dir.path().join("romeka.db-wal"))
    }

    pub async fn check(&self, id: u64) -> Value {
        let preview = self
            .send(
                "POST",
                &format!("/api/romeka/imports/{id}/preview"),
                Some(json!({ "include": ["check"] })),
            )
            .await;
        assert_eq!(preview.status, 200, "{}", preview.body);
        preview.json()["check"].clone()
    }

    /// Check, then press Run with the digest Check showed. Answers the job.
    pub async fn start(&self, id: u64) -> u64 {
        let check = self.check(id).await;
        assert!(check["canRun"].as_bool().unwrap(), "{check}");
        let started = self
            .send(
                "POST",
                &format!("/api/romeka/imports/{id}/run"),
                Some(json!({ "digest": check["digest"] })),
            )
            .await;
        assert_eq!(started.status, 200, "{}", started.body);
        started.json()["jobId"].as_u64().unwrap()
    }

    /// Run and wait for the import to end.
    pub async fn run(&self, id: u64) -> ImportRow {
        self.start(id).await;
        self.ended(id).await
    }

    pub async fn row(&self, id: u64) -> ImportRow {
        ImportRepo::new(&self.pool)
            .get(ImportId(id))
            .await
            .unwrap()
            .unwrap()
    }

    /// Poll the import until it is no longer running, or fail after 60 s.
    pub async fn ended(&self, id: u64) -> ImportRow {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let row = self.row(id).await;
            if row.status.as_str() != "running" {
                return row;
            }
            assert!(Instant::now() < deadline, "import {id} stayed running");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Wait until every job is over. A job still reads and writes after it stored the ending that
    /// [`Self::ended`] waits for: a stopped import goes on to the playable copies of its files.
    pub async fn jobs_ended(&self) {
        let tasks = std::mem::take(&mut *self.jobs.tasks.lock().unwrap());
        for task in tasks {
            task.await.unwrap();
        }
    }

    pub async fn ledger(&self, id: u64) -> Vec<ImportResourceRow> {
        ImportResourceRepo::new(&self.pool)
            .list(ImportId(id), None)
            .await
            .unwrap()
    }

    pub async fn items(&self) -> Vec<ItemRow> {
        ItemRepo::new(&self.pool)
            .list(&ItemFilter::default(), &Paging::default())
            .await
            .unwrap()
    }

    pub async fn item_sets(&self) -> Vec<ItemSetRow> {
        ItemSetRepo::new(&self.pool)
            .list(&ItemSetFilter::default(), &Paging::default())
            .await
            .unwrap()
    }

    pub async fn media(&self) -> Vec<MediaRow> {
        MediaRepo::new(&self.pool)
            .list(&MediaFilter::default(), &Paging::default())
            .await
            .unwrap()
    }

    /// The item whose title is `title`.
    pub async fn item(&self, title: &str) -> ItemRow {
        self.items()
            .await
            .into_iter()
            .find(|item| item.resource.title.as_deref() == Some(title))
            .unwrap_or_else(|| panic!("no item titled {title}"))
    }

    /// An item's media, by position.
    pub async fn media_of(&self, item: &ItemRow) -> Vec<MediaRow> {
        let mut media: Vec<MediaRow> = self
            .media()
            .await
            .into_iter()
            .filter(|media| media.item_id == item.id())
            .collect();
        media.sort_by_key(|media| media.position);
        media
    }

    /// Every file under the store's root, by path relative to it.
    pub fn stored_files(&self) -> Vec<String> {
        fn walk(root: &Path, path: &Path, out: &mut Vec<String>) {
            for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(root, &path, out);
                } else {
                    out.push(path.strip_prefix(root).unwrap().display().to_string());
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.files, &self.files, &mut out);
        out.sort();
        out
    }
}

fn unchunk(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    while let Some((size, after)) = rest.split_once("\r\n") {
        let Ok(size) = usize::from_str_radix(size.trim(), 16) else {
            break;
        };
        if size == 0 {
            break;
        }
        out.push_str(&after[..size]);
        rest = &after[size + 2..];
    }
    out
}

/// One sheet column plan, literal values.
pub fn sheet_plan(id: &str, headers: &[&str]) -> Value {
    let columns: Vec<Value> = headers
        .iter()
        .enumerate()
        .map(|(index, header)| {
            json!({
                "column": { "index": index, "header": header },
                "options": { "split": null, "type": "literal", "lang": null, "private": false }
            })
        })
        .collect();
    json!({
        "id": id, "source": "s1", "file": format!("{id}.csv"), "hash": null,
        "read": { "encoding": "utf-8", "delimiter": ",", "quote": "\"", "headerLine": 1, "trim": false },
        "rowKind": "item", "join": null, "itemKey": null, "columns": columns
    })
}

pub fn col(sheet: &str, index: u32, header: &str) -> Value {
    json!({ "from": "column", "sheet": sheet, "column": { "index": index, "header": header } })
}

pub fn rule(sources: Value, combine: &str) -> Value {
    json!({ "sources": sources, "combine": combine })
}

/// A ZIP of stored entries, names as given (no UTF-8 flag).
pub fn zip_of(items: &[(&[u8], &[u8])]) -> Vec<u8> {
    let (mut out, mut central) = (Vec::new(), Vec::new());
    for (name, data) in items {
        let mut crc = flate2::Crc::new();
        crc.update(data);
        let offset = out.len() as u32;
        let head = |signature: u32, central: bool| {
            let mut head = signature.to_le_bytes().to_vec();
            if central {
                head.extend_from_slice(&20_u16.to_le_bytes());
            }
            head.extend_from_slice(&20_u16.to_le_bytes());
            head.extend_from_slice(&[0; 8]);
            head.extend_from_slice(&crc.sum().to_le_bytes());
            head.extend_from_slice(&(data.len() as u32).to_le_bytes());
            head.extend_from_slice(&(data.len() as u32).to_le_bytes());
            head.extend_from_slice(&(name.len() as u16).to_le_bytes());
            head.extend_from_slice(&0_u16.to_le_bytes());
            if central {
                head.extend_from_slice(&[0; 10]);
                head.extend_from_slice(&offset.to_le_bytes());
            }
            head.extend_from_slice(name);
            head
        };
        out.extend(head(0x0403_4b50, false));
        out.extend_from_slice(data);
        central.extend(head(0x0201_4b50, true));
    }
    let at = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&(items.len() as u16).to_le_bytes());
    out.extend_from_slice(&(items.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&at.to_le_bytes());
    out.extend_from_slice(&[0; 2]);
    out
}

const STEADY_TIME: &str = "2026-10-21T09:00:00+00:00";

fn sorted(value: Value) -> Value {
    match value {
        Value::Object(members) => Value::Object(
            members
                .into_iter()
                .collect::<std::collections::BTreeMap<_, _>>()
                .into_iter()
                .map(|(key, value)| (key, sorted(value)))
                .collect::<Map<_, _>>(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(sorted).collect()),
        other => other,
    }
}

fn steady(value: &mut Value) {
    match value {
        Value::Object(members) => {
            for (key, member) in members.iter_mut() {
                if ["created", "finished", "died"].contains(&key.as_str()) && member.is_string() {
                    *member = json!(STEADY_TIME);
                } else {
                    steady(member);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(steady),
        _ => {}
    }
}

/// The import's row in the history, which carries no plan and so stays small.
pub async fn history_row(site: &Site, id: u64) -> Value {
    let listed = site
        .send("GET", "/api/romeka/imports?perPage=50", None)
        .await;
    assert_eq!(listed.status, 200, "{}", listed.body);
    listed.json()["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id)
        .expect("the import is in the history")
        .clone()
}

/// Compare `row` with the fixture `undo-report-<name>.json` the TypeScript client tests read,
/// or write it when `UPDATE_FIXTURES` is set.
pub fn record(name: &str, mut row: Value) {
    steady(&mut row);
    let text = serde_json::to_string_pretty(&sorted(row)).unwrap() + "\n";
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../web/admin/tests/fixtures/import")
        .join(format!("undo-report-{name}.json"));
    if std::env::var_os("UPDATE_FIXTURES").is_some() {
        std::fs::write(&path, text).unwrap();
    } else {
        assert_eq!(
            std::fs::read_to_string(&path).ok().as_deref(),
            Some(text.as_str()),
            "{name} is out of date; run with UPDATE_FIXTURES=1"
        );
    }
}
