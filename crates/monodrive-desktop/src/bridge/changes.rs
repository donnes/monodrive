use super::{Answer, Run, json};
use monodrive_core::cloud;
use serde::Deserialize;
use std::path::PathBuf;

#[derive(Deserialize)]
pub(super) enum Ask {
    /// Sends the operation owner a line and answers with its own.
    Owner {
        line: String,
    },
    /// An id no other request to the owner has.
    RequestId,
    CloudDownload {
        path: PathBuf,
    },
    CloudProgress {
        paths: Vec<PathBuf>,
    },
    CloudRemove {
        path: PathBuf,
    },
}

impl Ask {
    pub(super) fn answer(self, run: &Run) -> Answer {
        match self {
            Self::Owner { line } => json(&run.with_client(|client| client.relay(line))?),
            Self::RequestId => json(&run.with_client(|client| Ok(client.next_id()))?),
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
