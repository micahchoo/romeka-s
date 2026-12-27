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
    assert_eq!(hidden(&at.join("other")), Vec::<String>::new());
}

/// The names of the working files and folders that a restore left in `folder`.
fn hidden(folder: &Path) -> Vec<String> {
    std::fs::read_dir(folder)
        .expect("folder")
        .map(|entry| entry.expect("entry").file_name().into_string())
        .map(|name| name.expect("name"))
        .filter(|name| name.starts_with('.'))
        .collect()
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

/// The copy of the database beside the old one is the last step before anything is replaced.
#[cfg(unix)]
#[test]
fn a_database_folder_that_takes_no_copy_exits_3() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("dir");
    let at = dir.path();
    backed_up_site(at);
    let folder = at.join("db");
    std::fs::create_dir(&folder).expect("folder");
    std::fs::rename(at.join("romeka.db"), folder.join("romeka.db")).expect("move");
    let mode = |mode| {
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode)).expect("mode");
    };
    mode(0o555);
    let mut args = RESTORE;
    args[2] = "db/romeka.db";

    let refused = romeka(&args, at);

    mode(0o755);
    assert_eq!(refused.status.code(), Some(3), "{refused:?}");
    assert_eq!(hidden(at), Vec::<String>::new());
}

/// The folder can belong to a restore that still runs, so it is named and not removed.
#[test]
fn a_restore_names_the_folder_that_a_killed_one_left() {
    let dir = tempfile::tempdir().expect("dir");
    let at = dir.path();
    backed_up_site(at);
    let left = ".romeka-restore-1-0-1700000000000000000";
    std::fs::create_dir(at.join(left)).expect("left");

    let restored = romeka(&RESTORE, at);

    assert!(restored.status.success(), "{restored:?}");
    let said = String::from_utf8(restored.stderr).expect("text");
    assert_eq!(said.matches(".romeka-restore-").count(), 1, "{said}");
    assert!(said.contains(left), "{said}");
    assert_eq!(hidden(at), [left]);
}

/// From the first change of a restore until one ends, every other command refuses the database.
#[cfg(unix)]
#[test]
fn a_half_restored_site_is_refused_until_a_restore_ends() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("dir");
    let at = dir.path();
    backed_up_site(at);
    // The restore removes this file, and its folder does not allow it.
    std::fs::write(at.join("files/original/later.txt"), b"later").expect("later");
    let mode = |mode| {
        let permissions = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(at.join("files/original"), permissions).expect("mode");
    };
    mode(0o555);
    let stopped = romeka(&RESTORE, at);
    mode(0o755);
    assert_eq!(stopped.status.code(), Some(1), "{stopped:?}");

    // A refused archive changes nothing, so the site is as it was: half restored.
    std::fs::write(at.join("bad.tar"), b"no archive").expect("bad");
    let mut bad = RESTORE;
    bad[6] = "bad.tar";
    assert_eq!(romeka(&bad, at).status.code(), Some(3));

    let backup = "backup -d romeka.db --store files --out new.tar";
    for command in [
        backup,
        "media sweep --delete -d romeka.db",
        "media derivatives --waiting -d romeka.db",
        "job run 1 -d romeka.db",
        "install -d romeka.db --email a@example.org --name A --password made-up-password",
        "serve -d romeka.db --port 0",
    ] {
        let refused = romeka(&command.split(' ').collect::<Vec<_>>(), at);
        assert_eq!(refused.status.code(), Some(1), "{command}: {refused:?}");
        let said = String::from_utf8(refused.stderr).expect("text");
        assert!(said.contains("romeka.db.restoring"), "{command}: {said}");
    }

    let restored = romeka(&RESTORE, at);
    assert!(restored.status.success(), "{restored:?}");
    let made = romeka(&backup.split(' ').collect::<Vec<_>>(), at);
    assert!(made.status.success(), "{made:?}");
}
