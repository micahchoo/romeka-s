//! The connection to the database breaks at a commit. The server has stored the rows, and Romeka
//! cannot know it: the files that the rows name must stay.
//!
//! The Romeka server reaches the database through a relay that loses one answer. These run when
//! `ROMEKA_MYSQL_URL` names a server (no database); they print `SKIP` otherwise.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::import_site;
use crate::mysql_site;

use std::io::Cursor;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use import_site::{jpeg, write, zip_of};
use mysql_site::Site;
use omeka_api::import::staging::{self, Limits};
use omeka_api::import::unzip::unzip_upload;
use omeka_db::DbPool;
use omeka_db::ids::ImportId;
use omeka_db::rows::resource_type;
use omeka_media::store::{StorePrefix, storage_path};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UnixListener, UnixStream};

/// The write whose answer is lost, once: the one that sends these bytes, or the commit after it.
struct Lost {
    bytes: &'static str,
    at_commit: bool,
}

/// What the relay loses next.
#[derive(Clone, Default)]
struct Relay(Arc<Mutex<Option<Lost>>>);

impl Relay {
    fn lose(&self, bytes: &'static str, at_commit: bool) {
        *self.0.lock().unwrap() = Some(Lost { bytes, at_commit });
    }

    fn assert_lost(&self) {
        assert!(self.0.lock().unwrap().is_none(), "no answer was lost");
    }

