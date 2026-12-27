//! Rules for the migration files, read as text. An installation may run the version before a
//! migration beside it, during an upgrade or after a rollback, and every installation has the
//! files it applied by heart: sqlx refuses a database whose file has changed since.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::path::Path;

use sha2::{Digest, Sha256};

/// What a released file does against the rules, and why it may.
const ACCEPTED: [(&str, &str, &str); 6] = [
    (
        "migrations/0004",
        "rebuilds property",
        "the same columns in the same order",
    ),
    (
        "migrations/0004",
        "rebuilds resource_class",
        "the same columns in the same order",
    ),
    (
        "migrations/0006",
        "drops romeka_import",
        "the first import is gone with its tables",
    ),
    (
        "migrations/0006",
        "drops romeka_import_resource",
        "the first import is gone with its tables",
    ),
    (
        "migrations/0015",
        "fills a column of romeka_site_page_version",
        "a version 1 that says `save` comes from an older server, and is known by that",
    ),
    (
        "migrations/0011",
        "rebuilds romeka_media_annotation",
        "the same columns, and a CHECK that takes more",
    ),
];

/// The checksum of each file, of which the first bytes are enough. A new file needs a line. A
/// released file never changes, not even in a comment.
const CHECKSUMS: &str = "
aed73458a9db migrations-mysql/0001_init.sql
c08acea55041 migrations-mysql/0002_custom_vocab.sql
03d0dc08f14c migrations-mysql/0003_publication.sql
4ed284f13263 migrations-mysql/0005_archive_import.sql
13d942c2f786 migrations-mysql/0006_import_v2.sql
af4cfee2d617 migrations-mysql/0007_site_page_version.sql
9982e0de9a16 migrations-mysql/0008_media_annotation.sql
afc92718ad62 migrations-mysql/0009_user_upload.sql
514c858d5698 migrations-mysql/0010_media_derivative.sql
4decc97d67f0 migrations-mysql/0011_media_annotation_box_time.sql
d1c9b30ee04c migrations-mysql/0012_bulk.sql
fde3c3708b2d migrations-mysql/0013_bulk_trash.sql
8db077191f41 migrations-mysql/0014_item_history.sql
2dd8904f421b migrations-mysql/0015_site_page_version_origin.sql
1c0a5cc2cae8 migrations-mysql/0016_revision.sql
f591cfb1a725 migrations-mysql/0017_request_key.sql
525968e384c7 migrations/0001_init.sql
c018cbd75ecf migrations/0002_custom_vocab.sql
0095055586cb migrations/0003_publication.sql
426572beb670 migrations/0004_term_local_name_binary.sql
98239df1ce33 migrations/0005_archive_import.sql
fc09a054ae0f migrations/0006_import_v2.sql
9ebe8aecb563 migrations/0007_site_page_version.sql
f8113a8064d2 migrations/0008_media_annotation.sql
7a082074f9c8 migrations/0009_user_upload.sql
8a5b5d6b44fa migrations/0010_media_derivative.sql
7ad866b00104 migrations/0011_media_annotation_box_time.sql
dd50b161889b migrations/0012_bulk.sql
654af533e707 migrations/0013_bulk_trash.sql
ac65ba8edb75 migrations/0014_item_history.sql
6176fb7329d1 migrations/0015_site_page_version_origin.sql
77145589ec0b migrations/0016_revision.sql
85ddbadea12b migrations/0017_request_key.sql
";

struct File {
    /// `migrations/0004` or `migrations-mysql/0004`.
    name: String,
    /// The statements, without comments, in upper case but for the names they hold.
    statements: Vec<Vec<String>>,
}

fn files(dir: &str) -> Vec<File> {
    let mut paths: Vec<_> = std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join(dir))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    paths.sort();
    paths
        .iter()
        .map(|path| {
            let sql = std::fs::read_to_string(path).unwrap();
            let code: Vec<&str> = sql
                .lines()
                .map(|line| line.split_once("--").map_or(line, |(code, _)| code))
                .collect();
            let number = &path.file_name().unwrap().to_str().unwrap()[..4];
            File {
                name: format!("{dir}/{number}"),
                statements: code.join("\n").split(';').map(words).collect(),
            }
        })
        .collect()
}

/// The words of a statement, without quotes and without `IF [NOT] EXISTS`.
fn words(statement: &str) -> Vec<String> {
    let plain = statement.replace(['`', '"'], "").replace(['(', ')'], " ");
    let plain = plain.replace("IF NOT EXISTS", "").replace("IF EXISTS", "");
    plain.split_whitespace().map(str::to_string).collect()
}

fn starts<'a>(words: &'a [String], with: &str) -> Option<&'a str> {
    let with: Vec<&str> = with.split(' ').collect();
    (words.len() > with.len() && words.iter().zip(&with).all(|(word, want)| word == want))
        .then(|| words[with.len()].as_str())
}

