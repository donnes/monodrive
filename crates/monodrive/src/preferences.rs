//! What Settings edits. It lives in a global and is saved as JSON in
//! Monodrive's support folder.

use crate::app_icon::AppIcon;
use crate::background::{Effect, Scope};
use crate::workspace::Terminal;
use gpui::{App, Global, Task};
use monodrive_core::disk;
use monodrive_core::volumes::{Volume, VolumeId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// User overrides by command id: a shortcut, or `None` to turn it off.
pub type Shortcuts = std::collections::HashMap<String, Option<String>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    System,
    Dark,
    Light,
}

/// The size a new window opens at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WindowSize {
    /// 70% of the screen each way, centered.
    Reasonable,
    /// 90% of the screen each way, centered.
    AlmostFull,
    /// Where and how big the window was last.
    LastUsed,
}

/// A window frame in screen points, as saved for `WindowSize::LastUsed`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// How tall list rows are; their icons and text scale with them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RowSize {
    Small,
    Medium,
    Large,
}

impl RowSize {
    /// Row height, icon size and text size, in points.
    pub fn metrics(self) -> (f32, f32, f32) {
        match self {
            RowSize::Small => (24., 14., 12.),
            RowSize::Medium => (28., 16., 13.),
            RowSize::Large => (34., 20., 14.),
        }
    }
}

/// How a folder's files are laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum View {
    List,
    Grid,
    Columns,
}

/// What a folder's files are grouped under, as Finder's Group By.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GroupBy {
    Name,
    Modified,
    Size,
    Kind,
}

/// Grid icon sizes, in points.
pub const GRID_ICON_SIZES: std::ops::RangeInclusive<u32> = 48..=160;

/// Rounded insets the file list as a card; Boxy runs it full height.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkspaceStyle {
    Rounded,
    Boxy,
}

/// A drive or cloud folder in the sidebar's Locations, and a name for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedDrive {
    pub name: String,
    pub drive: Drive,
}

/// A row in the sidebar's Locations, and the name it goes by there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocationName {
    pub name: String,
    #[serde(flatten)]
    pub location: Location,
}

/// `location_names` as it's saved, or as `cloud_names` was: cloud folders'
/// names by path, before other locations could have one.
fn location_names<'de, D: serde::Deserializer<'de>>(
    from: D,
) -> Result<Vec<LocationName>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Saved {
        Locations(Vec<LocationName>),
        Cloud(BTreeMap<PathBuf, String>),
    }
    Ok(match Saved::deserialize(from)? {
        Saved::Locations(names) => names,
        Saved::Cloud(names) => names
            .into_iter()
            .map(|(path, name)| LocationName {
                name,
                location: Location::Drive(Drive::Path(path)),
            })
            .collect(),
    })
}

/// Which drive or cloud folder is hidden, wherever it mounts next.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Drive {
    /// A volume, by its UUID or a share's address.
    Volume(VolumeId),
    /// The startup disk, whose UUID a reinstall changes, a volume macOS
    /// gives no id, or a cloud folder: by where it is.
    Path(PathBuf),
}

impl Drive {
    pub fn of(volume: &Volume) -> Self {
        match &volume.id {
            Some(id) if !volume.startup => Drive::Volume(id.clone()),
            _ => Drive::Path(volume.mount.clone()),
        }
    }
}

/// A row in the sidebar's Locations, as its saved order names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Location {
    Drive(Drive),
    /// A saved SFTP server, by its id.
    Server(String),
    AirDrop,
    LocalSend,
}

