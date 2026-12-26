//! Batch rename: the rule that makes the new names, and what its preview saw.

use super::{FileId, Stamp};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[cfg(feature = "rules")]
pub use super::engine::rename::{Plan, Row, Status};

/// How each new name is made from the old one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Rule {
    /// Replaces every `find` with `with`, before the extension unless
    /// `extension` says in the whole name.
    Replace {
        find: String,
        #[serde(default)]
        with: String,
        #[serde(default)]
        case_sensitive: bool,
        #[serde(default)]
        extension: bool,
    },
    /// `name` and a number counting up from `start` in the items' order,
    /// padded to `digits`: "Trip 001". Keeps extensions.
    Format {
        #[serde(default)]
        name: String,
        #[serde(default = "one")]
        start: u64,
        #[serde(default)]
        digits: usize,
        #[serde(default)]
        place: Place,
    },
    /// Each item's whole new name, in the items' order. An empty one keeps
    /// the item's name.
    Names { names: Vec<String> },
}

fn one() -> u64 {
    1
}

/// Which side of the name Format puts the number.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    Before,
    #[default]
    After,
}

/// What a plan was worked out from and came to: each path's item and stamp,
/// its new name, and whether it would be renamed. A batch only runs if it
/// works out the same.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint(pub(super) Vec<Seen>);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Seen {
    pub(super) path: PathBuf,
    pub(super) found: Option<(FileId, Stamp)>,
    pub(super) name: String,
    pub(super) ok: bool,
}
