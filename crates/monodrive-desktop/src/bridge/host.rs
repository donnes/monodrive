//! Thin host/OS integration asks for Blood's lanes: single-instance
//! registration, file/system watches, Linux portal dialogs, opening apps/files,
//! and measuring folder sizes. Policy, routing and wording live in Blood.

use super::{Answer, Run, json, lock};
use crate::{
    browse::store,
    details::FolderSizeDto,
    feedback, finder, notify, platform, quick_look,
    service::{Event, OpenTarget},
};
use monodrive_core::{cloud, disk, info, paths, volumes};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Mutex,
};

#[derive(Default)]
struct State {
    instance: Option<platform::Instance>,
    appearance: Option<platform::appearance::Watch>,
    #[cfg(target_os = "linux")]
    omarchy: Option<monodrive_core::omarchy::Watching>,
    #[cfg(target_os = "linux")]
    dialogs: Option<platform::Dialogs>,
    journal: Option<disk::Watch>,
    favorites: Option<disk::Watch>,
    folders: HashMap<PathBuf, disk::Watch>,
    volumes: Option<volumes::Watch>,
}

/// Live desktop resources (single-instance lock, watches, Linux portal dialogs)
/// owned by one attached `Desk`.
#[derive(Default)]
pub(super) struct Host {
    state: Mutex<State>,
}

impl Host {
    pub(super) fn shutdown(&self) {
        let mut state = lock(&self.state);
        state.appearance = None;
        #[cfg(target_os = "linux")]
        {
            state.omarchy = None;
            if let Some(dialogs) = state.dialogs.take() {
                dialogs.wait_sent(std::time::Duration::from_secs(2));
            }
        }
        state.journal = None;
        state.favorites = None;
        state.folders.clear();
        state.volumes = None;
        state.instance = None;
    }
}

#[derive(Deserialize)]
pub(super) enum Ask {
    /// Seeds dev support dir on first run and returns normalized home path.
    SeedDevSupport,
    /// Expands `~`, makes absolute, and tidies a startup folder argument.
    ResolveStartFolder {
        folder: String,
    },
    /// Registers single-instance (or Linux chooser). Returns `false` when
    /// handed off to an existing instance; `true` when this process continues.
    RegisterInstance {
        folder: Option<PathBuf>,
        chooser: bool,
    },
    /// Starts appearance, Omarchy, journal, favorites, volumes and notification
    /// listeners that push unsolicited events to the desktop.
    StartWatches,
    ReduceMotion,
    Observe {
        folders: Vec<PathBuf>,
    },
    Destination {
        input: String,
        base: PathBuf,
    },
    Completions {
        input: String,
        hidden: bool,
    },
    IsPackage {
        path: PathBuf,
    },
    MeasureFolder {
        path: PathBuf,
    },
    ForgetSizes,
    Handlers {
        paths: Vec<PathBuf>,
    },
    Open {
        path: PathBuf,
    },
    OpenWith {
        paths: Vec<PathBuf>,
        app: PathBuf,
    },
    SetDefault {
        path: PathBuf,
        app: PathBuf,
    },
    Reveal {
        path: PathBuf,
    },
    Terminal {
        path: PathBuf,
        terminal: Option<String>,
    },
    Finder {
        task: finder::Task,
    },
    Feedback {
        task: feedback::Task,
    },
    QuickLook {
        task: quick_look::Task,
    },
    PickerPending {
        picker: u64,
    },
    SaveFilesTargets {
        picker: u64,
        folder: PathBuf,
    },
    AnswerPicker {
        picker: u64,
        paths: Vec<PathBuf>,
        filter: u64,
    },
    CancelPicker {
        picker: u64,
    },
}

#[derive(Serialize)]
struct Destination {
    path: PathBuf,
    select: Option<PathBuf>,
}

