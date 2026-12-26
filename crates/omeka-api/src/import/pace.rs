//! How often a working import job stores its report.
//!
//! A report is one text in the import's row, and every store writes it whole:
//! after each resource, a list that grows with them costs the square of its
//! length. So a short report is stored after each resource, and a long one once
//! a second. The job stores it at its end whatever this answers.
//!
//! A killed job leaves a long report at most this old, less the resource in
//! hand. The ledger, which the next job goes on from, is exact.

use std::time::{Duration, Instant};

/// How often a long report is stored.
const EVERY: Duration = Duration::from_secs(1);

/// The most resources a report lists that is stored after each one.
const SHORT: usize = 50;

/// When a job last stored its report.
#[derive(Debug, Default)]
pub(super) struct Pace {
    stored: Option<Instant>,
}

impl Pace {
    /// Whether to store now a report that lists `listed` resources. The caller
    /// does when this is true.
    pub(super) fn due(&mut self, listed: usize) -> bool {
        let due = listed <= SHORT || self.stored.is_none_or(|at| at.elapsed() >= EVERY);
        if due {
            self.stored = Some(Instant::now());
        }
        due
    }
}
