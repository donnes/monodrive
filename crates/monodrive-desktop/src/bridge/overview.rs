use super::{Answer, json};
use crate::storage;
use monodrive_core::{cloud, volumes};
use serde::Deserialize;

#[derive(Deserialize)]
pub(super) enum Ask {
    Env,
    Volumes,
    CloudFolders,
}

impl Ask {
    pub(super) fn answer(self) -> Answer {
        match self {
            Self::Env => json(&storage::env()?),
            Self::Volumes => json(&volumes::list()),
            Self::CloudFolders => {
                json(&storage::home_dir().map_or_else(Vec::new, |home| cloud::folders(&home)))
            }
        }
    }
}
