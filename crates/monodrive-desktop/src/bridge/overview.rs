use super::{Answer, Run, absolute, json};
use crate::storage;
use monodrive_core::{
    cloud,
    storage::{self as scans, Stop, Taken},
    volumes,
};
use serde::Deserialize;
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

#[derive(Deserialize)]
pub(super) enum Ask {
    Env,
    Volumes,
    CloudFolders,
    /// Adds up `folder`, for `within` milliseconds at most. `None` when it
    /// was cancelled or can't be read at all.
    Total {
        folder: PathBuf,
        within: Option<u64>,
    },
    /// Scans the drive at `mount`. `None` when it was cancelled. The report
    /// lists every folder, so only what's kept of it crosses.
    ScanDrive {
        mount: PathBuf,
    },
}

impl Ask {
    pub(super) fn answer(self, run: &Run) -> Answer {
        match self {
            Self::Env => json(&storage::env()?),
            Self::Volumes => json(&volumes::list()),
            Self::CloudFolders => {
                json(&storage::home_dir().map_or_else(Vec::new, |home| cloud::folders(&home)))
            }
            Self::Total { folder, within } => {
                let folder = absolute(&folder)?;
                let end =
                    within.and_then(|left| Instant::now().checked_add(Duration::from_millis(left)));
                let total =
                    cloud::without_downloads(|| scans::total(folder, &run.progress, end)).ok();
                json(
                    &total
                        .filter(|total| total.stopped != Some(Stop::Cancelled))
                        .map(|total| Taken {
                            path: folder.to_path_buf(),
                            on_disk: total.usage.on_disk,
                            unshared: total.usage.unshared,
                            complete: total.stopped.is_none() && !total.unreadable,
                        }),
                )
            }
            Self::ScanDrive { mount } => {
                let report = scans::scan(absolute(&mount)?, &run.progress, None)?;
                let kept = (report.stopped != Some(Stop::Cancelled)).then(|| report.summary());
                json(&kept)
            }
        }
    }
}
