//! Cargo builds a test file by itself only when it is named somewhere, and a file that no one
//! names is a test that never runs and never fails. This reads every crate's list.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::Path;

#[test]
fn every_test_file_is_in_a_test_binary() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut unnamed = Vec::new();
    let mut suites = 0;
    for entry in fs::read_dir(crates).unwrap() {
        let krate = entry.unwrap().path();
        // A crate without this file leaves the discovery to cargo.
        let Ok(suite) = fs::read_to_string(krate.join("tests/suite.rs")) else {
            continue;
        };
        suites += 1;
        let manifest = fs::read_to_string(krate.join("Cargo.toml")).unwrap();
        for file in fs::read_dir(krate.join("tests")).unwrap() {
            let path = file.unwrap().path();
            if path.extension().is_none_or(|extension| extension != "rs") {
                continue;
            }
            let stem = path.file_stem().unwrap().to_str().unwrap();
            let module = format!("mod {stem};");
            let target = format!("name = \"{stem}\"");
            if !suite.lines().any(|line| line == module)
                && !manifest.lines().any(|line| line == target)
            {
                unnamed.push(path);
            }
        }
    }
    assert!(suites > 0, "no tests/suite.rs was read");
    assert!(
        unnamed.is_empty(),
        "add these to tests/suite.rs or to Cargo.toml: {unnamed:?}"
    );
}
