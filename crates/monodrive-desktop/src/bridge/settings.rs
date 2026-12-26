//! Thin platform syscalls for settings, updates, onboarding, usage and Omarchy.
//! Reading/merging settings.json, agent CLIs, update checks/downloads, usage
//! payloads/POSTs and onboarding rules live in Blood.

use super::{Answer, Run, absolute, json};
use crate::{platform, settings};
use monodrive_core::{apps, support_dir, updates, usage};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Deserialize)]
pub(super) enum Ask {
    BuildInfo,
    SupportDir,
    ApplyAppIcon {
        icon: Option<String>,
        startup: bool,
    },
    HasApp {
        bundle_id: String,
    },
    TakesWindowRules,
    FloatWindows {
        class: String,
        float: bool,
    },
    ImportBackground {
        source: PathBuf,
        dir: PathBuf,
    },
    NewUsageId,
    InstalledApp,
    InstallUpdate {
        file: PathBuf,
        published: String,
        version: String,
        app: PathBuf,
    },
    Relaunch {
        path: Option<PathBuf>,
    },
    OpenUrl {
        url: String,
    },
    FullDiskAccess,
    SavedIndex,
    GateHeld,
    SetGateHeld {
        held: bool,
    },
    StartIndex,
    IndexStatus,
    Omarchy,
}

#[derive(Serialize)]
struct BuildInfo {
    version: &'static str,
    dev: bool,
    usage_available: bool,
    usage_key: Option<&'static str>,
    usage_host: Option<&'static str>,
    os_version: String,
    arch: &'static str,
    exe: String,
}

#[derive(Serialize)]
struct OmarchyInfo {
    #[cfg(target_os = "linux")]
    colors: Option<monodrive_core::omarchy::Colors>,
    #[cfg(not(target_os = "linux"))]
    colors: Option<()>,
    corners: Option<u32>,
    font: Option<String>,
}

impl Ask {
    pub(super) fn answer(self, run: &Run) -> Answer {
        match self {
            Self::BuildInfo => {
                let (usage_key, usage_host) = match usage::endpoint() {
                    Some((k, h)) => (Some(k), Some(h)),
                    None => (None, None),
                };
                #[cfg(target_os = "macos")]
                let os_version = usage::os().1;
                #[cfg(not(target_os = "macos"))]
                let os_version = String::new();
                let exe = monodrive_core::current_exe()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| {
                        if monodrive_core::DEV {
                            "monodrive-dev".into()
                        } else {
                            "monodrive".into()
                        }
                    });
                json(&BuildInfo {
                    version: monodrive_core::VERSION,
                    dev: monodrive_core::DEV,
                    usage_available: usage::AVAILABLE,
                    usage_key,
                    usage_host,
                    os_version,
                    arch: std::env::consts::ARCH,
                    exe,
                })
            }
            Self::SupportDir => json(
                &support_dir()
                    .ok_or("Couldn’t locate the Monodrive support folder.")?
                    .to_string_lossy()
                    .into_owned(),
            ),
            Self::ApplyAppIcon { icon, startup } => {
                #[cfg(target_os = "macos")]
                crate::app_icon::apply(icon, startup);
                #[cfg(not(target_os = "macos"))]
                let _ = (icon, startup);
                json(&true)
            }
            Self::HasApp { bundle_id } => json(&apps::with_bundle_id(&bundle_id).is_some()),
            Self::TakesWindowRules => {
                #[cfg(target_os = "linux")]
                {
                    json(&monodrive_core::hyprland::takes_window_rules())
                }
                #[cfg(not(target_os = "linux"))]
                {
                    json(&false)
                }
            }
            Self::FloatWindows { class, float } => {
                #[cfg(target_os = "linux")]
                if let Err(error) = monodrive_core::hyprland::float_windows(&class, float) {
                    eprintln!("monodrive: Hyprland didn't take the window rule: {error}");
                }
                #[cfg(not(target_os = "linux"))]
                let _ = (class, float);
                json(&true)
            }
            Self::ImportBackground { source, dir } => {
                let path = settings::import_image(absolute(&source)?, absolute(&dir)?)?;
                json(&path.to_string_lossy().into_owned())
            }
            Self::NewUsageId => json(&usage::new_id()),
            Self::InstalledApp => {
                json(&updates::installed_app().map(|p| p.to_string_lossy().into_owned()))
            }
            Self::InstallUpdate {
                file,
                published,
                version,
                app,
            } => {
                let restart = updates::restart_into(&app).or_else(|| Some(app.clone()));
                updates::install_downloaded(&file, &published, &version, &app)?;
                json(&restart.map(|p| p.to_string_lossy().into_owned()))
            }
            Self::Relaunch { path } => {
                platform::relaunch(path.as_deref())?;
                json(&true)
            }
            Self::OpenUrl { url } => {
                platform::open_url(&url)?;
                json(&true)
            }
            Self::FullDiskAccess => json(&run.desk.gate.full_disk_access()),
            Self::SavedIndex => json(&monodrive_core::index::saved()),
            Self::GateHeld => json(&run.desk.gate.held()),
            Self::SetGateHeld { held } => {
                run.desk.gate.set_held(held);
                json(&true)
            }
            Self::StartIndex => {
                run.desk.gate.spawn_start(run.desk.replies.clone());
                json(&true)
            }
            Self::IndexStatus => json(&run.desk.gate.status()),
            Self::Omarchy => {
                #[cfg(target_os = "linux")]
                {
                    json(&OmarchyInfo {
                        colors: monodrive_core::omarchy::colors(),
                        corners: monodrive_core::omarchy::corners(),
                        font: monodrive_core::omarchy::font(),
                    })
                }
                #[cfg(not(target_os = "linux"))]
                {
                    json(&OmarchyInfo {
                        colors: None,
                        corners: None,
                        font: None,
                    })
                }
            }
        }
    }
}