/// What `file` does that a version without it can trip over. `known` holds the tables before it.
fn breaks(file: &File, known: &BTreeSet<String>) -> Vec<String> {
    let renamed: BTreeSet<&str> = file
        .statements
        .iter()
        .filter(|words| starts(words, "ALTER TABLE").is_some())
        .filter_map(|words| {
            words
                .iter()
                .position(|word| word == "RENAME")
                .zip(Some(words))
        })
        .filter_map(|(at, words)| words.get(at + 2))
        .map(String::as_str)
        .collect();
    let mut widened = BTreeSet::new();
    let mut found = Vec::new();
    for words in &file.statements {
        let has = |phrase: &str| format!(" {} ", words.join(" ")).contains(&format!(" {phrase} "));
        if let Some(table) = starts(words, "DROP TABLE")
            && known.contains(table)
        {
            let what = if renamed.contains(table) {
                "rebuilds"
            } else {
                "drops"
            };
            found.push(format!("{what} {table}"));
        }
        if let Some(table) = starts(words, "ALTER TABLE")
            && known.contains(table)
        {
            if !table.starts_with("romeka_") {
                // The tables of Omeka S stay as they are, because other software reads them too.
                found.push(format!("alters {table}"));
            }
            if has("DROP COLUMN") || has("RENAME COLUMN") || has("CHANGE") {
                found.push(format!("takes a column from {table}"));
            }
            if has("ADD COLUMN") {
                widened.insert(table);
                if has("NOT NULL") && !has("DEFAULT") {
                    found.push(format!(
                        "wants a column of {table} that old writers leave out"
                    ));
                }
            }
        }
        if let Some(table) = starts(words, "UPDATE")
            && widened.contains(table)
        {
            // An older version adds rows after this ran, and they get the default.
            found.push(format!("fills a column of {table}"));
        }
        if file.name.contains("mysql") && starts(words, "CREATE TRIGGER").is_some() {
            // With the binary log on, a user of one database may not (error 1419).
            found.push("makes a trigger".to_string());
        }
    }
    found
}

fn tables(file: &File) -> impl Iterator<Item = String> + '_ {
    file.statements
        .iter()
        .filter_map(|words| starts(words, "CREATE TABLE"))
        .map(str::to_string)
}

#[test]
fn the_version_before_a_migration_can_work_beside_it() {
    let mut unexpected = Vec::new();
    let mut used = BTreeSet::new();
    for dir in ["migrations", "migrations-mysql"] {
        let mut known = BTreeSet::new();
        for file in files(dir) {
            for what in breaks(&file, &known) {
                let name = file.name.replace("-mysql", "");
                match ACCEPTED.iter().find(|one| (one.0, one.1) == (&name, &what)) {
                    Some(one) => drop(used.insert(one)),
                    None => unexpected.push(format!("{} {what}", file.name)),
                }
            }
            known.extend(tables(&file));
        }
        assert!(known.contains("resource"), "{dir} was read: {known:?}");
    }
    assert!(
        unexpected.is_empty(),
        "a server of the version before may run beside these: {unexpected:#?}. Do it in a way that \
         leaves it working. If it cannot, name the file `NNNN_breaking_<what>.sql`, so that version \
         refuses the database, and give the reason in ACCEPTED"
    );
    assert_eq!(
        used.len(),
        ACCEPTED.len(),
        "a line of ACCEPTED is not needed"
    );
}

#[test]
fn the_rules_find_what_they_name() {
    let known: BTreeSet<String> = ["resource", "romeka_bulk"].map(String::from).into();
    let found = |dir: &str, sql: &str| {
        let file = File {
            name: format!("{dir}/0099"),
            statements: sql.split(';').map(words).collect(),
        };
        breaks(&file, &known)
    };
    for (sql, what) in [
        (
            "ALTER TABLE `resource` ADD COLUMN revision INT NOT NULL DEFAULT 1",
            "alters resource",
        ),
        ("DROP TABLE IF EXISTS romeka_bulk", "drops romeka_bulk"),
        (
            "ALTER TABLE romeka_bulk ADD COLUMN lane INT NOT NULL",
            "wants a column of romeka_bulk that old writers leave out",
        ),
        (
            "ALTER TABLE romeka_bulk DROP COLUMN query",
            "takes a column from romeka_bulk",
        ),
        (
            "ALTER TABLE romeka_bulk ADD COLUMN lane INT DEFAULT NULL; UPDATE romeka_bulk SET lane = 1",
            "fills a column of romeka_bulk",
        ),
        (
            "CREATE TRIGGER raise BEFORE UPDATE ON romeka_bulk FOR EACH ROW SET NEW.done = 1",
            "makes a trigger",
        ),
    ] {
        assert_eq!(found("migrations-mysql", sql), [what], "{sql}");
    }
    for sql in [
        "ALTER TABLE romeka_bulk ADD COLUMN lane INT DEFAULT NULL",
        "CREATE TABLE IF NOT EXISTS romeka_lane (id INT NOT NULL)",
    ] {
        assert!(found("migrations-mysql", sql).is_empty(), "{sql}");
    }
}

#[test]
fn a_released_migration_never_changes() {
    let mut lines = Vec::new();
    for dir in ["migrations", "migrations-mysql"] {
        let set = std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join(dir)).unwrap();
        for entry in set {
            let path = entry.unwrap().path();
            let sum = Sha256::digest(std::fs::read(&path).unwrap());
            let first: String = sum
                .iter()
                .take(6)
                .map(|byte| format!("{byte:02x}"))
                .collect();
            lines.push(format!(
                "{first} {dir}/{}",
                path.file_name().unwrap().display()
            ));
        }
    }
    lines.sort_by(|a, b| a[13..].cmp(&b[13..]));
    assert_eq!(
        lines.join("\n"),
        CHECKSUMS.trim(),
        "every database that applied a changed file refuses the next upgrade"
    );
}