/// Monocode's interface scale steps.
pub const UI_SCALE_PERCENTS: [u32; 16] = [
    50, 60, 70, 80, 90, 100, 110, 120, 130, 140, 150, 160, 170, 180, 190, 200,
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub show_hidden: bool,
    /// The thin bar under the files, with the path and the status.
    pub show_path_bar: bool,
    /// The Worktrees page has a row in the sidebar. ⌥⌘G opens it either way.
    pub show_worktrees: bool,
    /// What Locations leaves out, in the order it was hidden, each with
    /// what it was called, for Settings to list it while it isn't connected.
    /// A hidden drive stays mounted and opens by its path as before.
    pub hidden_drives: Vec<NamedDrive>,
    /// The order Locations' Edit put its rows in. Rows it doesn't name
    /// follow, in the order Locations lists them by default.
    pub location_order: Vec<Location>,
    pub theme: Theme,
    /// A preset from `palettes::PALETTES`, or `palettes::OMARCHY`.
    pub palette: String,
    /// `None` uses the palette's accent.
    pub accent: Option<u32>,
    pub hue: u32,
    pub saturation: u32,
    pub dark_lightness: u32,
    pub sidebar_opacity: u32,
    pub main_pane_glass: bool,
    /// Monodrive's own copy of the chosen image.
    pub background: Option<PathBuf>,
    pub background_effect: Effect,
    pub background_scope: Scope,
    /// Percent opacity in an empty folder.
    pub background_empty: u32,
    /// Percent opacity in a folder with items.
    pub background_folder: u32,
    pub workspace_style: WorkspaceStyle,
    /// `None` keeps the icon this build came with. Linux takes an app's icon
    /// from its desktop entry.
    #[cfg(target_os = "macos")]
    pub app_icon: Option<AppIcon>,
    /// The icon whose art sits behind the sidebar's top; `None` follows the
    /// app icon.
    pub sidebar_art: Option<AppIcon>,
    /// Percent; one of `UI_SCALE_PERCENTS`.
    pub ui_scale: u32,
    /// Points, within `SIDEBAR_WIDTHS`.
    pub sidebar_width: f32,
    /// Whether the sidebar is open.
    pub show_sidebar: bool,
    /// The sidebar's sections folded under their headings.
    pub collapsed: Collapsed,
    /// Whether the inspector is open, to the right of the panes.
    pub show_inspector: bool,
    pub terminal: Terminal,
    /// Shortcuts changed on the Keyboard page, by command id.
    pub shortcuts: Shortcuts,
    /// How folders are listed.
    pub sort: monodrive_core::entries::Sort,
    /// How folders are grouped, if they are.
    pub group: Option<GroupBy>,
    pub window_size: WindowSize,
    /// The last window frame, kept while `window_size` is `LastUsed`.
    pub window_frame: Option<Frame>,
    pub row_size: RowSize,
    pub view: View,
    /// Within `GRID_ICON_SIZES`.
    pub grid_icon: u32,
    /// The grid's names, sized as list rows are.
    pub grid_label: RowSize,
    /// Images show their pictures in the grid.
    pub thumbnails: bool,
    /// Suggest Names writes "Invoice 4471", not "invoice-4471".
    pub sentence_case_names: bool,
    /// A drag resting on a folder opens it.
    pub open_folders_while_dragging: bool,
    /// Agents may change files over MCP. The operation owner reads it from
    /// the saved file, by this name.
    pub agents_change_files: bool,
    /// Agents' MCP servers also offer places, servers, saved searches, Git,
    /// saved commands, edits and organize. `monodrive mcp` reads it from the
    /// saved file, by this name, when an agent session starts.
    pub agents_all_tools: bool,
    /// Which releases the updater offers.
    pub update_channel: monodrive_core::updates::Channel,
    /// The onboarding last finished; a later version can show itself again.
    pub onboarding_version: u32,
    /// Names Locations' rows go by in the sidebar instead of their own.
    #[serde(
        alias = "drive_names",
        alias = "cloud_names",
        deserialize_with = "location_names"
    )]
    pub location_names: Vec<LocationName>,
    /// LocalSend is in the sidebar, the menus and Share…, and agents can use
    /// it. Off, Monodrive makes no LocalSend key and never looks for devices.
    pub localsend: bool,
    /// Devices nearby running LocalSend may offer this Mac files, each one
    /// asked about in the window.
    pub localsend_receive: bool,
    /// Where received files go; `None` is Downloads.
    pub localsend_folder: Option<PathBuf>,
    /// What senders must type, if anything.
    pub localsend_pin: Option<String>,
    /// Monodrive posts notifications, each kind while its own switch is on,
    /// and only while another app is in front.
    pub notifications: bool,
    /// A LocalSend device offers this Mac something.
    pub notify_localsend_offers: bool,
    /// A LocalSend send or receive ended.
    pub notify_localsend_ended: bool,
    /// The startup disk went under the Overview's low line.
    pub notify_low_disk: bool,
    /// Clean worktrees together passed `notify_worktrees_over`.
    pub notify_worktrees: bool,
    /// In GB.
    pub notify_worktrees_over: u32,
    /// The user agreed to send anonymous usage events.
    pub share_usage: bool,
    /// The random ID those events go by, kept only while `share_usage` is on.
    pub usage_id: Option<String>,
}

