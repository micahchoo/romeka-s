//! Every integration test of this crate in one binary. Each binary links the whole crate and its
//! dependencies, so one for each file was most of the build. A test that reads the memory of its
//! process or its log lines has a `[[test]]` of its own in Cargo.toml.
//!
//! A new file here needs a line below; `test_files.rs` in omeka-cli fails without it.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod bulk_site;
mod import_site;
mod made_s3;
mod mysql_site;

mod bulk_access;
mod bulk_delete;
mod bulk_delete_links;
mod bulk_delete_s3;
mod bulk_edit;
mod bulk_keeps_values;
mod bulk_values;
mod bulk_wire;
mod check;
mod database_url;
mod default_vocabularies;
mod entrypoint;
mod files_before_records;
mod files_of_unsure_writes;
mod first_start;
mod fixity;
mod fulltext_rows;
mod fulltext_writers;
mod import_access_copies;
mod import_actions;
mod import_beside_saves;
mod import_cli;
mod import_new_fields;
mod import_resume;
mod import_rights;
mod import_run;
mod import_s3;
mod import_staging;
mod import_touch;
mod import_undo;
mod import_undo_beside_work;
mod import_undo_in_use;
mod import_undo_wire;
mod item_history;
mod job_term;
mod jobs;
mod kept_bundles;
mod kept_captions_go_with_media;
mod media_derivatives;
mod media_sweep;
mod media_sweep_trash;
mod office_look;
mod restore_exit;
mod serve_lost_store;
mod serve_schema;
mod test_files;
mod tiles_go_with_picture;
mod trash_purge;
mod trash_records;
mod undo_keeps_notes;
mod worker_restart;
