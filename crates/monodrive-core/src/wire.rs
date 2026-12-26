//! Core's types as the Blood desktop reads them, where serde's own JSON
//! doesn't fit.

use serde::Serialize;
use serde::ser::{SerializeStruct, Serializer};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// A path as it shows. serde refuses one that isn't UTF-8, and one odd name
/// would fail the whole reply.
pub(crate) fn path<S: Serializer>(path: &Path, to: S) -> Result<S::Ok, S::Error> {
    to.serialize_str(&path.to_string_lossy())
}

pub(crate) fn some_path<S: Serializer>(path: &Option<PathBuf>, to: S) -> Result<S::Ok, S::Error> {
    path.as_ref()
        .map(|path| path.to_string_lossy())
        .serialize(to)
}

/// The value of a variant that doesn't name it. Blood's derived JSON writes
/// `{"Name":{"0":value}}` where serde writes `{"Name":value}`.
pub(crate) fn unnamed<T: Serialize, S: Serializer>(value: &T, to: S) -> Result<S::Ok, S::Error> {
    let mut fields = to.serialize_struct("", 1)?;
    fields.serialize_field("0", value)?;
    fields.end()
}

#[cfg(feature = "rules")]
pub(crate) fn display<T: std::fmt::Display, S: Serializer>(
    value: &T,
    to: S,
) -> Result<S::Ok, S::Error> {
    to.serialize_str(&value.to_string())
}

/// `path` for a variant that doesn't name it.
#[cfg(feature = "rules")]
pub(crate) fn unnamed_path<S: Serializer>(value: &Path, to: S) -> Result<S::Ok, S::Error> {
    unnamed(&value.to_string_lossy(), to)
}

/// Whole seconds from the epoch, negative before it.
pub(crate) fn seconds(time: SystemTime) -> i64 {
    match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(since) => i64::try_from(since.as_secs()).unwrap_or(i64::MAX),
        Err(before) => 0i64
            .checked_sub_unsigned(before.duration().as_secs())
            .unwrap_or(i64::MIN),
    }
}

pub(crate) fn some_seconds<S: Serializer>(
    time: &Option<SystemTime>,
    to: S,
) -> Result<S::Ok, S::Error> {
    time.map(seconds).serialize(to)
}
