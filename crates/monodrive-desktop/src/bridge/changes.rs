use super::{Answer, Run, json};
use monodrive_core::{
    Origin, cloud,
    ops::{self, Request},
};
use serde::Deserialize;
use std::path::PathBuf;

/// What the window asks the operation owner, whose answers cross as it gave
/// them.
#[derive(Deserialize)]
pub(super) enum Ask {
    Submit { request: Request },
    Jobs,
    Origins { paths: Vec<PathBuf> },
    CloudDownload { path: PathBuf },
    CloudProgress { paths: Vec<PathBuf> },
    CloudRemove { path: PathBuf },
}

impl Ask {
    pub(super) fn answer(self, run: &Run) -> Answer {
        match self {
            Self::Submit { request } => {
                json(&run.with_client(|c| c.submit(Origin::Window, request))?)
            }
            Self::Jobs => json(&run.with_client(ops::Client::jobs)?),
            Self::Origins { paths } => json(&run.with_client(|c| c.origins(&paths))?),
            Self::CloudDownload { path } => json(&cloud::download(&path)?),
            Self::CloudProgress { paths } => {
                let states: Vec<cloud::Progress> =
                    paths.iter().map(|p| cloud::progress(p)).collect();
                json(&states)
            }
            Self::CloudRemove { path } => json(&cloud::remove_download(&path)?),
        }
    }
}
