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

/// A site with one stored picture, and its backup in `good.tar`.
fn backed_up_site(at: &Path) {
    let install = ["install", "-d", "romeka.db", "--email", "a@example.org"];
    let account = ["--name", "A", "--password", "made-up-password"];
    let installed = romeka(&[&install[..], &account[..]].concat(), at);
    assert!(installed.status.success(), "{installed:?}");
    std::fs::create_dir_all(at.join("files/original")).expect("store");
    std::fs::write(at.join("files/original/a.txt"), b"original bytes").expect("file");
    let backup = ["backup", "-d", "romeka.db", "--store", "files", "--out"];
    let made = romeka(&[&backup[..], &["good.tar"]].concat(), at);
    assert!(made.status.success(), "{made:?}");
}

const RESTORE: [&str; 8] = [
    "restore",
    "-d",
    "romeka.db",
    "--store",
    "files",
    "--in",
    "good.tar",
    "--force",
];

/// A copy of the store made with hard links is the cheap way to keep the old state. A restore
/// that writes into the old file changes that copy too.
#[cfg(unix)]
#[test]
fn a_restore_replaces_a_stored_file_and_never_writes_into_it() {
    let dir = tempfile::tempdir().expect("dir");
    let at = dir.path();
    backed_up_site(at);
    let stored = at.join("files/original/a.txt");
    std::fs::write(&stored, b"later bytes").expect("later");
    std::fs::hard_link(&stored, at.join("kept.txt")).expect("link");

    let restored = romeka(&RESTORE, at);

    assert!(restored.status.success(), "{restored:?}");
    assert_eq!(std::fs::read(&stored).expect("stored"), b"original bytes");
    let kept = std::fs::read(at.join("kept.txt")).expect("kept");
    assert_eq!(kept, b"later bytes", "the other name of the old file");
}

/// A store folder on another disk refuses the move, so its files are copied.
#[cfg(target_os = "linux")]
#[test]
fn a_store_folder_on_another_file_system_gets_its_files() {
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir().expect("dir");
    let at = dir.path();
    let Ok(other) = tempfile::tempdir_in("/dev/shm") else {
        return;
    };
    let device = |path: &Path| std::fs::metadata(path).expect("metadata").dev();
    if device(other.path()) == device(at) {
        return;
    }
    backed_up_site(at);
    std::fs::remove_dir_all(at.join("files/original")).expect("remove");
    std::os::unix::fs::symlink(other.path(), at.join("files/original")).expect("link");

    let restored = romeka(&RESTORE, at);

    assert!(restored.status.success(), "{restored:?}");
    let written = std::fs::read(other.path().join("a.txt")).expect("copied");
    assert_eq!(written, b"original bytes");
}

/// Only its folder decides whether a file can be replaced, not the file's own mode.
#[cfg(unix)]
#[test]
fn a_write_protected_old_file_does_not_stop_a_restore() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("dir");
    let at = dir.path();
    backed_up_site(at);
    let stored = at.join("files/original/a.txt");
    std::fs::write(&stored, b"later bytes").expect("later");
    std::fs::set_permissions(&stored, std::fs::Permissions::from_mode(0o444)).expect("mode");

    let restored = romeka(&RESTORE, at);

    assert!(restored.status.success(), "{restored:?}");
    assert_eq!(std::fs::read(&stored).expect("stored"), b"original bytes");
}
