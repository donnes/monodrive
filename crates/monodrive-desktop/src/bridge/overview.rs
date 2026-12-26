use super::{Answer, json};
use crate::storage;
use monodrive_core::cloud;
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
            Self::Volumes => {
                #[cfg(target_os = "macos")]
                {
                    json(&monodrive_core::volumes::list())
                }
                #[cfg(not(target_os = "macos"))]
                {
                    json(&Vec::<monodrive_core::volumes::Volume>::new())
                }
            }
            Self::CloudFolders => {
                json(&storage::home_dir().map_or_else(Vec::new, |home| cloud::folders(&home)))
            }
        }
    }
}