impl Ask {
    pub(super) fn answer(self, run: &Run) -> Answer {
        let tx = &run.desk.replies;
        match self {
            Self::SeedDevSupport => {
                monodrive_core::seed_dev_support();
                let home: PathBuf = monodrive_core::expand_home("~").components().collect();
                json(&home)
            }
            Self::ResolveStartFolder { folder } => {
                let path = monodrive_core::expand_home(&folder);
                let abs = std::path::absolute(path).map_err(|e| e.to_string())?;
                json(&paths::tidy(&abs))
            }
            Self::RegisterInstance { folder, chooser } => {
                let notifier = tx.clone();
                let receive = move |paths, from| {
                    notifier.post(
                        0,
                        Event::OpenWindow {
                            target: OpenTarget::of(paths, from),
                        },
                    )
                };
                let instance = if chooser {
                    #[cfg(target_os = "linux")]
                    {
                        platform::register_chooser(receive)
                    }
                    #[cfg(not(target_os = "linux"))]
                    {
                        return Err("File chooser requires Linux.".into());
                    }
                } else {
                    platform::register(folder, receive)
                };
                match instance {
                    Ok(None) => return json(&false),
                    Ok(inst) => {
                        let mut state = lock(&run.desk.host.state);
                        state.instance = inst;
                        #[cfg(target_os = "linux")]
                        if state.instance.is_some() {
                            let open = tx.clone();
                            let close = tx.clone();
                            state.dialogs = Some(platform::dialogs(
                                move |dialog| open.post(0, Event::Picker { dialog }),
                                move |picker| close.post(0, Event::PickerClosed { picker }),
                            ));
                        }
                    }
                    Err(error) if chooser => return Err(error),
                    Err(error) => eprintln!("monodrive: {error}"),
                }
                json(&true)
            }
            Self::StartWatches => {
                notify::listen(tx.clone());
                let appearance = {
                    let tx = tx.clone();
                    platform::appearance::watch(move |light| {
                        tx.post(0, Event::Appearance { light });
                    })
                    .ok()
                };
                #[cfg(target_os = "linux")]
                let omarchy = {
                    let desktop = tx.clone();
                    let w = monodrive_core::omarchy::watch(move || {
                        desktop.post(0, Event::OmarchyChanged);
                    });
                    if w.is_some() {
                        tx.post(0, Event::OmarchyChanged);
                    }
                    w
                };
                let journal = {
                    let jobs = tx.clone();
                    run.with_client(|client| {
                        client
                            .watch(move || jobs.post(0, Event::JournalChanged))
                            .map(Some)
                            .map_err(|e| e.to_string())
                    })
                    .ok()
                    .flatten()
                };
                let favorites = {
                    let places = tx.clone();
                    store()
                        .ok()
                        .and_then(|s| s.watch(move || places.post(0, Event::PlacesChanged)).ok())
                };
                let volumes = {
                    let vols = tx.clone();
                    volumes::watch(move || vols.post(0, Event::PlacesChanged)).ok()
                };
                let mut state = lock(&run.desk.host.state);
                state.appearance = appearance;
                #[cfg(target_os = "linux")]
                {
                    state.omarchy = omarchy;
                }
                state.journal = journal;
                state.favorites = favorites;
                state.volumes = volumes;
                json(&true)
            }
            Self::ReduceMotion => json(&platform::reduce_motion()),
            Self::Observe { folders } => {
                let mut state = lock(&run.desk.host.state);
                state.folders.retain(|dir, _| folders.contains(dir));
                for dir in folders {
                    if state.folders.contains_key(&dir) {
                        continue;
                    }
                    let sender = tx.clone();
                    let path = dir.clone();
                    let sizes = run.desk.sizes.clone();
                    if let Ok(watch) = disk::watch_folder(&dir, move || {
                        sizes.invalidate(&path);
                        sender.post(0, Event::FolderChanged { path: path.clone() });
                    }) {
                        state.folders.insert(dir, watch);
                    }
                }
                json(&true)
            }
            Self::Destination { input, base } => {
                let dest = paths::destination(&input, &base)?;
                json(&Destination {
                    path: dest.folder,
                    select: dest.select,
                })
            }
            Self::Completions { input, hidden } => {
                let list: Vec<PathBuf> = paths::completions(&input, hidden, 8)
                    .into_iter()
                    .filter(|p| p.to_str().is_some())
                    .collect();
                json(&list)
            }
            Self::IsPackage { path } => json(&info::is_package(&path)),
            Self::MeasureFolder { path } => {
                let flag = run.progress.flag();
                if flag.load(std::sync::atomic::Ordering::Relaxed) {
                    return json(&Option::<FolderSizeDto>::None);
                }
                let real = paths::canonical(&path).unwrap_or(path);
                let size = monodrive_core::sizes::measure(&real, flag, None)?;
                if flag.load(std::sync::atomic::Ordering::Relaxed) || !size.complete {
                    return json(&Option::<FolderSizeDto>::None);
                }
                json(&Some(FolderSizeDto::from(size)))
            }
            Self::ForgetSizes => {
                run.desk.sizes.invalidate(Path::new("/"));
                json(&true)
            }
            Self::Handlers { paths } => json(&platform::handlers::list(&paths)?),
            Self::Open { path } => {
                cloud::refuse_placeholder(&path)?;
                platform::open(&path)?;
                json(&true)
            }
            Self::OpenWith { paths, app } => {
                platform::handlers::open_with(&paths, &app)?;
                json(&true)
            }
            Self::SetDefault { path, app } => {
                platform::handlers::set_default(&app, &path)?;
                json(&true)
            }
            Self::Reveal { path } => {
                platform::reveal(&path)?;
                json(&true)
            }
            Self::Terminal { path, terminal } => {
                platform::terminal(&path, terminal.as_deref())?;
                json(&true)
            }
            Self::Finder { task } => {
                let status = match task {
                    finder::Task::Status => finder::status(),
                    finder::Task::Set { on } => finder::set(on),
                };
                json(&status.into_view())
            }
            Self::Feedback { task } => {
                feedback::run(task);
                json(&true)
            }
            Self::QuickLook { task } => {
                quick_look::run(task);
                json(&true)
            }
            Self::PickerPending { picker } => {
                #[cfg(target_os = "linux")]
                {
                    let state = lock(&run.desk.host.state);
                    let dialogs = state.dialogs.as_ref().ok_or("File chooser unavailable.")?;
                    json(&dialogs.is_pending(picker))
                }
                #[cfg(not(target_os = "linux"))]
                {
                    let _ = picker;
                    Err("File chooser unavailable.".into())
                }
            }
            Self::SaveFilesTargets { picker, folder } => {
                #[cfg(target_os = "linux")]
                {
                    let state = lock(&run.desk.host.state);
                    let dialogs = state.dialogs.as_ref().ok_or("File chooser unavailable.")?;
                    json(&dialogs.save_files_targets(picker, &folder))
                }
                #[cfg(not(target_os = "linux"))]
                {
                    let _ = (picker, folder);
                    Err("File chooser unavailable.".into())
                }
            }
            Self::AnswerPicker {
                picker,
                paths,
                filter,
            } => {
                #[cfg(target_os = "linux")]
                {
                    let state = lock(&run.desk.host.state);
                    let dialogs = state.dialogs.as_ref().ok_or("File chooser unavailable.")?;
                    dialogs.answer(picker, paths, filter)?;
                    json(&true)
                }
                #[cfg(not(target_os = "linux"))]
                {
                    let _ = (picker, paths, filter);
                    Err("File chooser unavailable.".into())
                }
            }
            Self::CancelPicker { picker } => {
                #[cfg(target_os = "linux")]
                {
                    let state = lock(&run.desk.host.state);
                    if let Some(dialogs) = &state.dialogs {
                        dialogs.cancel(picker);
                    }
                    json(&true)
                }
                #[cfg(not(target_os = "linux"))]
                {
                    let _ = picker;
                    json(&true)
                }
            }
        }
    }
}
