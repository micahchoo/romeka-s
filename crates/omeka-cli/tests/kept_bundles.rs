//! `packaging/keep-bundle.sh`, which the image runs at each start: a page of the build before an
//! upgrade still finds its files, for a week after the upgrade and not longer.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, SystemTime};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// One start of an image whose bundle is `files`.
fn start(at: &Path, files: &[&str]) {
    let dist = at.join("dist/assets");
    fs::remove_dir_all(&dist).ok();
    fs::create_dir_all(&dist).unwrap();
    for file in files {
        fs::write(dist.join(file), format!("the text of {file}")).unwrap();
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/keep-bundle.sh");
    let run = Command::new("bash")
        .arg(script)
        .arg(at.join("dist"))
        .arg(at.join("kept"))
        .output()
        .unwrap();
    assert!(run.status.success(), "{run:?}");
}

/// Make every kept file as old as if `days` had passed.
fn days_pass(at: &Path, days: u32) {
    for entry in fs::read_dir(at.join("kept/assets")).unwrap() {
        let file = fs::File::options()
            .append(true)
            .open(entry.unwrap().path())
            .unwrap();
        let written = file.metadata().unwrap().modified().unwrap();
        file.set_modified(written - days * DAY).unwrap();
        assert!(file.metadata().unwrap().modified().unwrap() < SystemTime::now());
    }
}

fn kept(at: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(at.join("kept/assets"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn a_replaced_bundle_stays_for_a_week_after_the_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    start(at, &["form-1.js", "shared-1.js"]);
    // The first image ran for a long time without a restart.
    days_pass(at, 90);

    start(at, &["form-2.js", "shared-1.js"]);
    assert_eq!(kept(at), ["form-1.js", "form-2.js", "shared-1.js"]);
    let old = fs::read_to_string(at.join("kept/assets/form-1.js")).unwrap();
    assert_eq!(old, "the text of form-1.js");

    days_pass(at, 5);
    start(at, &["form-2.js", "shared-1.js"]);
    assert_eq!(kept(at), ["form-1.js", "form-2.js", "shared-1.js"]);

    days_pass(at, 5);
    start(at, &["form-2.js", "shared-1.js"]);
    assert_eq!(kept(at), ["form-2.js", "shared-1.js"]);
}
