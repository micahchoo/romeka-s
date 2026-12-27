//! The container's entrypoint ends a server that runs and does not answer, so the restart policy can
//! act. `romeka` and `caddy` are stand-ins here: what is tested is the script.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A server that ends on a KILL alone, as one that hangs does.
const DEAF: &str = "#!/bin/sh\ntrap '' TERM\nexec sleep 30\n";

/// Start the entrypoint with `server` in place of `romeka`. `port` is where it is asked for its
/// health, five times a second, and three misses are enough.
fn start(at: &Path, server: &str, port: u16) -> Child {
    // The script first asks for the users, to know whether the database is installed.
    let users = "#!/bin/sh\n[ \"$1\" = user ] && echo a@example.org && exit\n";
    let server = server.replacen("#!/bin/sh\n", users, 1);
    omeka_media::testing::write_script(&at.join("romeka"), &server).unwrap();
    omeka_media::testing::write_script(&at.join("caddy"), "#!/bin/sh\nexec sleep 30\n").unwrap();
    for file in ["Caddyfile", "romeka.db"] {
        std::fs::write(at.join(file), "made up").unwrap();
    }
    let path = format!("{}:{}", at.display(), std::env::var("PATH").unwrap());
    Command::new("bash")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/entrypoint.sh"))
        .env_clear()
        .env("PATH", path)
        .env("ROMEKA_DB", at.join("romeka.db"))
        .env("ROMEKA_STORE", at.join("files"))
        .env("ROMEKA_DIST", at)
        .env("ROMEKA_CADDYFILE", at.join("Caddyfile"))
        .env("ROMEKA_BASE_URL", "http://localhost")
        .env("ROMEKA_DOMAIN", "localhost")
        .env("ROMEKA_ACME_EMAIL", "a@example.org")
        .env("ROMEKA_API_PORT", port.to_string())
        .env("ROMEKA_WATCH_SECS", "0.2")
        .env("ROMEKA_WATCH_MISSES", "3")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

/// Answer `times` health checks well on `listener`, then close it: nobody answers from then on.
fn answer(listener: TcpListener, times: usize) -> JoinHandle<()> {
    std::thread::spawn(move || {
        for stream in listener.incoming().take(times) {
            let mut stream = stream.unwrap();
            let _ = stream.read(&mut [0; 1024]);
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    })
}

fn a_port() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

fn ends_within(child: &mut Child, time: Duration) -> bool {
    let until = Instant::now() + time;
    while Instant::now() < until {
        if child.try_wait().unwrap().is_some() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

fn stop(child: &mut Child) {
    let pid = child.id().to_string();
    assert!(Command::new("kill").arg(pid).status().unwrap().success());
}

#[test]
fn a_server_that_stops_answering_is_ended() {
    let dir = tempfile::tempdir().unwrap();
    let (listener, port) = a_port();
    let health = answer(listener, 2);
    let mut script = start(dir.path(), DEAF, port);
    health.join().unwrap();
    assert!(ends_within(&mut script, Duration::from_secs(20)));
    assert!(!script.wait().unwrap().success());
}

#[test]
fn a_server_that_takes_long_to_start_is_left() {
    let dir = tempfile::tempdir().unwrap();
    let (listener, port) = a_port();
    drop(listener);
    let mut script = start(dir.path(), "#!/bin/sh\nexec sleep 30\n", port);
    assert!(!ends_within(&mut script, Duration::from_secs(4)));
    stop(&mut script);
    assert!(ends_within(&mut script, Duration::from_secs(20)));
}

/// `docker stop` sends a TERM, and the server then waits for its jobs and answers nobody. Here it
/// takes ten times as long as the watch needs to give up.
#[test]
fn a_server_that_is_told_to_stop_has_its_time() {
    let dir = tempfile::tempdir().unwrap();
    let ended = dir.path().join("ended");
    let server = format!(
        "#!/bin/sh\ntrap 'sleep 6; echo well > {}; exit 0' TERM\nwhile :; do sleep 0.1; done\n",
        ended.display()
    );
    let (listener, port) = a_port();
    let health = answer(listener, 10);
    let mut script = start(dir.path(), &server, port);
    // The tenth answer is given: it was left alone while it answered.
    health.join().unwrap();
    assert!(script.try_wait().unwrap().is_none());
    stop(&mut script);
    assert!(ends_within(&mut script, Duration::from_secs(20)));
    assert_eq!(std::fs::read_to_string(ended).unwrap(), "well\n");
}