/// The amounts, in GB, clean worktrees may pass before Monodrive says so.
pub const WORKTREE_LIMITS: [u32; 5] = [5, 10, 20, 50, 100];

/// Which of the sidebar's sections are folded, each on its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Collapsed {
    pub favorites: bool,
    pub locations: bool,
}

/// How narrow and wide the sidebar can be dragged.
pub const SIDEBAR_WIDTHS: std::ops::RangeInclusive<f32> = 160.0..=400.0;

impl Default for Preferences {
    /// Monocode's defaults: a neutral dark glass shell.
    fn default() -> Self {
        Self {
            show_hidden: false,
            show_path_bar: true,
            show_worktrees: false,
            hidden_drives: Vec::new(),
            location_order: Vec::new(),
            theme: Theme::Dark,
            palette: "default".into(),
            accent: None,
            hue: 240,
            saturation: 0,
            dark_lightness: 9,
            sidebar_opacity: 85,
            main_pane_glass: true,
            background: None,
            background_effect: Effect::None,
            background_scope: Scope::All,
            background_empty: 24,
            background_folder: 24,
            workspace_style: WorkspaceStyle::Rounded,
            #[cfg(target_os = "macos")]
            app_icon: None,
            sidebar_art: None,
            ui_scale: 100,
            sidebar_width: 240.,
            show_sidebar: true,
            collapsed: Collapsed::default(),
            show_inspector: false,
            terminal: Terminal::DEFAULT,
            shortcuts: Default::default(),
            sort: Default::default(),
            group: None,
            window_size: WindowSize::Reasonable,
            window_frame: None,
            row_size: RowSize::Medium,
            view: View::List,
            grid_icon: 72,
            grid_label: RowSize::Medium,
            thumbnails: true,
            sentence_case_names: false,
            open_folders_while_dragging: true,
            agents_change_files: true,
            agents_all_tools: false,
            update_channel: Default::default(),
            onboarding_version: 0,
            location_names: Vec::new(),
            localsend: false,
            localsend_receive: false,
            localsend_folder: None,
            localsend_pin: None,
            notifications: true,
            notify_localsend_offers: true,
            notify_localsend_ended: true,
            notify_low_disk: true,
            notify_worktrees: true,
            notify_worktrees_over: 20,
            share_usage: false,
            usage_id: None,
        }
    }
}

impl Global for Preferences {}

impl Preferences {
    pub fn restore_window(&mut self) {
        let defaults = Self::default();
        self.window_size = defaults.window_size;
        self.window_frame = defaults.window_frame;
        self.row_size = defaults.row_size;
        self.show_path_bar = defaults.show_path_bar;
        self.show_worktrees = defaults.show_worktrees;
        self.hidden_drives = defaults.hidden_drives;
        self.location_order = defaults.location_order;
        self.view = defaults.view;
        self.grid_icon = defaults.grid_icon;
        self.grid_label = defaults.grid_label;
        self.thumbnails = defaults.thumbnails;
        self.sentence_case_names = defaults.sentence_case_names;
        self.open_folders_while_dragging = defaults.open_folders_while_dragging;
    }

    pub fn restore_general(&mut self) {
        let defaults = Self::default();
        self.show_hidden = defaults.show_hidden;
        self.sort = defaults.sort;
        self.group = defaults.group;
        self.terminal = defaults.terminal;
        self.update_channel = defaults.update_channel;
        self.localsend = defaults.localsend;
        self.localsend_receive = defaults.localsend_receive;
        self.localsend_folder = defaults.localsend_folder;
        self.localsend_pin = defaults.localsend_pin;
        self.set_share_usage(defaults.share_usage);
    }