    /// Start the relay to the server that `url` names, and answer its URL. It listens on a socket
    /// where the server does: a login over a socket is not the one over TCP.
    fn to(&self, url: String) -> String {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let relay = self.clone();
        let (address, query) = url.split_once('?').unwrap_or((&url, ""));
        let (user, rest) = address.rsplit_once('@').unwrap();
        let (host, database) = rest.split_once('/').unwrap();
        // Without TLS, because the relay reads the statements.
        if let Some(socket) = query.split('&').find_map(|one| one.strip_prefix("socket=")) {
            let (socket, next) = (socket.to_string(), NEXT.fetch_add(1, Ordering::Relaxed));
            let name = format!("romeka-relay-{}-{next}", std::process::id());
            let path = std::env::temp_dir().join(name);
            let _ = std::fs::remove_file(&path);
            let listener = UnixListener::bind(&path).unwrap();
            tokio::spawn(async move {
                while let Ok((near, _)) = listener.accept().await {
                    let far = UnixStream::connect(&socket).await.unwrap();
                    tokio::spawn(relay.clone().pass(near, far));
                }
            });
            let path = path.display();
            return format!("{user}@{host}/{database}?socket={path}&ssl-mode=disabled");
        }
        let host = host.to_string();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let at = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let listener = TcpListener::from_std(listener).unwrap();
            while let Ok((near, _)) = listener.accept().await {
                let far = TcpStream::connect(&host).await.unwrap();
                tokio::spawn(relay.clone().pass(near, far));
            }
        });
        format!("{user}@{at}/{database}?ssl-mode=disabled")
    }

    /// Whether the answer to `asked` is the one to lose. `marked` keeps, for one connection, that
    /// the bytes passed since its transaction began.
    fn loses(&self, asked: &[u8], marked: &mut bool) -> bool {
        let has = |text: &str| asked.windows(text.len()).any(|at| at == text.as_bytes());
        let mut next = self.0.lock().unwrap();
        let Some(lost) = &*next else {
            return false;
        };
        *marked = has(lost.bytes) || (*marked && !has("BEGIN"));
        let loses = *marked && (!lost.at_commit || has("COMMIT"));
        if loses {
            *next = None;
        }
        loses
    }

    /// Pass one connection on until its answer is the one to lose; then drop both ends.
    async fn pass(
        self,
        mut near: impl AsyncRead + AsyncWrite + Unpin,
        mut far: impl AsyncRead + AsyncWrite + Unpin,
    ) {
        let (mut asked, mut answered) = (Vec::new(), false);
        let (mut marked, mut lost) = (false, false);
        let (mut from_near, mut from_far) = (vec![0; 1 << 16], vec![0; 1 << 16]);
        loop {
            tokio::select! {
                read = near.read(&mut from_near) => {
                    let Ok(read @ 1..) = read else { return };
                    if std::mem::take(&mut answered) {
                        asked.clear();
                    }
                    asked.extend_from_slice(&from_near[..read]);
                    lost = self.loses(&asked, &mut marked);
                    if far.write_all(&from_near[..read]).await.is_err() {
                        return;
                    }
                }
                read = far.read(&mut from_far) => {
                    let Ok(read @ 1..) = read else { return };
                    if lost || near.write_all(&from_far[..read]).await.is_err() {
                        return;
                    }
                    answered = true;
                }
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_imported_media_keeps_its_file() {
    let relay = Relay::default();
    let Some(site) = Site::behind("unsure_import", |url| relay.to(url)).await else {
        return;
    };
    write(&site.archive, "Letters/letter-1_front.jpg", &jpeg());
    let (id, go) = site.draft(None, "First").await;
    let path = format!("/api/romeka/imports/{id}");
    relay.lose(resource_type::MEDIA, true);
    site.send("POST", &format!("{path}/run"), go).await;
    site.settled(&path).await;
    relay.assert_lost();

    let (storage_id, extension): (String, String) =
        sqlx::query_as("SELECT storage_id, extension FROM media")
            .fetch_one(&site.pool)
            .await
            .expect("the commit was stored");
    let file = storage_path(StorePrefix::Original, &storage_id, Some(&extension));
    assert!(
        site.store.exists(&file).unwrap(),
        "the media names a file that is gone"
    );

    // The import calls the record not saved, and its undo still finds it.
    let all = json!({ "force": "all" });
    site.send("POST", &format!("{path}/undo"), all).await;
    let undone = site.settled(&path).await;
    assert_eq!(undone["status"], "undone", "{undone}");
    assert!(!site.store.exists(&file).unwrap(), "the undo left the file");
    site.drop().await;
}

/// An import whose files are uploaded, and its id.
async fn upload_draft(site: &Site) -> ImportId {
    let body = json!({ "sources": [{ "kind": "staging", "id": "up" }] });
    let draft = site.send("POST", "/api/romeka/imports", body).await;
    ImportId(draft["id"].as_u64().unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unpacked_file_stays() {
    let relay = Relay::default();
    let Some(site) = Site::behind("unsure_unzip", |url| relay.to(url)).await else {
        return;
    };
    let DbPool::MySql(served) = &site.served else {
        unreachable!("a mysql:// URL");
    };
    let import = upload_draft(&site).await;
    let zip = zip_of(&[(b"inside.jpg", jpeg().as_slice())]);
    let limits = Limits {
        max_file: 1 << 20,
        max_total: 1 << 20,
    };
    let upload = staging::create(served, import, "batch.zip", zip.len() as u64, limits)
        .await
        .unwrap()
        .id;
    let body = Box::new(Cursor::new(zip));
    staging::append(served, &site.store, import, &upload, 0, body)
        .await
        .unwrap();

    relay.lose("inside.jpg", true);
    let unpacked = unzip_upload(served, &site.store, import, &upload, limits).await;
    relay.assert_lost();
    assert!(unpacked.is_err(), "{unpacked:?}");
    let stored: String = sqlx::query_scalar(
        "SELECT CAST(id AS CHAR) FROM romeka_import_upload WHERE path = 'inside.jpg'",
    )
    .fetch_one(&site.pool)
    .await
    .expect("the commit was stored");
    let file = staging::file_path(import, &stored);
    assert!(
        site.store.exists(&file).unwrap(),
        "the upload names a file that is gone"
    );
    site.drop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_uploaded_list_stays() {
    let relay = Relay::default();
    let Some(site) = Site::behind("unsure_list", |url| relay.to(url)).await else {
        return;
    };
    write(&site.archive, "Letters/letter-1_front.jpg", &jpeg());
    let (id, _) = site.draft(None, "First").await;
    let path = format!("/api/romeka/imports/{id}");
    let template = format!("{path}/template.csv?columns=dcterms:title");
    let (_, template, _) = site.raw("GET", &template, "text/csv", Vec::new()).await;
    let header = template.lines().next().unwrap();
    let form = format!(
        "--b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"list.csv\"\r\n\
         Content-Type: text/csv\r\n\r\n{header}\r\nletter-1,,Second\r\n\r\n--b--\r\n"
    );
    relay.lose("lists/1.csv", false);
    let kind = "multipart/form-data; boundary=b";
    let (status, text, _) = site
        .raw("POST", &format!("{path}/sheets"), kind, form.into_bytes())
        .await;
    relay.assert_lost();
    assert_eq!(status, 500, "{text}");
    let plan: Value = site.get(&path).await["plan"].clone();
    assert!(plan.to_string().contains("lists/1.csv"), "{plan}");
    let file = format!("{}/lists/1.csv", staging::staging_path(ImportId(id)));
    assert!(
        site.store.exists(&file).unwrap(),
        "the plan names a file that is gone"
    );
    site.drop().await;
}
