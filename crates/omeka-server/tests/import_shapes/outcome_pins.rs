//! The outcome of BHC006, pinned as text before the plan's v3 structure. The
//! shape needs a scanned draft and the install's terms, so it is read
//! through the preview route here; `omeka-api`'s `derive/tests/outcome_pins.rs`
//! pins S1 to S8 in the same text, which the harness includes.

use std::path::Path;

use serde_json::Value;

use super::{outcome_of_records, records_of, text};

pub fn the_v2_plan_keeps_its_outcome(preview: &Value) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/import_shapes/outcome_pins");
    let outcome = outcome_of_records(preview, &records_of(preview));
    text::assert_pinned(&dir, "bhc006", &outcome);
}