    /// Turning it off forgets the ID, so turning it back on starts a new one.
    pub fn set_share_usage(&mut self, on: bool) {
        self.share_usage = on;
        if !on {
            self.usage_id = None;
        } else if self.usage_id.is_none() {
            self.usage_id = Some(monodrive_core::usage::new_id());
        }
    }

    pub fn restore_notifications(&mut self) {
        let defaults = Self::default();
        self.notifications = defaults.notifications;
        self.notify_localsend_offers = defaults.notify_localsend_offers;
        self.notify_localsend_ended = defaults.notify_localsend_ended;
        self.notify_low_disk = defaults.notify_low_disk;
        self.notify_worktrees = defaults.notify_worktrees;
        self.notify_worktrees_over = defaults.notify_worktrees_over;
    }

    /// Where LocalSend saves what it receives.
    pub fn localsend_save_to(&self) -> PathBuf {
        self.localsend_folder
            .clone()
            .unwrap_or_else(|| crate::home().join("Downloads"))
    }

    /// The icon whose art sits behind the sidebar's top: the one picked, or
    /// else the app's icon.
    pub fn shown_sidebar_art(&self) -> Option<AppIcon> {
        #[cfg(target_os = "macos")]
        let icon = self.app_icon.or(AppIcon::bundled());
        #[cfg(not(target_os = "macos"))]
        let icon = AppIcon::bundled();
        self.sidebar_art.or(icon)
    }

    /// Everything on the Appearance page. What other pages own, and the
    /// sidebar's width, stay; a setting added outside Appearance belongs here.
    pub fn restore_appearance(&mut self) {
        *self = Self {
            show_hidden: self.show_hidden,
            sidebar_width: self.sidebar_width,
            show_sidebar: self.show_sidebar,
            collapsed: self.collapsed,
            show_inspector: self.show_inspector,
            terminal: self.terminal,
            shortcuts: std::mem::take(&mut self.shortcuts),
            sort: self.sort,
            group: self.group,
            window_size: self.window_size,
            window_frame: self.window_frame,
            row_size: self.row_size,
            show_path_bar: self.show_path_bar,
            show_worktrees: self.show_worktrees,
            hidden_drives: std::mem::take(&mut self.hidden_drives),
            location_order: std::mem::take(&mut self.location_order),
            view: self.view,
            grid_icon: self.grid_icon,
            grid_label: self.grid_label,
            thumbnails: self.thumbnails,
            sentence_case_names: self.sentence_case_names,
            open_folders_while_dragging: self.open_folders_while_dragging,
            agents_change_files: self.agents_change_files,
            agents_all_tools: self.agents_all_tools,
            update_channel: self.update_channel,
            onboarding_version: self.onboarding_version,
            location_names: std::mem::take(&mut self.location_names),
            localsend: self.localsend,
            localsend_receive: self.localsend_receive,
            localsend_folder: self.localsend_folder.take(),
            localsend_pin: self.localsend_pin.take(),
            notifications: self.notifications,
            notify_localsend_offers: self.notify_localsend_offers,
            notify_localsend_ended: self.notify_localsend_ended,
            notify_low_disk: self.notify_low_disk,
            notify_worktrees: self.notify_worktrees,
            notify_worktrees_over: self.notify_worktrees_over,
            share_usage: self.share_usage,
            usage_id: self.usage_id.take(),
            ..Self::default()
        };
        self.wear_desktop_theme();
    }

    /// On the Omarchy preset, moves the color sliders to the theme Omarchy
    /// applied, which may not be the one they were saved with.
    pub fn follow_desktop_theme(&mut self) {
        #[cfg(target_os = "linux")]
        if self.palette == crate::palettes::OMARCHY && crate::palettes::omarchy().is_some() {
            self.apply_palette(crate::palettes::OMARCHY);
        }
    }

    /// On Omarchy, its theme, light or dark as the desktop is.
    fn wear_desktop_theme(&mut self) {
        #[cfg(target_os = "linux")]
        if crate::palettes::omarchy().is_some() {
            self.theme = Theme::System;
            self.apply_palette(crate::palettes::OMARCHY);
        }
    }

    /// The background's opacity in a folder, or 0 where it doesn't show.
    pub fn background_opacity(&self, empty: bool) -> f32 {
        let percent = match (self.background_scope, empty) {
            (Scope::Empty, false) => 0,
            (_, true) => self.background_empty,
            (_, false) => self.background_folder,
        };
        percent.min(100) as f32 / 100.
    }

