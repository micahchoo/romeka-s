//! Every integration test of this crate in one binary. Each binary links the whole crate and its
//! dependencies, so one for each file was most of the build. A test that reads the memory of its
//! process or its log lines has a `[[test]]` of its own in Cargo.toml.
//!
//! A new file here needs a line below; `test_files.rs` in omeka-cli fails without it.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod s3_fixture;

mod external_derivatives;
mod ingesters;
mod kind;
mod long_films;
mod media_type;
mod network;
mod originals_in_place;
mod originals_unchanged;
mod store_conformance;
mod store_s3;
mod store_s3_wire;
mod thumbnail_formats;
mod thumbnailer;
mod url_guard;
