//! What Linux knows about an item beyond `lstat`: its kind, from the shared
//! MIME database, and the volume holding it.

#[cfg(feature = "rules")]
use super::OnVolume;
use super::Resources;
use std::path::Path;
use std::time::SystemTime;

impl Resources {
    #[cfg(feature = "rules")]
    pub(super) fn of(path: &Path) -> Self {
        let kind_name = if path.is_dir() {
            None
        } else {
            crate::apps::mime_by_name(path).and_then(|mime| describe(&mime))
        };
        let volumes = crate::volumes::all();
        Self {
            kind_name,
            volume: crate::volumes::holding(&volumes, path).map(|volume| OnVolume {
                name: volume.name.clone(),
                mount: volume.mount.clone(),
            }),
            ..Self::default()
        }
    }

    #[cfg(not(feature = "rules"))]
    pub(super) fn of(_path: &Path) -> Self {
        Self::default()
    }
}

/// The MIME database's own description of a type, such as "Plain text
/// document", in Title Case as macOS writes kinds.
#[cfg(feature = "rules")]
fn describe(mime: &str) -> Option<String> {
    let xml = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into())
        .split(':')
        .find_map(|dir| {
            std::fs::read_to_string(Path::new(dir).join("mime").join(format!("{mime}.xml"))).ok()
        })?;
    let start = xml.find("<comment>")? + "<comment>".len();
    let comment = &xml[start..start + xml[start..].find("</comment>")?];
    let word = |word: &str| {
        let mut chars = word.chars();
        chars
            .next()
            .map(|first| first.to_uppercase().chain(chars).collect::<String>())
            .unwrap_or_default()
    };
    Some(comment.split(' ').map(word).collect::<Vec<_>>().join(" "))
}

/// Linux records no date an item was opened, and its access time moves
/// whenever anything reads it.
pub(super) fn last_opened(_path: &Path) -> Option<SystemTime> {
    None
}