    /// The next interface scale step up or down, or 100% for `0`.
    pub fn step_ui_scale(&mut self, step: i32) {
        self.ui_scale = match step {
            0 => 100,
            1 => UI_SCALE_PERCENTS
                .into_iter()
                .find(|&p| p > self.ui_scale)
                .unwrap_or(self.ui_scale),
            _ => UI_SCALE_PERCENTS
                .into_iter()
                .rev()
                .find(|&p| p < self.ui_scale)
                .unwrap_or(self.ui_scale),
        };
    }

    /// Picks a preset and moves the color sliders to its surface tint.
    pub fn apply_palette(&mut self, id: &str) {
        // design: reads the preset's own color, not one the UI paints.
        let surface: gpui::Hsla = gpui::rgb(crate::palettes::tint(id)).into();
        self.hue = (surface.h * 360.).round() as u32;
        self.saturation = (surface.s * 100.).round() as u32;
        self.dark_lightness = ((surface.l * 100.).round() as u32).min(30);
        self.palette = id.into();
    }
}

fn path() -> Option<PathBuf> {
    Some(monodrive_core::support_dir()?.join("settings.json"))
}

/// Reads saved preferences. A missing or unreadable file means defaults,
/// wearing Omarchy's theme on Omarchy, and fields an older file lacks take
/// theirs. An effect this platform doesn't draw becomes None.
pub fn load() -> Preferences {
    read(path().and_then(|path| std::fs::read(path).ok()))
}

fn read(saved: Option<Vec<u8>>) -> Preferences {
    let mut prefs: Preferences = saved
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_else(|| {
            let mut prefs = Preferences::default();
            prefs.wear_desktop_theme();
            prefs
        });
    prefs.follow_desktop_theme();
    if !Effect::OFFERED.contains(&prefs.background_effect) {
        prefs.background_effect = Effect::None;
    }
    prefs
}

/// Where preferences are saved. `init` sets it; without it, as in tests
/// and benchmarks, changes stay in memory and never touch the user's file.
struct Store(PathBuf);
impl Global for Store {}

fn save(path: &Path, prefs: &Preferences) {
    let Ok(json) = serde_json::to_vec_pretty(prefs) else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = disk::replace_file(path, &json);
}

