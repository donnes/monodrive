use super::{Answer, json};
use crate::notify::{self, Action};
use serde::Deserialize;

#[derive(Deserialize)]
pub(super) enum Ask {
    /// Whether this dev build runs unattended (`MONODRIVE_UNATTENDED`).
    Unattended,
    /// Posts a macOS notification if not frontmost. Returns whether it was shown
    /// (and, when `check_allowed` is set, whether macOS permits notifications).
    Show {
        tag: String,
        title: String,
        body: String,
        #[serde(default)]
        actions: Vec<Action>,
        #[serde(default)]
        check_allowed: bool,
    },
    Dismiss {
        tag: String,
    },
    OpenSettings,
}

impl Ask {
    pub(super) fn answer(self) -> Answer {
        match self {
            Self::Unattended => json(&notify::unattended()),
            Self::Show {
                tag,
                title,
                body,
                actions,
                check_allowed,
            } => json(&notify::show(tag, title, body, actions, check_allowed)),
            Self::Dismiss { tag } => {
                notify::dismiss(&tag);
                json(&true)
            }
            Self::OpenSettings => {
                notify::open_settings()?;
                json(&true)
            }
        }
    }
}
