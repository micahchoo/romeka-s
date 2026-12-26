//! Running a write again that MySQL or MariaDB ended because of another one.
//!
//! Only a write that is one transaction with no effect outside the database may run again, and it
//! must lock what it changes before it reads it. Then a second run is a write that came later.

use std::hash::{BuildHasher, RandomState};
use std::time::Duration;

use crate::DbError;

/// What a write answers when the record it was decided from changed before it ran.
pub(crate) const CHANGED: DbError = DbError::Conflict("the record changed after it was read");

/// How many times one write runs before its caller sees the error.
const ATTEMPTS: u32 = 10;

/// The runs of one write.
///
/// ```text
/// let mut runs = Runs::default();
/// loop {
///     match self.save_once(save).await {
///         Err(error) => runs.again(error).await?,
///         done => return done,
///     }
/// }
/// ```
#[derive(Default)]
pub(crate) struct Runs {
    failed: u32,
}

impl Runs {
    /// Wait a moment and answer `Ok` when the write that failed with `error` may run again. Answers
    /// `error` itself when another run would not help, or the last one is used up.
    pub(crate) async fn again(&mut self, error: DbError) -> Result<(), DbError> {
        self.failed += 1;
        if !error.lost_to_another_write() || self.failed >= ATTEMPTS {
            return Err(error);
        }
        tracing::debug!(
            run = self.failed,
            "the database ended a write because of another one; it runs again"
        );
        tokio::time::sleep(pause(self.failed)).await;
        Ok(())
    }
}

/// A random time, so that two writes that met do not meet again. At most 4 ms after the first run,
/// and 64 ms after the later ones: under half a second for all.
fn pause(failed: u32) -> Duration {
    let longest = 4000_u64 << (failed - 1).min(4);
    Duration::from_micros(RandomState::new().hash_one(failed) % longest)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::borrow::Cow;
    use std::error::Error;
    use std::fmt;

    use sqlx::error::{DatabaseError, ErrorKind};

    use super::*;

    /// What a server answers, as far as [`DbError`] reads it.
    #[derive(Debug)]
    struct Answer(&'static str);

    impl fmt::Display for Answer {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.0)
        }
    }

    impl Error for Answer {}

    impl DatabaseError for Answer {
        fn message(&self) -> &str {
            self.0
        }
        fn code(&self) -> Option<Cow<'_, str>> {
            Some(self.0.into())
        }
        fn as_error(&self) -> &(dyn Error + Send + Sync + 'static) {
            self
        }
        fn as_error_mut(&mut self) -> &mut (dyn Error + Send + Sync + 'static) {
            self
        }
        fn into_error(self: Box<Self>) -> Box<dyn Error + Send + Sync + 'static> {
            self
        }
        fn kind(&self) -> ErrorKind {
            ErrorKind::Other
        }
    }

    /// How often a write runs whose every run ends with `code`, and what its caller sees.
    async fn runs_of(code: &'static str) -> (u32, DbError) {
        let mut runs = Runs::default();
        let mut ran = 0;
        loop {
            ran += 1;
            let error = DbError::from(sqlx::Error::Database(Box::new(Answer(code))));
            if let Err(error) = runs.again(error).await {
                return (ran, error);
            }
        }
    }

    #[tokio::test]
    async fn a_write_that_always_loses_ends_with_the_error_of_the_engine() {
        let (ran, error) = runs_of("40001").await;
        assert_eq!(ran, ATTEMPTS);
        assert!(error.lost_to_another_write());
        assert!(error.stored_nothing());
    }

    /// `HY000` is what a lock wait that timed out answers, `23000` a broken key.
    #[tokio::test]
    async fn a_write_that_failed_for_another_reason_does_not_run_again() {
        for code in ["HY000", "23000", "5"] {
            assert_eq!(runs_of(code).await.0, 1, "{code}");
        }
    }

    #[test]
    fn the_pauses_stay_under_half_a_second_together() {
        let longest: Duration = (1..ATTEMPTS).map(pause).sum();
        assert!(longest < Duration::from_millis(500), "{longest:?}");
    }
}
