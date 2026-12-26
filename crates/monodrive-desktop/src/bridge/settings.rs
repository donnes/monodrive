use super::{Answer, Run, absolute, json};
use crate::{
    platform,
    service::{Event, UpdateProgress},
    settings::{self, Settings},
};
use monodrive_core::{
    agents, apps, support_dir,
    updates::{self, Release},
    usage,
};
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Default)]
struct UpdatesCache {
    app: Option<Option<PathBuf>>,
    pending: Option<Release>,
    restart_path: Option<PathBuf>,
}

#[derive(Default)]
pub(super) struct State {
    updates: Mutex<UpdatesCache>,
    usage_sent: AtomicBool,
}

impl State {
    fn updates(&self) -> MutexGuard<'_, UpdatesCache> {
        self.updates.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Deserialize)]
pub(super) enum Ask {
    /// Whether each TOML text has `key` in `table`.
    TomlHave {
        texts: Vec<String>,
        table: String,
        key: String,
    },
    BuildInfo,
    SupportDir,
    Saved {
        support: PathBuf,
    },
    Save {
        support: PathBuf,
        settings: Settings,
    },
    Remember {
        support: PathBuf,
        session: String,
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
    AgentEnv,
    RunAgentCli {
        cli: String,
        args: Vec<String>,
    },
    NewUsageId,
    UsageConfig,
    PostUsage {
        url: String,
        body: String,
    },
    InstalledApp,
    FetchUrl {
        url: String,
        head: bool,
        accept: Option<String>,
    },
    RememberUpdate {
        version: String,
        download: String,
        size: u64,
    },
    InstallUpdate,
    RelaunchUpdate,
    OpenUrl {
        url: String,
    },
    FullDiskAccess,
    GateHeld,
    ReleaseGate {
        start_index: bool,
    },
    IndexLacksAccess,
    IndexStatus,
    AppExe,
    Relaunch,
    OmarchyColors,
    OmarchyCorners,
    OmarchyFont,
}

#[derive(Serialize)]
struct BuildInfo {
    version: &'static str,
    dev: bool,
    usage_available: bool,
    arch: &'static str,
}

#[derive(Serialize)]
struct AgentEnv {
    home: Option<String>,
    exe: String,
}

#[derive(Serialize)]
struct UsageConfig {
    key: &'static str,
    host: &'static str,
    os: &'static str,
    os_version: String,
}

impl Ask {
    pub(super) fn answer(self, run: &Run) -> Answer {
        match self {
            Self::TomlHave { texts, table, key } => json(
                &texts
                    .iter()
                    .map(|text| agents::toml_has(text, &table, &key))
                    .collect::<Vec<_>>(),
            ),
            Self::BuildInfo => json(&BuildInfo {
                version: monodrive_core::VERSION,
                dev: monodrive_core::DEV,
                usage_available: usage::AVAILABLE,
                arch: std::env::consts::ARCH,
            }),
            Self::SupportDir => json(
                &support_dir()
                    .ok_or(settings::NO_SUPPORT)?
                    .to_string_lossy()
                    .into_owned(),
            ),
            Self::Saved { support } => {
                json(&settings::read(&absolute(&support)?.join("settings.json"))?)
            }
            Self::Save { support, settings } => {
                let (was, saved) = settings::save(absolute(&support)?, settings)?;
                #[cfg(target_os = "macos")]
                {
                    let icon = crate::app_icon::chosen(&saved);
                    if icon != crate::app_icon::chosen(&was) {
                        crate::app_icon::apply(icon, false);
                    }
                }
                #[cfg(not(target_os = "macos"))]
                let _ = (was, saved);
                json(&true)
            }
            Self::Remember { support, session } => {
                let file = absolute(&support)?.join("blood-windows.json");
                settings::write(&file, session.as_bytes())?;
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
            Self::AgentEnv => json(&AgentEnv {
                home: agents::home().map(|p| p.to_string_lossy().into_owned()),
                exe: agents::exe(),
            }),
            Self::RunAgentCli { cli, args } => {
                agents::run(&cli, &args)?;
                json(&true)
            }
            Self::NewUsageId => json(&usage::new_id()),
            Self::UsageConfig => {
                let cfg = usage::endpoint().map(|(key, host)| {
                    let (os, os_version) = usage::os();
                    UsageConfig {
                        key,
                        host,
                        os,
                        os_version,
                    }
                });
                json(&cfg)
            }
            Self::PostUsage { url, body } => {
                if !run.desk.settings.usage_sent.swap(true, Ordering::AcqRel) {
                    std::thread::spawn(move || {
                        let _ = usage::post(&url, &body);
                    });
                }
                json(&true)
            }
            Self::InstalledApp => {
                let mut cache = run.desk.settings.updates();
                let app = match &cache.app {
                    Some(app) => app.clone(),
                    None => {
                        let app = updates::installed_app();
                        cache.app = Some(app.clone());
                        app
                    }
                };
                json(&app.is_some())
            }
            Self::FetchUrl { url, head, accept } => {
                json(&updates::fetch_url(&url, head, accept.as_deref())?)
            }
            Self::RememberUpdate {
                version,
                download,
                size,
            } => {
                run.desk.settings.updates().pending =
                    Some(Release::for_download(&version, download, size)?);
                json(&true)
            }
            Self::InstallUpdate => {
                let (release, app) = {
                    let guard = run.desk.settings.updates();
                    (guard.pending.clone(), guard.app.clone().flatten())
                };
                let (Some(release), Some(app)) = (release, app) else {
                    return json(&false);
                };
                let restart_into = updates::restart_into(&app);
                let replies = run.desk.replies.clone();
                let id = run.id;
                updates::install(&release, &app, |fraction| {
                    replies.post(
                        id,
                        Event::Updates {
                            event: UpdateProgress::Progress { fraction },
                        },
                    );
                })?;
                run.desk.settings.updates().restart_path = restart_into.or(Some(app));
                json(&true)
            }
            Self::RelaunchUpdate => {
                let path = run.desk.settings.updates().restart_path.clone();
                platform::relaunch(path.as_deref())?;
                json(&true)
            }
            Self::OpenUrl { url } => {
                platform::open_url(&url)?;
                json(&true)
            }
            Self::FullDiskAccess => json(&run.desk.gate.full_disk_access()),
            Self::GateHeld => json(&run.desk.gate.held()),
            Self::ReleaseGate { start_index } => {
                run.desk.gate.open();
                if start_index {
                    run.desk.gate.spawn_start(run.desk.replies.clone());
                }
                json(&true)
            }
            Self::IndexLacksAccess => json(&run.desk.gate.index_lacks_access()),
            Self::IndexStatus => json(&run.desk.gate.status()),
            Self::AppExe => json(&run.desk.gate.app_path().to_string_lossy().into_owned()),
            Self::Relaunch => {
                platform::relaunch(None)?;
                json(&true)
            }
            Self::OmarchyColors => {
                #[cfg(target_os = "linux")]
                {
                    json(&monodrive_core::omarchy::colors())
                }
                #[cfg(not(target_os = "linux"))]
                {
                    json(&None::<()>)
                }
            }
            Self::OmarchyCorners => {
                #[cfg(target_os = "linux")]
                {
                    json(&monodrive_core::omarchy::corners())
                }
                #[cfg(not(target_os = "linux"))]
                {
                    json(&None::<u32>)
                }
            }
            Self::OmarchyFont => {
                #[cfg(target_os = "linux")]
                {
                    json(&monodrive_core::omarchy::font())
                }
                #[cfg(not(target_os = "linux"))]
                {
                    json(&None::<String>)
                }
            }
        }
    }
}
