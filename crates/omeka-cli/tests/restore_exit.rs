//! What `romeka restore` tells a script by its exit code: 3 when nothing was changed, so the
//! server can start again on what it had, and 1 when the restore stopped part way.
#![allow(clippy::expect_used)]

use std::path::Path;
use std::process::{Command, Output};

fn romeka(args: &[&str], dir: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_romeka"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run romeka")
}

#[test]
fn a_refused_archive_exits_3_and_a_restore_that_stops_part_way_exits_1() {
    let dir = tempfile::tempdir().expect("dir");
    let at = dir.path();
    let install = ["install", "-d", "romeka.db", "--email", "a@example.org"];
    let account = ["--name", "A", "--password", "made-up-password"];
    let installed = romeka(&[&install[..], &account[..]].concat(), at);
    assert!(installed.status.success(), "{installed:?}");
    std::fs::create_dir_all(at.join("files/original")).expect("store");
    std::fs::write(at.join("files/original/a.txt"), b"original bytes").expect("file");
    let backup = ["backup", "-d", "romeka.db", "--store", "files", "--out"];
    let made = romeka(&[&backup[..], &["good.tar"]].concat(), at);
    assert!(made.status.success(), "{made:?}");

    let mut bytes = std::fs::read(at.join("good.tar")).expect("archive");
    let text = b"original bytes";
    let place = bytes
        .windows(text.len())
        .position(|part| part == text)
        .expect("the file in the archive");
    bytes[place] = b'O';
    std::fs::write(at.join("bad.tar"), bytes).expect("bad archive");
    let before = std::fs::read(at.join("romeka.db")).expect("database");
    let to_live = ["restore", "-d", "romeka.db", "--store", "files", "--force"];
    let refused = romeka(&[&to_live[..], &["--in", "bad.tar"]].concat(), at);
    assert_eq!(refused.status.code(), Some(3), "{refused:?}");
    assert_eq!(
        std::fs::read(at.join("romeka.db")).expect("database"),
        before
    );

    // A folder where the database goes fails the first write.
    std::fs::create_dir_all(at.join("other/romeka.db")).expect("folder");
    let to_other = ["restore", "-d", "other/romeka.db", "--store", "other/files"];
    let stopped = romeka(
        &[&to_other[..], &["--force", "--in", "good.tar"]].concat(),
        at,
    );
    assert_eq!(stopped.status.code(), Some(1), "{stopped:?}");
}
