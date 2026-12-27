//! Every integration test of this crate in one binary. Each binary links the whole crate and its
//! dependencies, so one for each file was most of the build. A test that reads the memory of its
//! process or its log lines has a `[[test]]` of its own in Cargo.toml.
//!
//! A new file here needs a line below; `test_files.rs` in omeka-cli fails without it.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

mod annotation_access;
mod annotation_tracks;
mod annotation_wire;
mod auth_cost;
mod catalog_terms;
mod export;
mod fixity_log;
mod golden;
mod list_window;
mod login_flow;
mod media_window;
mod plugin_extension;
mod property_boundary;
mod property_wire;
mod site_admin;
mod vocab_import_oracle;
