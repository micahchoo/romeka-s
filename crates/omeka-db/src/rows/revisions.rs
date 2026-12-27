//! The revision of a record: how often it was saved, and when it last changed.

use std::fmt;
use std::str::FromStr;

use chrono::NaiveDateTime;

use crate::ids::{CustomVocabId, ResourceId, SiteId, TemplateId, UserId};
use crate::time;

/// A record whose saves `romeka_revision` counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Counted {
    /// An item, an item set or a media: they share their ids.
    Resource(ResourceId),
    Site(SiteId),
    Template(TemplateId),
    TermList(CustomVocabId),
}

impl Counted {
    pub(crate) fn key(self) -> (&'static str, u64) {
        match self {
            Self::Resource(id) => ("resource", id.0),
            Self::Site(id) => ("site", id.0),
            Self::Template(id) => ("resource_template", id.0),
            Self::TermList(id) => ("custom_vocab", id.0),
        }
    }
}

/// One state of a record, written `7@2026-12-27T03:15:00`, or `7` for a record without a date.
///
/// The number alone does not see every write: Omeka S, an earlier release and a script do not raise
/// it. They set the record's `modified`, where it has one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Revision {
    pub number: u64,
    /// The record's stored `modified`.
    pub modified: Option<NaiveDateTime>,
}

const DATE: &str = "%Y-%m-%dT%H:%M:%S";

impl fmt::Display for Revision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.number)?;
        match self.modified {
            Some(modified) => write!(f, "@{}", modified.format(DATE)),
            None => Ok(()),
        }
    }
}

/// A text that names no revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not a revision")]
pub struct NotARevision;

impl FromStr for Revision {
    type Err = NotARevision;

    fn from_str(text: &str) -> Result<Self, NotARevision> {
        let (number, modified) = match text.split_once('@') {
            Some((number, date)) => (
                number,
                Some(NaiveDateTime::parse_from_str(date, DATE).map_err(|_| NotARevision)?),
            ),
            None => (text, None),
        };
        // `bind_id` stores an i64.
        let number = number
            .parse()
            .ok()
            .filter(|number: &u64| i64::try_from(*number).is_ok_and(|number| number < i64::MAX))
            .ok_or(NotARevision)?;
        Ok(Self { number, modified })
    }
}

/// Who saves a record, and which state of it they saw.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Saver {
    pub user: Option<UserId>,
    /// `None` replaces whatever is stored.
    pub replaces: Option<Revision>,
}

/// The last counted save of a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LastSave {
    pub number: u64,
    pub user: Option<UserId>,
    pub saved: NaiveDateTime,
}

impl LastSave {
    /// Whether this save made the state that `modified` dates. A later write that is not counted
    /// has another date.
    pub fn made(&self, modified: Option<NaiveDateTime>) -> bool {
        modified.is_none_or(|modified| {
            // The row and its record are dated one after the other.
            (self.saved - modified).num_seconds().abs() <= time::SAME_SAVE
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_revision_reads_back_as_it_was_written() {
        for text in ["0", "7", "7@2026-12-27T03:15:00"] {
            assert_eq!(text.parse::<Revision>().unwrap().to_string(), text);
        }
        for text in ["", "@", "-1", "7@", "7@today", "9223372036854775807", "x"] {
            assert_eq!(text.parse::<Revision>(), Err(NotARevision), "{text}");
        }
    }
}
