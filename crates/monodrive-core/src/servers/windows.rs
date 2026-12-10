//! Connecting to a server isn't available on Windows yet.

use super::{Cancel, Prompt};
use std::path::PathBuf;
use std::sync::Arc;

pub fn mount(address: &str, _prompt: Prompt, _cancel: &Arc<Cancel>) -> Result<PathBuf, String> {
    Err(format!(
        "{address}: connecting to servers isn't available on Windows yet"
    ))
}

pub(super) fn stop(_request: usize) {}