/// The save waiting out a burst of changes, such as a slider drag.
struct PendingSave(#[allow(dead_code)] Task<()>);
impl Global for PendingSave {}

const SAVE_DELAY: Duration = Duration::from_millis(300);

pub fn init(cx: &mut App) {
    cx.set_global(load());
    let Some(path) = path() else { return };
    cx.set_global(Store(path));
    // A save still waiting when the app quits would be lost.
    cx.on_app_quit(|cx| {
        let prefs = cx.global::<Preferences>().clone();
        let path = cx.global::<Store>().0.clone();
        async move { save(&path, &prefs) }
    })
    .detach();
}

/// Changes preferences, repaints whatever observes them, and saves shortly
/// after, off the UI thread.
pub fn update(cx: &mut App, change: impl FnOnce(&mut Preferences)) {
    let mut prefs = cx.global::<Preferences>().clone();
    change(&mut prefs);
    if prefs == *cx.global::<Preferences>() {
        return;
    }
    cx.set_global(prefs.clone());
    let Some(path) = cx.try_global::<Store>().map(|store| store.0.clone()) else {
        return;
    };
    let timer = cx.background_executor().timer(SAVE_DELAY);
    // Replacing the pending save drops it, so only the last change is written.
    let task = cx.background_executor().spawn(async move {
        timer.await;
        save(&path, &prefs);
    });
    cx.set_global(PendingSave(task));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn the_omarchy_preset_opens_in_the_theme_applied_while_monodrive_was_closed() {
        let tokyo_night: monodrive_core::omarchy::Colors = serde_json::from_str(
            r##"{"background": "#1a1b26", "foreground": "#a9b1d6", "accent": "#7aa2f7"}"##,
        )
        .unwrap();
        crate::palettes::wear_omarchy(crate::palettes::Desktop::from(&tokyo_night));
        let saved_under_gruvbox =
            br#"{"palette": "omarchy", "hue": 0, "saturation": 0, "dark_lightness": 16}"#;
        let prefs = read(Some(saved_under_gruvbox.to_vec()));
        assert_eq!(
            (prefs.hue, prefs.saturation, prefs.dark_lightness),
            (235, 19, 13)
        );
    }

    #[test]
    fn the_sidebar_its_sections_and_the_inspector_are_kept_and_older_files_show_only_the_sidebar() {
        let closed = Preferences {
            show_sidebar: false,
            show_inspector: true,
            collapsed: Collapsed {
                favorites: false,
                locations: true,
            },
            ..Default::default()
        };
        let saved = serde_json::to_vec(&closed).unwrap();
        let read: Preferences = serde_json::from_slice(&saved).unwrap();
        assert!(!read.show_sidebar);
        assert!(read.show_inspector);
        assert_eq!(read.collapsed, closed.collapsed);
        let older: Preferences = serde_json::from_slice(b"{}").unwrap();
        assert!(older.show_sidebar);
        assert!(!older.show_inspector);
        assert_eq!(older.collapsed, Collapsed::default());
        assert_eq!(older.terminal, Terminal::DEFAULT);
        assert_eq!(
            serde_json::to_string(&Terminal::Apple).unwrap(),
            r#""terminal""#
        );
        let apple: Terminal = serde_json::from_str(r#""terminal""#).unwrap();
        assert_eq!(apple, Terminal::Apple);
    }

    #[test]
    fn names_older_files_saved_read_as_location_names_and_read_back() {
        let cloud = LocationName {
            name: "Work".into(),
            location: Location::Drive(Drive::Path("/cloud/Drive".into())),
        };
        let older: Preferences = serde_json::from_str(
            r#"{"cloud_names": {"/cloud/Drive": "Work"}, "show_hidden": true}"#,
        )
        .unwrap();
        assert_eq!(older.location_names, std::slice::from_ref(&cloud));
        assert!(older.show_hidden);
        let drives: Preferences = serde_json::from_str(
            r#"{"drive_names": [{"name": "Work", "drive": {"path": "/cloud/Drive"}}]}"#,
        )
        .unwrap();
        assert_eq!(drives.location_names, std::slice::from_ref(&cloud));
        let named = Preferences {
            location_names: vec![
                cloud,
                LocationName {
                    name: "Backup".into(),
                    location: Location::Drive(Drive::Volume(VolumeId::Uuid("B".into()))),
                },
                LocationName {
                    name: "PC".into(),
                    location: Location::Server("donnes-pc".into()),
                },
            ],
            ..Default::default()
        };
        let saved = serde_json::to_vec(&named).unwrap();
        let read: Preferences = serde_json::from_slice(&saved).unwrap();
        assert_eq!(read.location_names, named.location_names);
    }

    #[test]
    fn turning_usage_off_forgets_its_id_and_turning_it_on_makes_a_new_one() {
        let mut prefs = Preferences::default();
        prefs.set_share_usage(true);
        let first = prefs.usage_id.clone().unwrap();
        prefs.set_share_usage(true);
        assert_eq!(prefs.usage_id.as_deref(), Some(first.as_str()));
        prefs.restore_general();
        assert_eq!(
            (prefs.share_usage, prefs.usage_id.as_deref()),
            (false, None)
        );
        prefs.set_share_usage(true);
        assert_ne!(prefs.usage_id, Some(first));
    }

    #[test]
    fn restoring_appearance_leaves_other_pages_alone() {
        let mut prefs = Preferences {
            show_hidden: true,
            hue: 30,
            ui_scale: 150,
            sidebar_width: 300.,
            shortcuts: [("browser::Back".to_string(), Some("cmd-b".to_string()))].into(),
            ..Default::default()
        };
        let kept = (
            prefs.show_hidden,
            prefs.sidebar_width,
            prefs.shortcuts.clone(),
        );
        prefs.restore_appearance();
        assert_eq!(
            (prefs.show_hidden, prefs.sidebar_width, prefs.shortcuts),
            kept
        );
        assert_eq!((prefs.hue, prefs.ui_scale), (240, 100));
    }
}
