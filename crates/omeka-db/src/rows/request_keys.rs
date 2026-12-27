//! The key a create came with, and the record it made.

use crate::ids::{ResourceId, UserId};

/// The key of a create that runs now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestKey {
    pub user: UserId,
    pub key: String,
    /// The SHA-256, in hex, of what was sent.
    pub body_hash: String,
}

/// What a key made before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MadeByKey {
    pub body_hash: String,
    /// The item, item set or media. It may be deleted since.
    pub target: ResourceId,
}
