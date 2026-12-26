//! What sorting and naming files by what they're called and what they say
//! reads.

use super::{Answer, json};
use monodrive_core::{naming, ops::organize};
use serde::Deserialize;
use std::path::PathBuf;

#[derive(Deserialize)]
pub(super) enum Ask {
    /// Which of these files macOS marked as screenshots.
    Screenshots { paths: Vec<PathBuf> },
    /// What a file says that a name could be made of. Without a `source`,
    /// only whether it can be read.
    Read {
        path: PathBuf,
        source: Option<naming::Source>,
    },
}

impl Ask {
    pub(super) fn answer(self) -> Answer {
        match self {
            Self::Screenshots { paths } => {
                let marked = paths.iter().map(|path| organize::is_screenshot(path));
                json(&marked.collect::<Vec<_>>())
            }
            Self::Read { path, source } => json(&naming::read(&path, source)?),
        }
    }
}
