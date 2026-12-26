use crate::{bridge::media, details, drag, file_icons, onboarding, platform, settings, sharing};
use monodrive_core::{
    ops,
    reveal::{self, Asker},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

#[derive(Deserialize)]
pub(crate) struct Request {
    pub(crate) id: u64,
    pub(crate) task: Task,
}

#[derive(Serialize)]
pub(crate) enum OpenTarget {
    #[cfg(target_os = "linux")]
    Window {
        folder: PathBuf,
    },
    Reveal {
        moves: Vec<reveal::Move>,
    },
}

impl OpenTarget {
    pub(crate) fn of(paths: Vec<PathBuf>, from: Asker) -> Self {
        #[cfg(target_os = "linux")]
        if from == Asker::Launch {
            return Self::Window {
                folder: monodrive_core::expand_home("~"),
            };
        }
        Self::Reveal {
            moves: reveal::targets(paths, from),
        }
    }
}

#[derive(Clone)]
pub(crate) struct Sender {
    deliver: Arc<dyn Fn(u64, Event) + Send + Sync>,
    reviews: Arc<Mutex<HashMap<u64, Pending>>>,
}

impl Sender {
    pub(crate) fn new(deliver: impl Fn(u64, Event) + Send + Sync + 'static) -> Self {
        Self {
            deliver: Arc::new(deliver),
            reviews: Arc::default(),
        }
    }

    pub(crate) fn post(&self, id: u64, event: Event) {
        (self.deliver)(id, event)
    }

    pub(crate) fn hold(&self, id: u64, request: Pending) {
        self.reviews
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, request);
    }

    pub(crate) fn take(&self, id: u64) -> Option<Pending> {
        self.reviews
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id)
    }
}

pub(crate) enum Pending {
    Operation(ops::Request),
}

#[derive(Serialize)]
pub(crate) enum PagesEvent {
    DuplicatesProgress { items: u64, read: u64 },
}

#[derive(Deserialize)]
pub(crate) enum Task {
    Dismiss { token: u64 },
    Picture { path: PathBuf, edge: u32 },
    Icon { art: file_icons::Art, pixels: u32 },
    PdfPage { path: PathBuf, page: u32, edge: u32 },
    SettingsOp { op: settings::PictureTask },
}

#[derive(Serialize)]
pub(crate) enum Event {
    Pages {
        event: PagesEvent,
    },
    Onboarding {
        event: onboarding::Event,
    },
    #[cfg(target_os = "macos")]
    Notify {
        event: crate::notify::Event,
    },
    #[cfg(target_os = "linux")]
    OmarchyChanged,
    Appearance {
        light: bool,
    },
    Drag {
        drag: drag::Dragged,
    },
    OpenWindow {
        target: OpenTarget,
    },
    #[cfg(target_os = "linux")]
    Picker {
        dialog: platform::Dialog,
    },
    #[cfg(target_os = "linux")]
    PickerClosed {
        picker: u64,
    },
    #[serde(skip)]
    Picture(Option<details::Picture>),
    #[serde(skip)]
    VideoFrame(media::VideoFrame),
    FolderChanged {
        path: PathBuf,
    },
    PlacesChanged,
    JournalChanged,
    Share {
        event: sharing::Event,
    },
    Done,
    Failed {
        error: String,
    },
}

/// Decodes or draws what the window shows.
pub(crate) fn draw(task: Task) -> Result<Event, String> {
    Ok(match task {
        Task::Dismiss { .. } => Event::Done,
        Task::Picture { path, edge } => Event::Picture(details::image(&path, edge)),
        // The window counts pages from 0.
        Task::PdfPage { path, page, edge } => {
            Event::Picture(details::pdf_page(&path, page + 1, edge))
        }
        Task::Icon { art, pixels } => Event::Picture(file_icons::render(&art, pixels)),
        Task::SettingsOp { op } => settings::run_picture(op),
    })
}
