//! An S3 server in this process, for the tests of what the store asks a bucket: how often, how
//! many at once, and what it does with a refusal. It checks no signature and keeps its objects in
//! memory, so these tests need no container and run everywhere. `ROMEKA_S3_TEST_ENDPOINT` still
//! names a real server for the suites that prove the wire format.

#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use omeka_media::store::{S3Config, S3Store};

/// One request: what it asks for, in S3's words, and the key.
pub type Asked = (&'static str, String);

#[derive(Default)]
struct Inside {
    objects: BTreeMap<String, Vec<u8>>,
    asked: Vec<Asked>,
    /// Refuse this request with a 503 `SlowDown`, as a busy bucket does.
    refuses: Option<Asked>,
    /// Answer this request only once it is let go.
    holds: Option<Asked>,
    wait: Duration,
    now: usize,
    most: usize,
}

#[derive(Clone)]
pub struct MadeS3 {
    inside: Arc<Mutex<Inside>>,
    endpoint: String,
}

impl MadeS3 {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let made = Self {
            inside: Arc::default(),
            endpoint: format!("http://{}", listener.local_addr().unwrap()),
        };
        let server = made.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let server = server.clone();
                std::thread::spawn(move || while server.answer(&stream).is_some() {});
            }
        });
        made
    }

    pub fn store(&self) -> S3Store {
        S3Store::new(S3Config {
            endpoint: self.endpoint.parse().unwrap(),
            bucket: "made".to_string(),
            region: "us-east-1".to_string(),
            access_key: "made".to_string(),
            secret_key: "made".to_string(),
            public_base: None,
            url_ttl: Duration::from_secs(900),
        })
        .unwrap()
    }

    /// Wait this long before each answer.
    pub fn wait(&self, wait: Duration) {
        self.inside.lock().unwrap().wait = wait;
    }

    pub fn refuse(&self, asked: Option<(&'static str, &str)>) {
        self.inside.lock().unwrap().refuses = asked.map(|(what, key)| (what, key.to_string()));
    }

    /// Hold this request back, until a call with `None`.
    pub fn hold(&self, asked: Option<(&'static str, &str)>) {
        self.inside.lock().unwrap().holds = asked.map(|(what, key)| (what, key.to_string()));
    }

    pub fn keys(&self) -> Vec<String> {
        self.inside
            .lock()
            .unwrap()
            .objects
            .keys()
            .cloned()
            .collect()
    }

    /// The requests since the last call, and the most that were open at one time.
    pub fn taken(&self) -> (Vec<Asked>, usize) {
        let mut inside = self.inside.lock().unwrap();
        let most = std::mem::take(&mut inside.most);
        (std::mem::take(&mut inside.asked), most)
    }

    /// Answer one request; `None` when the client closed the connection.
    fn answer(&self, stream: &TcpStream) -> Option<()> {
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let mut parts = line.split(' ');
        let method = parts.next()?.to_string();
        let target = parts.next()?.to_string();
        let mut length = 0;
        let mut source = None;
        loop {
            let mut header = String::new();
            reader.read_line(&mut header).ok()?;
            let Some((name, value)) = header.trim_end().split_once(':') else {
                break;
            };
            match name.to_ascii_lowercase().as_str() {
                "content-length" => length = value.trim().parse().ok()?,
                "x-amz-copy-source" => source = Some(value.trim().to_string()),
                _ => {}
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).ok()?;

        let (path, query) = target.split_once('?').unwrap_or((&target, ""));
        // Another program on this machine can still ask a server that had this port before.
        let mut key = path
            .strip_prefix("/made")?
            .trim_start_matches('/')
            .to_string();
        let mut deep = true;
        let what = match (method.as_str(), &source) {
            ("GET", _) if query.contains("list-type=2") => {
                let part = |name: &str| {
                    query
                        .split('&')
                        .find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='))
                        .map(|value| value.replace("%2F", "/"))
                };
                key = part("prefix").unwrap_or_default();
                deep = part("delimiter").is_none();
                "List"
            }
            ("GET", _) => "Get",
            ("HEAD", _) => "Head",
            ("DELETE", _) => "Delete",
            (_, Some(_)) => "Copy",
            _ => "Put",
        };
        let wait = {
            let mut inside = self.inside.lock().unwrap();
            inside.asked.push((what, key.clone()));
            inside.now += 1;
            inside.most = inside.most.max(inside.now);
            inside.wait
        };
        std::thread::sleep(wait);
        while self.inside.lock().unwrap().holds.as_ref() == Some(&(what, key.clone())) {
            std::thread::sleep(Duration::from_millis(2));
        }
        let (status, answer) = {
            let mut inside = self.inside.lock().unwrap();
            inside.now -= 1;
            if inside.refuses.as_ref() == Some(&(what, key.clone())) {
                (503, b"<Error><Code>SlowDown</Code></Error>".to_vec())
            } else {
                inside.act(what, &key, deep, source.as_deref(), body)
            }
        };
        let sent = if what == "Head" { 0 } else { answer.len() };
        let mut out = stream;
        write!(
            out,
            "HTTP/1.1 {status} made\r\nContent-Length: {}\r\n\r\n",
            answer.len()
        )
        .ok()?;
        out.write_all(&answer[..sent]).ok()
    }
}

impl Inside {
    fn act(
        &mut self,
        what: &str,
        key: &str,
        deep: bool,
        source: Option<&str>,
        body: Vec<u8>,
    ) -> (u16, Vec<u8>) {
        let missing = (404, Vec::new());
        match what {
            "Put" => {
                self.objects.insert(key.to_string(), body);
                (200, Vec::new())
            }
            "Copy" => {
                let from = source.unwrap().trim_start_matches("/made/");
                let Some(bytes) = self.objects.get(from).cloned() else {
                    return missing;
                };
                self.objects.insert(key.to_string(), bytes);
                (200, Vec::new())
            }
            // As S3: the answer is the same whether or not the object was there.
            "Delete" => {
                self.objects.remove(key);
                (204, Vec::new())
            }
            "List" => {
                let found = self.objects.keys().filter(|name| {
                    name.strip_prefix(key)
                        .is_some_and(|rest| deep || !rest.contains('/'))
                });
                let contents: String = found
                    .map(|name| {
                        format!(
                            "<Contents><Key>{name}</Key><LastModified>2026-01-01T00:00:00.000Z\
                             </LastModified><ETag>e</ETag><Size>1</Size></Contents>"
                        )
                    })
                    .collect();
                let page = format!(
                    "<ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">\
                     <MaxKeys>1000</MaxKeys>{contents}</ListBucketResult>"
                );
                (200, page.into_bytes())
            }
            _ => match self.objects.get(key) {
                Some(bytes) => (200, bytes.clone()),
                None => missing,
            },
        }
    }
}
