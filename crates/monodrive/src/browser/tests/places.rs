//! The sidebar, the Trash, Recents, Connect to Server and the command palette,
//! driven through the real `Browser` over temp folders. `Fake` stands in for the system, so
//! nothing here mounts or ejects anything, and `Store` is a temp folder's.

use super::*;
use crate::browser::pane::Unavailable;
use crate::browser::sidebar::Row;
use crate::browser::*;
use crate::palette::PaletteView;
use crate::preferences::{Drive, Location, LocationName, View};
use crate::session::{self, PaneState, Session, Shows, StopState};
use crate::system::Drives;
use gpui::{Action, Keystroke, Modifiers, Pixels, TestAppContext, VisualTestContext, point};
use monodrive_core::Origin;
use monodrive_core::cloud::{CloudFolder, Quota};
use monodrive_core::entries::Sort;
use monodrive_core::entries::{Entry, Kind};
use monodrive_core::index::Found;
use monodrive_core::paths;
use monodrive_core::places::{Favorite, Pinned, Store};
use monodrive_core::search::Search;
use monodrive_core::servers::Cancel;
use monodrive_core::volumes::{Volume, VolumeId};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;

mod pages;
mod palette;
mod restore;

#[derive(Default)]
pub(super) struct Fake {
    /// Folders that would raise a privacy prompt.
    gated: Mutex<Vec<PathBuf>>,
    volumes: Mutex<Vec<Volume>>,
    /// Why the next eject is refused.
    refusal: Mutex<Option<String>>,
    ejected: Mutex<Vec<PathBuf>>,
    /// What the next mount answers.
    mounted: Mutex<Option<Result<PathBuf, String>>>,
    pub(super) opened: Mutex<Vec<PathBuf>>,
    pub(super) cloud: Mutex<Vec<CloudFolder>>,
    cloud_free: Mutex<HashMap<PathBuf, Quota>>,
    /// What the index finds, whatever's asked.
    files: Mutex<Vec<Entry>>,
    /// The paths whose device was asked for, in order.
    devices_asked: Mutex<Vec<PathBuf>>,
    /// What a search in the window finds, by what's typed.
    pub(super) found: Mutex<HashMap<String, Found>>,
    /// The searches that ran, in order.
    pub(super) searched: Mutex<Vec<Search>>,
}

impl Drives for Fake {
    fn list(&self) -> Vec<Volume> {
        self.volumes.lock().unwrap().clone()
    }

    fn eject(&self, mount: &Path, _: &mut ops::Client) -> Result<String, String> {
        if let Some(why) = self.refusal.lock().unwrap().take() {
            return Err(why);
        }
        self.ejected.lock().unwrap().push(mount.into());
        self.volumes.lock().unwrap().retain(|v| v.mount != mount);
        Ok("Ejected it.".into())
    }

    fn mount(&self, _: &str, _: &Arc<Cancel>) -> Result<PathBuf, String> {
        self.mounted.lock().unwrap().take().expect("a mount answer")
    }

    fn open(&self, path: &Path, _: &App) {
        self.opened.lock().unwrap().push(path.into());
    }

    fn needs_consent(&self, path: &Path) -> bool {
        monodrive_core::sizes::leads_into(path, &self.gated.lock().unwrap())
    }

    /// Which made-up volume holds where `path` really leads.
    fn device(&self, path: &Path) -> Option<u64> {
        self.devices_asked.lock().unwrap().push(path.into());
        let real = monodrive_core::paths::canonical(path).ok()?;
        let volumes = self.volumes.lock().unwrap();
        let holder = monodrive_core::volumes::holding(&volumes, &real)?;
        let ix = volumes.iter().position(|v| v.mount == holder.mount)?;
        Some(ix as u64)
    }

    fn cloud(&self) -> Vec<CloudFolder> {
        self.cloud.lock().unwrap().clone()
    }

    fn cloud_free(&self, folder: &CloudFolder) -> Option<Quota> {
        self.cloud_free.lock().unwrap().get(&folder.path).copied()
    }

    fn find_files(
        &self,
        _: &OnceLock<Result<Index, String>>,
        _: &str,
        _: usize,
    ) -> Result<Vec<Entry>, String> {
        Ok(self.files.lock().unwrap().clone())
    }

    fn search<'a>(
        &self,
        _: &dyn Fn() -> Result<&'a Index, String>,
        search: &Search,
        _: usize,
    ) -> Result<Found, String> {
        self.searched.lock().unwrap().push(search.clone());
        let found = self.found.lock().unwrap().get(&search.text).cloned();
        found.ok_or_else(|| format!("Nothing made up for {}.", search.text))
    }
}

fn volume(name: &str, mount: &Path, id: &str, total: u64, free: u64) -> Volume {
    Volume {
        name: name.into(),
        mount: mount.into(),
        disk: None,
        id: Some(VolumeId::Uuid(id.into())),
        total,
        free,
        read_only: false,
        network: false,
        ejectable: true,
        removable: true,
        startup: false,
        system: None,
    }
}

pub(super) fn startup() -> Volume {
    Volume {
        ejectable: false,
        removable: false,
        startup: true,
        ..volume(
            "Macintosh HD",
            &monodrive_core::paths::startup_disk(),
            "root",
            1000,
            400,
        )
    }
}

pub(super) struct World {
    /// Keeps the store's and the Trash's folder.
    pub(super) dir: tempfile::TempDir,
    pub(super) store: Store,
    pub(super) fake: Arc<Fake>,
    volumes_changed: async_channel::Sender<()>,
    lists_changed: async_channel::Sender<()>,
    volume_changes: async_channel::Receiver<()>,
    list_changes: async_channel::Receiver<()>,
}

/// Isolated places with `volumes` mounted, set as the app's. Call it before
/// `browse`, which is when the sidebar first reads them.
pub(super) fn world(volumes: Vec<Volume>, cx: &mut TestAppContext) -> World {
    let dir = tempfile::tempdir().unwrap();
    let real = paths::canonical(dir.path()).unwrap();
    let store = Store {
        places: real.join("support/places.json"),
        recents: real.join("support/recents.json"),
    };
    let trash = real.join("Trash");
    std::fs::create_dir(&trash).unwrap();
    let fake = Arc::new(Fake {
        volumes: Mutex::new(volumes),
        ..Fake::default()
    });
    let places = Places {
        previews: real.join("previews"),
        remote: Arc::new(monodrive_core::remote::Connections::new(
            store.clone(),
            local_sftp(&["changed.example"]),
        )),
        store: store.clone(),
        trash: trash.clone(),
        home: real.clone(),
        drives: fake.clone(),
        applications: vec![real.join("Applications")],
        root: real.join("disk"),
    };
    cx.update(|cx| cx.set_global(places));
    let (volumes_changed, volume_changes) = async_channel::unbounded();
    let (lists_changed, list_changes) = async_channel::unbounded();
    World {
        dir,
        store,
        fake,
        volumes_changed,
        lists_changed,
        volume_changes,
        list_changes,
    }
}

/// A browser on `folder` that hears `world`'s watches.
pub(super) fn open<'a>(
    world: &World,
    folder: &Path,
    cx: &'a mut TestAppContext,
) -> (Entity<Browser>, &'a mut VisualTestContext) {
    let (browser, cx) = browse(folder, cx);
    browser.update(cx, |browser, cx| {
        browser.hear_places(
            (),
            world.volume_changes.clone(),
            world.list_changes.clone(),
            cx,
        );
    });
    cx.run_until_parked();
    (browser, cx)
}

/// The favorites as the sidebar last read them.
fn favorites(browser: &Entity<Browser>, cx: &mut VisualTestContext) -> Vec<PathBuf> {
    browser.read_with(cx, |browser, _| {
        let places = &browser.sidebar.places;
        places.iter().map(|p| p.favorite.path.clone()).collect()
    })
}

fn saved(store: &Store) -> Vec<PathBuf> {
    let places = store.places(&[startup()]).unwrap();
    places.into_iter().map(|p| p.favorite.path).collect()
}

fn on_screen(cx: &mut VisualTestContext, selector: &str) -> bool {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds(selector.to_string().leak()).is_some()
}

pub(super) fn press_on(cx: &mut VisualTestContext, selector: &str) {
    click(cx, selector.to_string().leak());
}

pub(super) fn center(cx: &mut VisualTestContext, selector: &str) -> Point<Pixels> {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.debug_bounds(selector.to_string().leak())
        .unwrap()
        .center()
}

fn here(browser: &Entity<Browser>, cx: &mut VisualTestContext) -> PathBuf {
    in_pane(browser, cx, |browser, _| browser.folder().to_path_buf())
}

/// Pins two folders ahead of the default favorites and returns them.
fn two_favorites(world: &World) -> (PathBuf, PathBuf) {
    let root = paths::canonical(world.dir.path()).unwrap();
    let (one, two) = (root.join("One"), root.join("Two"));
    for folder in [&one, &two] {
        std::fs::create_dir(folder).unwrap();
    }
    let volumes = [startup()];
    world.store.pin(&one, Some(0), &volumes).unwrap();
    world.store.pin(&two, Some(1), &volumes).unwrap();
    (one, two)
}

#[gpui::test]
fn drives_show_how_full_each_is_with_marks_and_follow_the_watch(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    let locked = Volume {
        read_only: true,
        ..volume("Installer", "/Volumes/Installer".as_ref(), "I", 100, 0)
    };
    let world = world(
        vec![
            startup(),
            volume("Backup", "/Volumes/Backup".as_ref(), "B", 1000, 250),
            locked,
        ],
        cx,
    );
    let (browser, cx) = open(&world, &project, cx);
    let names = |browser: &Entity<Browser>, cx: &mut VisualTestContext| {
        browser.read_with(cx, |browser, _| {
            let volumes = &browser.sidebar.volumes;
            volumes.iter().map(|v| v.name.clone()).collect::<Vec<_>>()
        })
    };
    assert_eq!(names(&browser, cx), ["Macintosh HD", "Backup", "Installer"]);
    assert!(on_screen(cx, "volume-bar-1"));
    let bar = cx.debug_bounds("volume-bar-1").unwrap().size.width.as_f32();
    let used = cx
        .debug_bounds("volume-used-1")
        .unwrap()
        .size
        .width
        .as_f32();
    assert!((used / bar - 0.75).abs() < 0.01, "{used} of {bar}");
    // Only the read-only one is marked; the startup disk has no Eject.
    assert!(on_screen(cx, "read-only-2"));
    assert!(!on_screen(cx, "read-only-1"));
    assert!(!on_screen(cx, "volume-eject-0"));
    assert!(on_screen(cx, "volume-eject-1"));
    // The status line has the space of the volume the folder is on.
    let space = in_pane(&browser, cx, |pane, _| pane.chrome.space.clone());
    assert_eq!(space, Some(format!("{} free", format_bytes(400),)));

    // Nothing new is listed until the watch speaks: no polling.
    world.fake.volumes.lock().unwrap().truncate(2);
    cx.run_until_parked();
    assert_eq!(names(&browser, cx).len(), 3);
    world.volumes_changed.try_send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(names(&browser, cx), ["Macintosh HD", "Backup"]);
    assert!(!on_screen(cx, "volume-bar-2"));
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn favorites_and_locations_fold_on_their_own_and_the_keys_skip_what_is_folded(
    cx: &mut TestAppContext,
) {
    let (_dir, project) = folder();
    let world = world(
        vec![
            startup(),
            volume("Backup", "/Volumes/Backup".as_ref(), "B", 1000, 250),
        ],
        cx,
    );
    let (browser, cx) = open(&world, &project, cx);
    let favorites = favorites(&browser, cx).len();
    assert!(favorites > 0);
    let row = |cx: &mut VisualTestContext, ix| browser.read_with(cx, |b, _| b.row_at(ix));
    let folded =
        |cx: &mut VisualTestContext| cx.update(|_, cx| cx.global::<Preferences>().collapsed);

    // Folded, Favorites' rows and Edit go, with the Edit session, and
    // Locations follow Recents.
    let editing =
        |cx: &mut VisualTestContext| browser.read_with(cx, |b, _| b.sidebar.editing_favorites);
    cx.dispatch_action(EditFavorites);
    assert!(editing(cx));
    press_on(cx, "favorites-toggle");
    assert!(folded(cx).favorites && !folded(cx).locations);
    assert!(!editing(cx));
    assert!(!on_screen(cx, "favorites-edit"));
    // Edit Favorites can't start a session nobody sees.
    cx.dispatch_action(EditFavorites);
    assert!(!editing(cx));
    assert_eq!(row(cx, 2), Some(Row::Volume(0)));
    assert_eq!(row(cx, 3), Some(Row::Volume(1)));
    assert_eq!(row(cx, 4), Some(Row::AirDrop));
    assert!(on_screen(cx, "place-4"));
    assert!(!on_screen(cx, "place-5"));
    // LocalSend follows AirDrop once Settings turns it on.
    assert_eq!(row(cx, 5), None);
    cx.update(|_, cx| crate::preferences::update(cx, |p| p.localsend = true));
    cx.run_until_parked();
    assert_eq!(row(cx, 5), Some(Row::LocalSend));
    assert!(on_screen(cx, "place-5"));
    cx.update(|_, cx| crate::preferences::update(cx, |p| p.localsend = false));
    cx.run_until_parked();
    assert!(!on_screen(cx, "place-5"));

    // With both folded, the keys stop at Recents.
    press_on(cx, "locations-toggle");
    assert!(folded(cx).favorites && folded(cx).locations);
    assert!(!on_screen(cx, "place-2"));
    browser.update_in(cx, |b, window, cx| {
        b.sidebar_cursor = 1;
        window.focus(&b.sidebar_focus, cx);
    });
    press(cx, "down");
    assert_eq!(browser.read_with(cx, |b, _| b.sidebar_cursor), 1);

    // Favorites come back on their own, with Locations still folded.
    press_on(cx, "favorites-toggle");
    assert!(!folded(cx).favorites && folded(cx).locations);
    assert_eq!(row(cx, 2), Some(Row::Favorite(0)));
    assert_eq!(row(cx, favorites + 2), None);
    assert!(on_screen(cx, &format!("place-{}", favorites + 1)));
    assert!(!on_screen(cx, &format!("place-{}", favorites + 2)));
    assert!(!editing(cx));
}

#[gpui::test]
fn the_startup_disk_leads_locations_with_cloud_folders_then_drives_after_it(
    cx: &mut TestAppContext,
) {
    let (_dir, project) = folder();
    let ext = tempfile::tempdir().unwrap();
    let drive = paths::canonical(ext.path()).unwrap();
    let world = world(vec![startup(), volume("Backup", &drive, "B", 100, 10)], cx);
    let icloud = project.join("Library/Mobile Documents/com~apple~CloudDocs");
    std::fs::create_dir_all(&icloud).unwrap();
    *world.fake.cloud.lock().unwrap() = vec![
        CloudFolder {
            name: "iCloud Drive".into(),
            path: icloud.clone(),
        },
        CloudFolder {
            name: "ProtonDrive".into(),
            path: project.join("zeta"),
        },
    ];
    world
        .fake
        .cloud_free
        .lock()
        .unwrap()
        .insert(icloud.clone(), Quota::Free(5_000_000_000));
    let owned = own(cx);
    let (browser, cx) = open(&world, &project, cx);
    // iCloud Drive says what's left; the other provider has no line for it.
    assert!(on_screen(cx, "cloud-free-0"));
    assert!(!on_screen(cx, "cloud-free-1"));
    assert!(!on_screen(cx, "cloud-failed-1"));
    let first = favorites(&browser, cx).len() + 2;
    let rows: Vec<_> = (first..first + 4)
        .map(|ix| browser.read_with(cx, |b, _| b.row_at(ix)))
        .collect();
    let expected = [Row::Volume(0), Row::Cloud(0), Row::Cloud(1), Row::Volume(1)];
    assert_eq!(rows, expected.map(Some));
    press_on(cx, &format!("place-{}", first + 2));
    assert_eq!(here(&browser, cx), project.join("zeta"));
    // From the cloud folder that's open, the keys go on to the drives.
    let focus_sidebar = |cx: &mut VisualTestContext| {
        browser.update_in(cx, |b, window, cx| window.focus(&b.sidebar_focus, cx));
        cx.run_until_parked();
    };
    focus_sidebar(cx);
    press(cx, "up enter");
    assert_eq!(here(&browser, cx), icloud.clone());
    focus_sidebar(cx);
    press(cx, "down down cmd-e");
    assert_eq!(*world.fake.ejected.lock().unwrap(), vec![drive]);

    world
        .fake
        .cloud_free
        .lock()
        .unwrap()
        .insert(icloud.clone(), Quota::Failed);
    browser.update(cx, |b, cx| b.load_volumes(cx));
    cx.run_until_parked();
    assert!(on_screen(cx, "cloud-failed-0"));
    assert!(!on_screen(cx, "cloud-free-0"));
    release(owned, cx);
}

#[gpui::test]
fn a_cloud_folder_takes_a_name_of_its_own_and_gives_it_back(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    let world = world(vec![startup()], cx);
    let drive = project.join("docs");
    *world.fake.cloud.lock().unwrap() = vec![CloudFolder {
        name: "GoogleDrive-me@acme.com".into(),
        path: drive.clone(),
    }];
    let (browser, cx) = open(&world, &project, cx);
    let names = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| cx.global::<Preferences>().location_names.clone())
    };
    let named = |name: &str| {
        vec![LocationName {
            name: name.into(),
            location: Location::Drive(Drive::Path(drive.clone())),
        }]
    };
    let renaming =
        |cx: &mut VisualTestContext| browser.read_with(cx, |b, _| b.sidebar.renaming.is_some());
    let first = favorites(&browser, cx).len() + 2;
    // A favorite's menu has no Rename Location; the cloud folder's does.
    let row = center(cx, &format!("place-{}", first - 1));
    right_click(cx, row);
    assert!(!menu(&browser, cx).unwrap().0.contains(&"Rename Location"));
    press(cx, "escape");
    let row = center(cx, &format!("place-{}", first + 1));
    right_click(cx, row);
    assert!(menu(&browser, cx).unwrap().0.contains(&"Rename Location"));
    press(cx, "escape");
    // Typing goes into the name, not a search, and Return keeps it.
    cx.dispatch_action(RenameLocation);
    assert!(renaming(cx));
    press(cx, "a");
    cx.simulate_input("cme");
    press(cx, "enter");
    assert!(!renaming(cx));
    assert!(in_pane(&browser, cx, |pane, _| pane.query.is_empty()));
    assert_eq!(names(cx), named("acme"));
    // Esc leaves it as it was.
    cx.dispatch_action(RenameLocation);
    cx.simulate_input("Other");
    press(cx, "escape");
    assert!(!renaming(cx));
    assert_eq!(names(cx), named("acme"));
    // An empty name goes back to the folder's own.
    cx.dispatch_action(RenameLocation);
    press(cx, "backspace enter");
    assert!(names(cx).is_empty());
    // Closing the sidebar keeps what was typed, and the keys go to the list.
    cx.dispatch_action(RenameLocation);
    cx.simulate_input("Work");
    cx.dispatch_action(ToggleSidebar);
    cx.run_until_parked();
    assert!(!renaming(cx));
    assert_eq!(names(cx), named("Work"));
    let list = in_pane(&browser, cx, |pane, _| pane.list_focus.clone());
    assert!(cx.update(|window, _| list.is_focused(window)));
}

#[gpui::test]
fn a_drive_keeps_the_name_it_was_given_wherever_it_mounts(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (mount, remount) = (
        paths::canonical(one.path()).unwrap(),
        paths::canonical(two.path()).unwrap(),
    );
    let world = world(
        vec![startup(), volume("Untitled", &mount, "B", 1000, 250)],
        cx,
    );
    let (browser, cx) = open(&world, &project, cx);
    let backup = favorites(&browser, cx).len() + 3;
    let row = center(cx, &format!("place-{backup}"));
    right_click(cx, row);
    assert!(menu(&browser, cx).unwrap().0.contains(&"Rename Location"));
    press(cx, "escape");
    cx.dispatch_action(RenameLocation);
    cx.simulate_input("Backup");
    press(cx, "enter");
    let names = cx.update(|_, cx| cx.global::<Preferences>().location_names.clone());
    assert_eq!(
        names,
        [LocationName {
            name: "Backup".into(),
            location: Location::Drive(Drive::Volume(VolumeId::Uuid("B".into()))),
        }]
    );
    // Mounted somewhere else, it's the same drive, so it keeps the name:
    // hiding it lists it by that name.
    world.fake.volumes.lock().unwrap()[1].mount = remount;
    world.volumes_changed.try_send(()).unwrap();
    cx.run_until_parked();
    cx.dispatch_action(HideFromSidebar);
    let hidden = cx.update(|_, cx| cx.global::<Preferences>().hidden_drives.clone());
    assert_eq!(
        hidden.iter().map(|h| h.name.as_str()).collect::<Vec<_>>(),
        ["Backup"]
    );
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn hide_from_sidebar_leaves_a_drive_out_wherever_it_mounts_until_settings_shows_it(
    cx: &mut TestAppContext,
) {
    let (_dir, project) = folder();
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (mount, remount) = (
        paths::canonical(one.path()).unwrap(),
        paths::canonical(two.path()).unwrap(),
    );
    let world = world(
        vec![startup(), volume("Backup", &mount, "B", 1000, 250)],
        cx,
    );
    *world.fake.cloud.lock().unwrap() = vec![CloudFolder {
        name: "iCloud Drive".into(),
        path: project.join("docs"),
    }];
    let (browser, cx) = open(&world, &project, cx);
    let shown = |cx: &mut VisualTestContext| {
        browser.read_with(cx, |b, _| {
            let volumes = b.sidebar.volumes.iter().map(|v| v.name.clone());
            let cloud = b.sidebar.cloud.iter().map(|c| c.name.clone());
            volumes.chain(cloud).collect::<Vec<_>>()
        })
    };
    // Rows: the startup disk, the cloud folder, then Backup.
    let first = favorites(&browser, cx).len() + 2;
    let hide = |row: usize, cx: &mut VisualTestContext| {
        let focus = browser.update_in(cx, |b, window, cx| {
            b.sidebar_cursor = row;
            window.focus(&b.sidebar_focus, cx);
            cx.notify();
            b.sidebar_focus.clone()
        });
        cx.run_until_parked();
        let offered = cx.update(|window, cx| {
            commands::context_menu(&[Scope::Sidebar], cx.global::<Preferences>(), |action| {
                window.is_action_available_in(action, &focus)
            })
            .iter()
            .any(|row| row.title == "Hide from Sidebar")
        });
        if offered {
            cx.dispatch_action(HideFromSidebar);
            cx.run_until_parked();
        }
        offered
    };
    assert!(!hide(first - 1, cx), "a favorite is removed, not hidden");
    assert!(hide(first + 2, cx));
    assert_eq!(
        toast(&browser, cx),
        Some((
            "Hid Backup from the sidebar. Edit Locations shows it again.".into(),
            false,
            false
        ))
    );
    assert_eq!(shown(cx), ["Macintosh HD", "iCloud Drive"]);
    // The keys stay put, on AirDrop, which follows every location.
    let cursor = browser.read_with(cx, |b, _| b.row_at(b.sidebar_cursor));
    assert_eq!(cursor, Some(Row::AirDrop));
    // A renamed cloud folder is listed in Settings by the name it was given.
    let docs = project.join("docs");
    cx.update(|_, cx| {
        crate::preferences::update(cx, |p| {
            p.location_names.push(LocationName {
                name: "Personal".into(),
                location: Location::Drive(Drive::Path(docs)),
            });
        })
    });
    assert!(hide(first + 1, cx));
    assert_eq!(shown(cx), ["Macintosh HD"]);
    // Still mounted: the drive's own folder opens and says how full it is.
    browser.update_in(cx, |b, window, cx| {
        b.pane()
            .update(cx, |pane, cx| pane.go(mount.clone(), window, cx))
    });
    cx.run_until_parked();
    let space = in_pane(&browser, cx, |pane, _| pane.chrome.space.clone());
    assert_eq!(space, Some(format!("{} free", format_bytes(250))));

    // Mounted somewhere else, it's the same drive, so it stays hidden.
    world.fake.volumes.lock().unwrap()[1].mount = remount;
    world.volumes_changed.try_send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(shown(cx), ["Macintosh HD"]);

    press(cx, "cmd-,");
    press_on(cx, "nav-Window");
    press_on(cx, "show-drive-0");
    assert_eq!(shown(cx), ["Macintosh HD", "Backup"]);
    let hidden = cx.update(|_, cx| cx.global::<Preferences>().hidden_drives.clone());
    assert_eq!(
        hidden.iter().map(|h| h.name.as_str()).collect::<Vec<_>>(),
        ["Personal"]
    );
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn edit_locations_reorders_and_the_eye_hides_until_done_for_good(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    let ext = tempfile::tempdir().unwrap();
    let drive = paths::canonical(ext.path()).unwrap();
    let world = world(vec![startup(), volume("Backup", &drive, "B", 100, 10)], cx);
    *world.fake.cloud.lock().unwrap() = vec![CloudFolder {
        name: "iCloud Drive".into(),
        path: project.join("docs"),
    }];
    let (browser, cx) = open(&world, &project, cx);
    let names = |cx: &mut VisualTestContext| {
        browser.read_with(cx, |b, _| {
            let sidebar = &b.sidebar;
            (sidebar.locations.iter())
                .map(|row| match *row {
                    Row::Volume(ix) => sidebar.volumes[ix].name.clone(),
                    Row::Cloud(ix) => sidebar.cloud[ix].name.clone(),
                    other => format!("{other:?}"),
                })
                .collect::<Vec<_>>()
        })
    };
    let hidden = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let prefs = cx.global::<Preferences>();
            prefs
                .hidden_drives
                .iter()
                .map(|h| h.name.clone())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(
        names(cx),
        ["Macintosh HD", "iCloud Drive", "Backup", "AirDrop"]
    );
    assert!(!on_screen(cx, "location-handle-0"));
    assert!(!on_screen(cx, "location-eye-0"));
    assert!(on_screen(cx, "volume-eject-1"));

    // In Edit mode, a click goes nowhere and the handles move rows.
    click(cx, "locations-edit");
    assert!(!on_screen(cx, "volume-eject-1"));
    let first = favorites(&browser, cx).len() + 2;
    press_on(cx, &format!("place-{}", first + 2));
    assert_eq!(here(&browser, cx), project);
    let from = center(cx, "location-handle-2");
    let to = center(cx, &format!("place-{first}"));
    cx.simulate_mouse_down(from, MouseButton::Left, with(""));
    cx.simulate_mouse_move(to, MouseButton::Left, with(""));
    cx.run_until_parked();
    cx.simulate_mouse_up(to, MouseButton::Left, with(""));
    cx.run_until_parked();
    assert_eq!(
        names(cx),
        ["Backup", "Macintosh HD", "iCloud Drive", "AirDrop"]
    );

    // ⌥↓ moves the row the keys are on, and the keys go with it.
    browser.update_in(cx, |b, window, cx| {
        b.sidebar_cursor = first;
        window.focus(&b.sidebar_focus, cx);
    });
    press(cx, LAST);
    assert_eq!(
        names(cx),
        ["Macintosh HD", "Backup", "iCloud Drive", "AirDrop"]
    );
    assert_eq!(browser.read_with(cx, |b, _| b.sidebar_cursor), first + 1);

    // The eye hides a row, which stays, dimmed, until Done. The keys stay
    // on Backup as the row above it goes and comes back.
    let on_backup = |cx: &mut VisualTestContext| {
        browser.read_with(cx, |b, _| match b.row_at(b.sidebar_cursor) {
            Some(Row::Volume(ix)) => b.sidebar.volumes[ix].name == "Backup",
            _ => false,
        })
    };
    press_on(cx, "location-eye-0");
    assert_eq!(hidden(cx), ["Macintosh HD"]);
    assert_eq!(
        names(cx),
        ["Macintosh HD", "Backup", "iCloud Drive", "AirDrop"]
    );
    click(cx, "locations-edit");
    assert_eq!(names(cx), ["Backup", "iCloud Drive", "AirDrop"]);
    assert!(on_backup(cx));
    assert!(!on_screen(cx, "location-eye-0"));

    // Edit brings it back in its place, and its eye shows it again.
    click(cx, "locations-edit");
    assert_eq!(
        names(cx),
        ["Macintosh HD", "Backup", "iCloud Drive", "AirDrop"]
    );
    assert!(on_backup(cx));
    press_on(cx, "location-eye-0");
    assert!(hidden(cx).is_empty());
    press(cx, "escape");
    assert!(!browser.read_with(cx, |b, _| b.sidebar.editing_locations));
    assert_eq!(
        names(cx),
        ["Macintosh HD", "Backup", "iCloud Drive", "AirDrop"]
    );

    // The order is kept, so the drives come back in it however they mount.
    world.fake.volumes.lock().unwrap().reverse();
    world.volumes_changed.try_send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(
        names(cx),
        ["Macintosh HD", "Backup", "iCloud Drive", "AirDrop"]
    );

    // AirDrop moves like any location, and keeps its place.
    click(cx, "locations-edit");
    let from = center(cx, "location-handle-3");
    let to = center(cx, &format!("place-{first}"));
    cx.simulate_mouse_down(from, MouseButton::Left, with(""));
    cx.simulate_mouse_move(to, MouseButton::Left, with(""));
    cx.run_until_parked();
    cx.simulate_mouse_up(to, MouseButton::Left, with(""));
    cx.run_until_parked();
    press(cx, "escape");
    assert_eq!(
        names(cx),
        ["AirDrop", "Macintosh HD", "Backup", "iCloud Drive"]
    );
    let order = cx.update(|_, cx| cx.global::<Preferences>().location_order.clone());
    assert_eq!(order.first(), Some(&crate::preferences::Location::AirDrop));
}

#[gpui::test]
fn eject_shows_macos_refusal_and_leaves_a_drive_that_went(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mount = paths::canonical(dir.path()).unwrap();
    let world = world(
        vec![startup(), volume("Backup", &mount, "B", 1000, 250)],
        cx,
    );
    let owned = own(cx);
    let (browser, cx) = open(&world, &mount, cx);
    *world.fake.refusal.lock().unwrap() = Some("Backup: Spotify (pid 7) is using it.".into());
    press_on(cx, "volume-eject-1");
    assert_eq!(
        toast(&browser, cx),
        Some(("Backup: Spotify (pid 7) is using it.".into(), true, false))
    );
    assert!(world.fake.ejected.lock().unwrap().is_empty());
    // Clicking Eject doesn't also open the drive's row.
    assert_eq!(in_pane(&browser, cx, |b, _| b.history.len()), 1);

    press_on(cx, "volume-eject-1");
    assert_eq!(*world.fake.ejected.lock().unwrap(), vec![mount.clone()]);
    assert_eq!(
        toast(&browser, cx),
        Some(("Ejected it.".into(), false, false))
    );
    assert_eq!(browser.read_with(cx, |b, _| b.sidebar.volumes.len()), 1);
    assert_eq!(here(&browser, cx), home());
    release(owned, cx);
}

#[gpui::test]
fn edit_mode_shows_handles_and_removes_and_reorders_for_good(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    let world = world(vec![startup()], cx);
    let (one, two) = two_favorites(&world);
    let (browser, cx) = open(&world, &project, cx);
    assert_eq!(favorites(&browser, cx)[..2], [one.clone(), two.clone()]);
    // Outside Edit mode: no handles or ✕, and a click opens the row.
    assert!(!on_screen(cx, "favorite-handle-0"));
    assert!(!on_screen(cx, "favorite-remove-0"));
    press_on(cx, "place-2");
    assert_eq!(here(&browser, cx), one);
    press(cx, "cmd-[");

    click(cx, "favorites-edit");
    assert!(on_screen(cx, "favorite-handle-0"));
    assert!(on_screen(cx, "favorite-remove-0"));
    // In Edit mode a click on the row goes nowhere, and Recents has no ✕.
    press_on(cx, "place-2");
    assert_eq!(here(&browser, cx), project);
    let rows = favorites(&browser, cx).len();
    assert!(!on_screen(cx, &format!("favorite-remove-{rows}")));

    // Dragging the first handle onto the third row moves it there.
    let from = center(cx, "favorite-handle-0");
    let to = center(cx, "place-4");
    cx.simulate_mouse_down(from, MouseButton::Left, with(""));
    cx.simulate_mouse_move(to, MouseButton::Left, with(""));
    cx.run_until_parked();
    cx.simulate_mouse_up(to, MouseButton::Left, with(""));
    cx.run_until_parked();
    assert_eq!(saved(&world.store)[2], one);
    assert_eq!(saved(&world.store)[0], two);
    assert_eq!(favorites(&browser, cx)[2], one);

    // A drop in the gap under a row counts as a drop on that row.
    let from = center(cx, "favorite-handle-2");
    let row = cx.debug_bounds("place-2").unwrap();
    let to = point(row.center().x, row.bottom() + px(1.));
    cx.simulate_mouse_down(from, MouseButton::Left, with(""));
    cx.simulate_mouse_move(to, MouseButton::Left, with(""));
    cx.run_until_parked();
    cx.simulate_mouse_up(to, MouseButton::Left, with(""));
    cx.run_until_parked();
    assert_eq!(saved(&world.store)[0], one);
    browser.update(cx, |b, cx| b.move_favorite(0, 2, cx));
    cx.run_until_parked();

    // The ✕ forgets only the bookmark.
    press_on(cx, "favorite-remove-2");
    assert!(!saved(&world.store).contains(&one));
    assert!(one.is_dir());
    assert!(!favorites(&browser, cx).contains(&one));

    // Done, or Esc, is the way out.
    click(cx, "favorites-edit");
    assert!(!on_screen(cx, "favorite-handle-0"));
    click(cx, "favorites-edit");
    press(cx, "escape");
    assert!(!on_screen(cx, "favorite-handle-0"));
}

#[gpui::test]
fn a_middle_click_opens_a_folder_or_a_place_in_a_new_tab(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    let world = world(vec![startup()], cx);
    let (one, _) = two_favorites(&world);
    let (browser, cx) = open(&world, &project, cx);
    let middle = |at, cx: &mut VisualTestContext| {
        cx.simulate_mouse_down(at, MouseButton::Middle, with(""));
        cx.simulate_mouse_up(at, MouseButton::Middle, with(""));
        cx.run_until_parked();
    };
    let tabs = |cx: &mut VisualTestContext| browser.read_with(cx, |b, _| (b.tabs.len(), b.active));
    assert_eq!(shown(&browser, cx).0, ["docs", "zeta", "a.txt"]);
    // A file has no tab to open.
    middle(row(&browser, 2, cx), cx);
    assert_eq!(tabs(cx), (1, 0));
    middle(row(&browser, 0, cx), cx);
    assert_eq!(
        (here(&browser, cx), tabs(cx)),
        (project.join("docs"), (2, 1))
    );
    middle(center(cx, "place-2"), cx);
    assert_eq!((here(&browser, cx), tabs(cx)), (one, (3, 2)));
    // The tab it was middle-clicked in keeps its place.
    press(cx, "ctrl-shift-tab ctrl-shift-tab");
    assert_eq!(here(&browser, cx), project);
}

#[gpui::test]
fn command_and_a_number_opens_that_favorite(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    let world = world(vec![startup()], cx);
    let (one, two) = two_favorites(&world);
    let (browser, cx) = open(&world, &project, cx);
    press(cx, "cmd-2");
    assert_eq!(here(&browser, cx), two);
    press(cx, "cmd-1");
    assert_eq!(here(&browser, cx), one);
    // Past the last favorite, nothing moves.
    assert!(favorites(&browser, cx).len() < 10);
    press(cx, "cmd-0");
    assert_eq!(here(&browser, cx), one);
}

#[gpui::test]
fn holding_command_alone_shows_the_favorites_keys(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    let world = world(vec![startup()], cx);
    two_favorites(&world);
    let (_browser, cx) = open(&world, &project, cx);
    let hold = |cx: &mut VisualTestContext, keys: Modifiers| {
        cx.simulate_modifiers_change(keys);
        cx.run_until_parked();
    };
    let shown = |cx: &mut VisualTestContext| cx.debug_bounds("favorite-key-0").is_some();
    assert!(!shown(cx));
    hold(cx, Modifiers::command());
    assert!(shown(cx));
    assert!(cx.debug_bounds("favorite-key-1").is_some());
    // ⇧⌘1 is another shortcut, so the hint would be wrong.
    hold(cx, Modifiers::command_shift());
    assert!(!shown(cx));
    hold(cx, Modifiers::command());
    assert!(shown(cx));
    hold(cx, Modifiers::none());
    assert!(!shown(cx));
    // Edit mode has its own controls at the row's end.
    click(cx, "favorites-edit");
    hold(cx, Modifiers::command());
    assert!(!shown(cx));
}

#[gpui::test]
fn an_unavailable_favorite_says_why_and_never_opens_another_drive(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    let dir = tempfile::tempdir().unwrap();
    let mount = paths::canonical(dir.path()).unwrap().join("Backup");
    std::fs::create_dir_all(mount.join("Photos")).unwrap();
    // Pinned on drive A; drive B of the same name now mounts where A did.
    let world = world(vec![startup(), volume("Backup", &mount, "B", 10, 5)], cx);
    let drive_a = [startup(), volume("Backup", &mount, "A", 10, 5)];
    let photos = mount.join("Photos");
    world.store.pin(&photos, Some(0), &drive_a).unwrap();
    let (browser, cx) = open(&world, &project, cx);
    assert_eq!(favorites(&browser, cx)[0], photos);
    press_on(cx, "place-2");
    assert_eq!(
        toast(&browser, cx),
        Some(("Backup isn't connected.".into(), true, false))
    );
    assert_eq!(here(&browser, cx), project);
    // It can still be moved and forgotten while it's away.
    click(cx, "favorites-edit");
    browser.update(cx, |b, cx| b.move_favorite(0, 1, cx));
    cx.run_until_parked();
    let held = world.store.places(&drive_a).unwrap();
    assert_eq!(held[1].favorite.path, photos);
    assert_eq!(held[1].favorite.volume.as_ref().unwrap().name, "Backup");
    press_on(cx, "favorite-remove-1");
    assert!(!saved(&world.store).contains(&photos));
    assert!(photos.is_dir());
}

#[gpui::test]
fn add_to_sidebar_takes_a_folder_and_remove_forgets_it(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    let world = world(vec![startup()], cx);
    let (browser, cx) = open(&world, &project, cx);
    // Rows: docs, zeta, a.txt. ⌃⌘T does nothing on a file.
    press(cx, "down down down ctrl-cmd-t");
    assert!(!saved(&world.store).iter().any(|p| p.ends_with("a.txt")));
    press(cx, "up up ctrl-cmd-t");
    let real = paths::canonical(&project).unwrap();
    let (docs, zeta) = (real.join("docs"), real.join("zeta"));
    assert_eq!(favorites(&browser, cx).last(), Some(&docs));
    assert_eq!(saved(&world.store).last(), Some(&docs));

    // An agent's change shows when the watch speaks.
    world.store.pin(&zeta, None, &[startup()]).unwrap();
    assert!(!favorites(&browser, cx).contains(&zeta));
    world.lists_changed.try_send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(favorites(&browser, cx).last(), Some(&zeta));

    // The menu on each kind of row offers what applies.
    let rows = favorites(&browser, cx).len();
    let menu_on = |row: usize, cx: &mut VisualTestContext| {
        let at = center(cx, &format!("place-{row}"));
        right_click(cx, at);
        cx.run_until_parked();
        let titles = menu(&browser, cx).unwrap().0;
        press(cx, "escape");
        titles
    };
    assert_eq!(
        menu_on(rows + 1, cx),
        ["Open", "Open in New Tab", "Remove from Sidebar"]
    );
    assert_eq!(menu_on(1, cx), ["Open", "Open in New Tab", "Clear Recents"]);
    assert_eq!(menu_on(0, cx), ["Open", "Open in New Tab"]);
    assert_eq!(
        menu_on(rows + 2, cx),
        [
            "Open",
            "Open in New Tab",
            "Rename Location",
            "Hide from Sidebar"
        ]
    );

    // The gap under a row answers as the row does.
    let row = cx.debug_bounds("place-1").unwrap();
    let gap = point(row.center().x, row.bottom() + px(1.));
    right_click(cx, gap);
    cx.run_until_parked();
    assert_eq!(
        menu(&browser, cx).unwrap().0,
        ["Open", "Open in New Tab", "Clear Recents"]
    );
    press(cx, "escape");
    cx.simulate_click(gap, with(""));
    cx.run_until_parked();
    assert!(in_pane(&browser, cx, |b, _| b.showing_recents()));
    press(cx, "cmd-[");

    // Remove from Sidebar through that menu.
    let at = center(cx, &format!("place-{}", rows + 1));
    right_click(cx, at);
    cx.run_until_parked();
    press(cx, "up enter");
    assert!(!saved(&world.store).contains(&zeta));
    assert!(zeta.is_dir());
}

#[gpui::test]
fn the_trash_opens_with_its_bar_and_back_returns(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    // A drive's own Trash, named as this platform names it, shows too. A
    // Recycle Bin is named for the user's id, which a test can't make up.
    let drive = tempfile::tempdir().unwrap();
    let drive = paths::canonical(drive.path()).unwrap();
    #[cfg(unix)]
    let on_drive = {
        let uid = std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(&drive).unwrap());
        let drive_trash = if cfg!(target_os = "macos") {
            drive.join(format!(".Trashes/{uid}"))
        } else {
            drive.join(format!(".Trash-{uid}/files"))
        };
        std::fs::create_dir_all(&drive_trash).unwrap();
        std::fs::write(drive_trash.join("on drive.txt"), "").unwrap();
        vec![drive_trash.join("on drive.txt")]
    };
    #[cfg(windows)]
    let on_drive: Vec<PathBuf> = Vec::new();
    let world = world(vec![startup(), volume("Data", &drive, "data", 100, 10)], cx);
    let mut owned = own(cx);
    // Empty Trash erases the owner's Trash, as it's the app's one in `run`.
    let trash = owned.paths.trash.clone();
    cx.update(|cx| cx.global_mut::<Places>().trash = trash.clone());
    std::fs::create_dir_all(&trash).unwrap();
    let (old, older) = (trashed("old.txt"), trashed("older.txt"));
    for name in [&old, &older] {
        std::fs::write(trash.join(name), "").unwrap();
    }
    let (browser, cx) = open(&world, &project, cx);
    assert!(!on_screen(cx, "put-back"));
    click(cx, "open-trash");
    let mut names = vec![old.clone(), older];
    names.extend(on_drive.iter().map(|_| "on drive.txt".to_string()));
    assert_eq!(shown(&browser, cx).0, names);
    assert_eq!(
        in_pane(&browser, cx, |b, _| b.trash_header.count),
        Some(names.len())
    );
    assert!(on_screen(cx, "put-back"));
    assert!(on_screen(cx, "empty-trash"));
    assert_eq!(in_pane(&browser, cx, |b, _| b.put_back().1), None);

    // Monodrive didn't trash this, so it never guesses where it came from.
    press(cx, "down");
    let (known, why) = in_pane(&browser, cx, |b, _| b.put_back());
    assert!(known.is_empty());
    assert!(why.unwrap().contains("doesn't know where it came from"));
    click(cx, "put-back");
    assert!(trash.join(old).exists());
    assert_eq!(toast(&browser, cx), None);

    // Back returns; the bar leaves with the Trash.
    press(cx, "cmd-[");
    assert_eq!(here(&browser, cx), project);
    assert!(!on_screen(cx, "put-back"));

    // Its button opens the same card as ⇧⌘⌫, and an empty Trash can't empty.
    press(cx, "cmd-]");
    click(cx, "empty-trash");
    assert!(browser.read_with(cx, |b, _| matches!(b.sheet, Some(Sheet::EmptyTrash(_)))));
    press(cx, "enter");
    restart(&mut owned, cx);
    cx.executor().advance_clock(crate::jobs::CHECK);
    cx.run_until_parked();
    assert_eq!(in_pane(&browser, cx, |b, _| b.trash_header.count), Some(0));
    assert!(on_drive.iter().all(|file| !file.exists()));
    click(cx, "empty-trash");
    assert!(browser.read_with(cx, |b, _| b.sheet.is_none()));
    release(owned, cx);
}

#[gpui::test]
fn put_back_returns_what_monodrive_trashed(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    let world = world(vec![startup()], cx);
    let owned = own(cx);
    let notes = paths::canonical(&project)
        .unwrap()
        .join("put-back-test.txt");
    std::fs::write(&notes, "keep").unwrap();
    let (browser, cx) = open(&world, &project, cx);
    // Through the window's owner, so its history knows. The file does go to
    // the real Trash, and this test takes it back out.
    let trashed = cx.update(|_, cx| {
        let owner = cx.global::<Operations>().0.clone();
        let outcome = lock(&owner)
            .submit(
                Origin::Window,
                Request::Trash {
                    paths: vec![notes.clone()],
                },
            )
            .unwrap();
        outcome.items[0].result.clone().unwrap()
    });
    assert!(!notes.exists());
    click(cx, "open-trash");
    // The Trash's rows, as if listed: this test's Trash is a temp folder.
    let entry = monodrive_core::entries::entry_at(&trashed).unwrap();
    on_pane(&browser, cx, |browser, cx| {
        browser.selection.select(&entry);
        browser.entries = vec![entry];
        cx.notify();
    });
    cx.run_until_parked();
    let (known, why) = in_pane(&browser, cx, |b, _| b.put_back());
    assert_eq!(known, vec![trashed.clone()]);
    assert_eq!(why, None);
    click(cx, "put-back");
    assert_eq!(std::fs::read_to_string(&notes).unwrap(), "keep");
    assert!(!trashed.exists());
    let said = toast(&browser, cx).unwrap();
    assert!(said.0.starts_with("Put back") && !said.1, "{said:?}");
    release(owned, cx);
}

#[gpui::test]
fn recents_list_what_was_opened_mark_what_went_and_clear(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    let world = world(vec![startup()], cx);
    let project = paths::canonical(&project).unwrap();
    let (kept, gone) = (project.join("a.txt"), project.join("gone.txt"));
    world.store.opened(&gone).unwrap();
    let (browser, cx) = open(&world, &project, cx);
    // Opening a file in the window opens it in its app and remembers it.
    press(cx, "down down down cmd-o");
    assert_eq!(*world.fake.opened.lock().unwrap(), vec![kept.clone()]);
    assert_eq!(world.store.recents().unwrap()[0], kept);

    press(cx, "cmd-shift-f");
    assert_eq!(shown(&browser, cx).0, ["a.txt", "gone.txt"]);
    let missing = in_pane(&browser, cx, |b, _| b.missing.clone());
    assert_eq!(missing, HashSet::from([gone.clone()]));
    // A gone one stays in the list, and opening it says so.
    press(cx, "down down cmd-o");
    let said = toast(&browser, cx).unwrap();
    assert_eq!(said.0, "\"gone.txt\" is no longer there.");
    assert_eq!(world.fake.opened.lock().unwrap().len(), 1);

    // Show in Enclosing Folder opens the folder holding a recent file with it
    // selected, and Back returns to Recents.
    let inner = project.join("docs/inner.md");
    world.store.opened(&inner).unwrap();
    world.lists_changed.try_send(()).unwrap();
    cx.run_until_parked();
    press(cx, FIRST);
    press(cx, "cmd-r");
    assert_eq!(
        in_pane(&browser, cx, |b, _| b.folder().to_path_buf()),
        project.join("docs")
    );
    assert_eq!(
        shown(&browser, cx),
        (vec!["inner.md".into()], vec!["inner.md".into()])
    );
    press(cx, "cmd-[");
    assert!(in_pane(&browser, cx, |b, _| b.showing_recents()));

    // What opened elsewhere shows when the watch speaks.
    world.store.opened(&project.join("zeta")).unwrap();
    world.lists_changed.try_send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(shown(&browser, cx).0[0], "zeta");

    // Back leaves it, and Forward comes back to it.
    press(cx, "cmd-[");
    assert!(in_pane(&browser, cx, |b, _| !b.showing_recents()));
    assert_eq!(shown(&browser, cx).0, ["docs", "zeta", "a.txt"]);
    press(cx, "cmd-]");
    assert!(in_pane(&browser, cx, |b, _| b.showing_recents()));

    // Clear Recents is in the Recents row's menu.
    let at = center(cx, "place-1");
    right_click(cx, at);
    cx.run_until_parked();
    press(cx, "up enter");
    assert_eq!(world.store.recents(), Ok(Vec::new()));
    assert!(shown(&browser, cx).0.is_empty());

    // So is the button over the list, which empties the list where it is.
    world.store.opened(&kept).unwrap();
    world.lists_changed.try_send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(shown(&browser, cx).0, ["a.txt"]);
    press_on(cx, "clear-recents");
    assert_eq!(world.store.recents(), Ok(Vec::new()));
    assert!(shown(&browser, cx).0.is_empty());
}

#[gpui::test]
fn connect_validates_shows_failures_and_saves_only_what_connected(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    let world = world(vec![startup()], cx);
    world.store.save_server("smb://nas.local/media").unwrap();
    world
        .store
        .save_server("smb://studio.local/projects")
        .unwrap();
    let (browser, cx) = open(&world, &project, cx);
    let error = |browser: &Entity<Browser>, cx: &mut VisualTestContext| {
        browser.read_with(cx, |b, cx| match &b.sheet {
            Some(Sheet::Connect(view)) => view.read(cx).error.clone(),
            _ => panic!("the card is open"),
        })
    };
    let typed = |browser: &Entity<Browser>, cx: &mut VisualTestContext| {
        browser.read_with(cx, |b, cx| match &b.sheet {
            Some(Sheet::Connect(view)) => view.read(cx).field.read(cx).text().to_owned(),
            _ => panic!("the card is open"),
        })
    };
    press(cx, "cmd-shift-k");
    // ↩ with nothing typed, and with a password, stops here: no mount answer
    // is set, so reaching the mount would panic.
    press(cx, "enter");
    assert!(
        error(&browser, cx)
            .unwrap()
            .starts_with("Type a server address")
    );
    cx.simulate_input("smb://me:secret@nas/media");
    press(cx, "enter");
    assert!(
        error(&browser, cx)
            .unwrap()
            .starts_with("Leave the password out")
    );
    assert_eq!(world.store.servers().unwrap().len(), 2);

    // A click fills the address, ↩ connects, and a failure stays in the card.
    press_on(cx, "saved-server-1");
    assert_eq!(typed(&browser, cx), "smb://studio.local/projects");
    *world.fake.mounted.lock().unwrap() = Some(Err(
        "smb://studio.local/projects: the server didn't answer.".into(),
    ));
    press(cx, "enter");
    assert_eq!(
        error(&browser, cx).as_deref(),
        Some("smb://studio.local/projects: the server didn't answer.")
    );

    // ✕ forgets a saved one and doesn't fill the address.
    press_on(cx, "forget-server-0");
    assert_eq!(
        world.store.servers(),
        Ok(vec!["smb://studio.local/projects".to_string()])
    );
    assert_eq!(typed(&browser, cx), "smb://studio.local/projects");

    // A new one saves once it's connected; the card closes and the share
    // shows in the sidebar, without listing it.
    press(cx, "cmd-a");
    cx.simulate_input("nas2.local/photos");
    cx.run_until_parked();
    let mount: PathBuf = "/Volumes/photos".into();
    *world.fake.mounted.lock().unwrap() = Some(Ok(mount.clone()));
    world
        .fake
        .volumes
        .lock()
        .unwrap()
        .push(volume("photos", &mount, "P", 10, 5));
    press(cx, "enter");
    assert!(browser.read_with(cx, |b, _| b.sheet.is_none()));
    assert_eq!(
        world.store.servers(),
        Ok(vec![
            "smb://studio.local/projects".to_string(),
            "smb://nas2.local/photos".to_string()
        ])
    );
    assert_eq!(here(&browser, cx), project);
    assert_eq!(browser.read_with(cx, |b, _| b.sidebar.volumes.len()), 2);
    let said = toast(&browser, cx).unwrap();
    assert!(
        said.0.starts_with("Connected smb://nas2.local/photos"),
        "{said:?}"
    );

    // Esc and Cancel leave without connecting.
    press(cx, "cmd-shift-k escape");
    assert!(browser.read_with(cx, |b, _| b.sheet.is_none()));
    press(cx, "cmd-shift-k");
    click(cx, "connect-cancel");
    assert!(browser.read_with(cx, |b, _| b.sheet.is_none()));
}

#[gpui::test]
fn a_connect_card_that_goes_away_cancels_its_mount_and_saves_nothing(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    let world = world(vec![startup()], cx);
    let (browser, cx) = open(&world, &project, cx);
    // Settings and the palette each replace the card without dismissing it.
    for replace in ["cmd-,", "cmd-shift-p"] {
        press(cx, "cmd-shift-k");
        cx.simulate_input("nas.local/media");
        cx.run_until_parked();
        *world.fake.mounted.lock().unwrap() = Some(Ok("/Volumes/media".into()));
        let view = browser.read_with(cx, |b, _| match &b.sheet {
            Some(Sheet::Connect(view)) => view.clone(),
            _ => panic!("the card is open"),
        });
        // In flight: its work hasn't run yet.
        let cancel = view.update(cx, |view, cx| {
            view.connect(cx);
            view.connecting.clone().unwrap()
        });
        drop(view);
        assert!(!cancel.is_cancelled());
        press(cx, replace);
        assert!(browser.read_with(cx, |b, _| !matches!(b.sheet, Some(Sheet::Connect(_)))));
        assert!(cancel.is_cancelled(), "{replace}");
        assert_eq!(world.store.servers(), Ok(Vec::new()));
        press(cx, "escape");
        assert!(browser.read_with(cx, |b, _| b.sheet.is_none()), "{replace}");
    }
}

/// Whether the commands that change the selection's files would run now.
fn changing_files(cx: &mut VisualTestContext) -> [bool; 4] {
    cx.update(|window, cx| {
        [
            window.is_action_available(&MoveToTrash, cx),
            window.is_action_available(&Duplicate, cx),
            window.is_action_available(&Rename, cx),
            window.is_action_available(&NewFolderWithSelection, cx),
        ]
    })
}

#[gpui::test]
fn command_backspace_in_the_sidebar_never_reaches_the_lists_selection(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    let world = world(
        vec![
            startup(),
            volume("Backup", "/Volumes/Backup".as_ref(), "B", 1000, 250),
        ],
        cx,
    );
    let owned = own(cx);
    let (browser, cx) = open(&world, &project, cx);
    press(cx, "down down down");
    let file = project.join("a.txt");
    assert_eq!(shown(&browser, cx).1, ["a.txt"]);
    let favorites = browser.read_with(cx, |b, _| b.sidebar.places.len());
    // The Overview, Recents, then each volume.
    for row in [0, 1, favorites + 2, favorites + 3] {
        browser.update_in(cx, |b, window, cx| {
            b.sidebar_cursor = row;
            window.focus(&b.sidebar_focus, cx);
            cx.notify();
        });
        cx.run_until_parked();
        // Handled here, so macOS doesn't offer it to the menu bar.
        let stroke = Keystroke::parse("cmd-backspace").unwrap();
        let handled = cx.update(|window, cx| window.dispatch_keystroke(stroke, cx));
        cx.run_until_parked();
        assert!(handled, "row {row}");
        // The menu bar's items that change these files are off, and sending
        // Move to Trash does nothing.
        assert_eq!(changing_files(cx), [false; 4], "row {row}");
        cx.dispatch_action(MoveToTrash);
        cx.run_until_parked();
        assert!(file.exists(), "row {row}");
    }
    assert_eq!(
        browser.read_with(cx, |b, _| b.sidebar.places.len()),
        favorites
    );
    // With the list's keys back, they're the list's commands again.
    let pane = pane_of(&browser, cx);
    pane.update_in(cx, |b, window, cx| b.focus_list(window, cx));
    cx.run_until_parked();
    assert_eq!(changing_files(cx), [true; 4]);
    release(owned, cx);
}

#[cfg(unix)]
#[gpui::test]
fn remote_locations_add_explain_connect_and_forget(cx: &mut TestAppContext) {
    use crate::palette::Page;
    let (_dir, project) = folder();
    let world = world(vec![startup()], cx);
    let project = paths::canonical(&project).unwrap();
    world.store.save_server("smb://nas.local/media").unwrap();
    let (browser, cx) = open(&world, &project, cx);
    press(cx, "cmd-k");
    let view = palette(&browser, cx);
    type_in(cx, "remote");
    press(cx, "enter");
    let shown = sections(&view, cx);
    assert_eq!(
        shown[0],
        ("SFTP servers".into(), vec!["Add Server…".into()])
    );
    assert_eq!(
        shown[1],
        ("SMB servers".into(), vec!["smb://nas.local/media".into()])
    );
    let add_enabled = view.read_with(cx, |v, _| v.rows[0].enabled);
    assert!(!add_enabled);
    // What's typed is the host. A bad one says why and saves nothing.
    type_in(cx, "-bad");
    press(cx, "enter");
    assert!(view.read_with(cx, |v, _| v.error.is_some()));
    assert_eq!(world.store.remotes(), Ok(Vec::new()));
    press(cx, "cmd-a backspace");
    assert!(view.read_with(cx, |v, _| v.error.is_none()));
    type_in(cx, "build-box");
    assert_eq!(titles(&view, cx)[0], "Add \"build-box\"");
    press(cx, "enter");
    let saved = world.store.remotes().unwrap();
    assert_eq!(saved[0].host, "build-box");
    assert_eq!(under_keys(&view, cx).as_deref(), Some("build-box"));
    // Choosing one opens it in the pane.
    press(cx, "enter");
    assert!(browser.read_with(cx, |b, _| b.sheet.is_none()));
    let source = in_pane(&browser, cx, |pane, _| {
        pane.remote_source().map(str::to_owned)
    });
    assert_eq!(source.as_deref(), Some("build-box"));
    // ⌘⌫ forgets it.
    press(cx, "cmd-k");
    let view = palette(&browser, cx);
    type_in(cx, "remote");
    press(cx, "enter");
    assert_eq!(under_keys(&view, cx).as_deref(), Some("build-box"));
    press(cx, "cmd-backspace");
    assert_eq!(world.store.remotes(), Ok(Vec::new()));
    assert_eq!(titles(&view, cx)[0], "Add Server…");
    // A saved SMB server connects through the Connect card.
    assert_eq!(
        under_keys(&view, cx).as_deref(),
        Some("smb://nas.local/media")
    );
    *world.fake.mounted.lock().unwrap() = Some(Ok(project.join("docs")));
    press(cx, "enter");
    assert!(browser.read_with(cx, |b, _| b.sheet.is_none()));
    let said = toast(&browser, cx).unwrap().0;
    assert!(
        said.starts_with("Connected smb://nas.local/media"),
        "{said}"
    );
    // And it can be forgotten here too.
    press(cx, "cmd-k");
    let view = palette(&browser, cx);
    type_in(cx, "remote");
    press(cx, "enter");
    press(cx, "cmd-backspace");
    assert_eq!(world.store.servers(), Ok(Vec::new()));
    // Off a saved server, ⌘⌫ is the query's own: it deletes to the line's start.
    press(cx, "escape");
    press(cx, "cmd-backspace");
    assert_eq!(view.read_with(cx, |v, _| v.page), Page::Root);
    assert_eq!(under_keys(&view, cx).as_deref(), Some("New Folder"));
}

#[gpui::test]
fn drives_show_free_space_open_and_eject(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    let project = paths::canonical(&project).unwrap();
    let backup = project.join("zeta");
    let world = world(
        vec![startup(), volume("Backup", &backup, "B", 1000, 250)],
        cx,
    );
    let owned = own(cx);
    let (browser, cx) = open(&world, &project, cx);
    press(cx, "cmd-k");
    let view = palette(&browser, cx);
    type_in(cx, "drives");
    press(cx, "enter");
    assert_eq!(titles(&view, cx), ["Macintosh HD", "Backup"]);
    let about = view.read_with(cx, |v, _| v.rows[1].subtitle.clone());
    assert_eq!(about.as_deref(), Some("250 bytes free"));
    // The startup disk has nothing to eject.
    press(cx, "cmd-e");
    assert!(browser.read_with(cx, |b, _| b.sheet.is_some()));
    assert!(world.fake.ejected.lock().unwrap().is_empty());
    press(cx, "down");
    press(cx, "cmd-e");
    assert!(browser.read_with(cx, |b, _| b.sheet.is_none()));
    assert_eq!(world.fake.ejected.lock().unwrap()[0], backup);
    // Return shows a drive in the window.
    *world.fake.volumes.lock().unwrap() =
        vec![startup(), volume("Backup", &backup, "B", 1000, 250)];
    world.volumes_changed.try_send(()).unwrap();
    cx.run_until_parked();
    press(cx, "cmd-k");
    type_in(cx, "drives");
    press(cx, "enter down enter");
    assert_eq!(here(&browser, cx), backup);
    release(owned, cx);
}

#[gpui::test]
fn files_from_the_index_come_after_the_rest_and_stale_answers_drop(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    let world = world(vec![startup()], cx);
    let project = paths::canonical(&project).unwrap();
    world.store.opened(&project.join("a.txt")).unwrap();
    *world.fake.files.lock().unwrap() = vec![
        found(&project.join("zeta"), Kind::Dir),
        found(&project.join("a.txt"), Kind::File),
        found(&project.join("notes.md"), Kind::File),
    ];
    let (browser, cx) = open(&world, &project, cx);
    press(cx, "cmd-k");
    let view = palette(&browser, cx);
    assert!(sections(&view, cx).iter().all(|(name, _)| name != "Files"));
    type_in(cx, "a");
    let shown = sections(&view, cx);
    let files = shown.last().unwrap();
    // After everything else, without the recent that's already above it.
    assert_eq!(files.0, "Files");
    assert_eq!(files.1, ["zeta", "notes.md"]);
    // An answer to what was typed before is dropped, and today's stays.
    view.update(cx, |view, cx| {
        view.land_files(
            "something else",
            vec![found(&project.join("old"), Kind::File)],
            cx,
        )
    });
    cx.run_until_parked();
    assert_eq!(sections(&view, cx).last().unwrap().1, ["zeta", "notes.md"]);
    // A folder shows in the window; the search never started the index.
    let zeta = titles(&view, cx).iter().position(|t| t == "zeta").unwrap();
    view.update(cx, |view, cx| {
        view.active = Some(zeta);
        cx.notify();
    });
    cx.run_until_parked();
    press(cx, "enter");
    assert_eq!(here(&browser, cx), project.join("zeta"));
    assert!(browser.read_with(cx, |b, _| b.index.get().is_none()));
    // Without an index the section just isn't there.
    world.fake.files.lock().unwrap().clear();
    press(cx, "cmd-k");
    let view = palette(&browser, cx);
    type_in(cx, "a");
    assert!(sections(&view, cx).iter().all(|(name, _)| name != "Files"));
}

/// `.DS_Store` and the folder `app` in `folder`, which it makes.
fn with_a_dotfile(folder: &Path, app: &str) {
    std::fs::create_dir_all(folder).unwrap();
    std::fs::write(folder.join(".DS_Store"), "").unwrap();
    std::fs::create_dir(folder.join(app)).unwrap();
}

#[gpui::test]
fn the_trash_and_applications_never_show_hidden_files_and_other_folders_do(
    cx: &mut TestAppContext,
) {
    let (_dir, project) = folder();
    let world = world(vec![startup()], cx);
    let root = paths::canonical(world.dir.path()).unwrap();
    let (trash, applications) = (root.join("Trash"), root.join("Applications"));
    let app = trashed("app.app");
    with_a_dotfile(&trash, &app);
    with_a_dotfile(&applications, "app.app");
    // A subfolder of Applications isn't Applications.
    std::fs::write(applications.join("app.app/.config"), "").unwrap();
    let (browser, cx) = open(&world, &project, cx);
    press(cx, "cmd->");
    assert_eq!(shown(&browser, cx).0, ["docs", "zeta", ".env", "a.txt"]);
    let go = |to: PathBuf, cx: &mut VisualTestContext| {
        on_pane(&browser, cx, |pane, cx| pane.navigate(to, cx));
        cx.run_until_parked();
    };
    go(applications.clone(), cx);
    assert_eq!(shown(&browser, cx).0, ["app.app"]);
    go(applications.join("app.app"), cx);
    assert_eq!(shown(&browser, cx).0, [".config"]);
    go(trash, cx);
    assert_eq!(shown(&browser, cx).0, [app]);
    // The Trash's bar counts what's shown; the link leads to the same rule.
    assert_eq!(in_pane(&browser, cx, |b, _| b.trash_header.count), Some(1));
    #[cfg(unix)]
    {
        let link = root.join("link");
        std::os::unix::fs::symlink(&applications, &link).unwrap();
        go(link, cx);
        assert_eq!(shown(&browser, cx).0, ["app.app"]);
    }
}

use super::drag::{carry, hover, says};
use monodrive_core::ops::Request;

#[gpui::test]
fn a_favorite_takes_files_and_the_edges_between_favorites_pin_folders(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    std::fs::write(project.join("b.txt"), "").unwrap();
    let world = world(vec![startup()], cx);
    let (one, two) = two_favorites(&world);
    let mut owned = own(cx);
    let (browser, cx) = open(&world, &project, cx);
    let (docs, file) = (row(&browser, 0, cx), row(&browser, 2, cx));
    let name_of = |path: &Path| path.file_name().unwrap().to_string_lossy().into_owned();
    // The middle of a favorite is that folder.
    let middle = center(cx, "place-2");
    carry(file, middle, "", cx);
    assert_eq!(
        says(&browser, cx).unwrap(),
        format!("Move a.txt to {}", name_of(&one))
    );
    cx.simulate_mouse_up(middle, MouseButton::Left, with(""));
    restart(&mut owned, cx);
    cx.executor().advance_clock(jobs::CHECK);
    cx.run_until_parked();
    assert!(one.join("a.txt").exists());
    // A file on a favorite's edge has nowhere to pin, so it still goes in.
    let edge = cx.debug_bounds("place-3").unwrap().top_center() + point(px(0.), px(2.));
    let file = row(&browser, 2, cx);
    carry(file, edge, "", cx);
    assert_eq!(
        says(&browser, cx).unwrap(),
        format!("Move b.txt to {}", name_of(&two))
    );
    press(cx, "escape");
    cx.simulate_mouse_up(edge, MouseButton::Left, with(""));
    // A folder on the same edge pins between the two, with the line there.
    carry(docs, edge, "", cx);
    assert_eq!(says(&browser, cx).unwrap(), "Pin docs to Favorites");
    assert_eq!(browser.read_with(cx, |b, _| b.drag.pins_at()), Some(1));
    cx.simulate_mouse_up(edge, MouseButton::Left, with(""));
    cx.run_until_parked();
    let pinned = paths::canonical(&project).unwrap().join("docs");
    assert_eq!(saved(&world.store)[..3], [one.clone(), pinned, two.clone()]);
    // Pinning moves nothing.
    assert!(project.join("docs/inner.md").exists());
    // The Favorites header pins before the first.
    let zeta = row(&browser, 1, cx);
    let under = cx.debug_bounds("favorites-header").unwrap().center();
    carry(zeta, under, "", cx);
    assert_eq!(browser.read_with(cx, |b, _| b.drag.pins_at()), Some(0));
    cx.simulate_mouse_up(under, MouseButton::Left, with(""));
    cx.run_until_parked();
    assert_eq!(
        saved(&world.store)[0],
        paths::canonical(&project).unwrap().join("zeta")
    );
    release(owned, cx);
}

#[gpui::test]
fn a_drive_takes_a_copy_as_another_volume_and_a_read_only_one_takes_nothing(
    cx: &mut TestAppContext,
) {
    let (_dir, project) = folder();
    let (ext, locked) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let drive = monodrive_core::paths::canonical(ext.path()).unwrap();
    let world = world(
        vec![
            startup(),
            volume("Ext", &drive, "ext", 100, 10),
            Volume {
                read_only: true,
                ..volume("Locked", locked.path(), "locked", 100, 10)
            },
        ],
        cx,
    );
    let mut owned = own(cx);
    let (browser, cx) = open(&world, &project, cx);
    let first = favorites(&browser, cx).len() + 2;
    let (ext_row, locked_row) = (
        center(cx, &format!("place-{}", first + 1)),
        center(cx, &format!("place-{}", first + 2)),
    );
    let file = row(&browser, 2, cx);
    carry(file, ext_row, "", cx);
    assert_eq!(says(&browser, cx).unwrap(), "Copy a.txt to Ext");
    // ⌘ forces a move even there.
    cx.simulate_modifiers_change(with("cmd"));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert_eq!(says(&browser, cx).unwrap(), "Move a.txt to Ext");
    cx.simulate_modifiers_change(Default::default());
    cx.simulate_mouse_move(locked_row, MouseButton::Left, with(""));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert_eq!(says(&browser, cx), None);
    cx.simulate_mouse_move(ext_row, MouseButton::Left, with(""));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.simulate_mouse_up(ext_row, MouseButton::Left, with(""));
    restart(&mut owned, cx);
    cx.executor().advance_clock(jobs::CHECK);
    cx.run_until_parked();
    assert!(drive.join("a.txt").exists() && project.join("a.txt").exists());
    release(owned, cx);
}

#[gpui::test]
fn pinning_folders_already_in_favorites_lands_where_the_line_showed(cx: &mut TestAppContext) {
    let world = world(vec![startup()], cx);
    let (one, two) = two_favorites(&world);
    let root = paths::canonical(world.dir.path()).unwrap();
    let three = root.join("Three");
    std::fs::create_dir(&three).unwrap();
    world.store.pin(&three, Some(2), &[startup()]).unwrap();
    let (browser, cx) = open(&world, &root, cx);
    let row_of = |name: &str, cx: &mut VisualTestContext| {
        let ix = in_pane(&browser, cx, |pane, _| {
            pane.entries.iter().position(|e| e.name == name).unwrap()
        });
        row(&browser, ix, cx)
    };
    // One, to the line between Two and Three.
    let edge = cx.debug_bounds("place-4").unwrap().top_center() + point(px(0.), px(2.));
    let from = row_of("One", cx);
    carry(from, edge, "", cx);
    assert_eq!(browser.read_with(cx, |b, _| b.drag.pins_at()), Some(2));
    cx.simulate_mouse_up(edge, MouseButton::Left, with(""));
    cx.run_until_parked();
    assert_eq!(
        saved(&world.store)[..3],
        [two.clone(), one.clone(), three.clone()]
    );
    // Two together, above the line they're dragged to: they end up right
    // above what's under it, in the order shown.
    let fourth = saved(&world.store)[3].clone();
    let (from, also) = (row_of("One", cx), row_of("Three", cx));
    cx.simulate_click(from, with(""));
    cx.simulate_click(also, with("cmd"));
    let edge = cx.debug_bounds("place-5").unwrap().top_center() + point(px(0.), px(2.));
    carry(from, edge, "", cx);
    assert_eq!(browser.read_with(cx, |b, _| b.drag.pins_at()), Some(3));
    cx.simulate_mouse_up(edge, MouseButton::Left, with(""));
    cx.run_until_parked();
    assert_eq!(saved(&world.store)[..4], [two, one, three, fourth]);
}

#[cfg(unix)]
#[gpui::test]
fn a_folder_through_a_link_counts_as_the_volume_it_leads_to(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    let ext = tempfile::tempdir().unwrap();
    let drive = paths::canonical(ext.path()).unwrap();
    std::fs::create_dir(drive.join("sub")).unwrap();
    std::fs::write(drive.join("sub/there.txt"), "").unwrap();
    let outside = project.join("outside");
    std::os::unix::fs::symlink(drive.join("sub"), &outside).unwrap();
    let world = world(vec![startup(), volume("Ext", &drive, "ext", 100, 10)], cx);
    let (one, _) = two_favorites(&world);
    let (browser, cx) = open(&world, &outside, cx);
    // Its path is on the startup disk, and the file is really on the drive.
    let middle = center(cx, "place-2");
    let file = row(&browser, 0, cx);
    carry(file, middle, "", cx);
    let name = one.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(
        says(&browser, cx).unwrap(),
        format!("Copy there.txt to {name}")
    );
    press(cx, "escape");
    cx.simulate_mouse_up(middle, MouseButton::Left, with(""));
    // Across a link the other way: the pane showing it is on the drive too.
    press(cx, "cmd-alt-s");
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let right = browser.read_with(cx, |b, _| b.tabs[b.active].focused().clone());
    right.update_in(cx, |pane, window, cx| pane.go(project.clone(), window, cx));
    cx.run_until_parked();
    press(cx, "shift-tab");
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let file_right = right.read_with(cx, |pane, cx| {
        let height = cx.global::<Preferences>().row_size.metrics().0;
        let ix = pane.entries.iter().position(|e| e.name == "a.txt").unwrap();
        pane.list_bounds.get().origin
            + point(
                px(60.),
                px(theme::CARD_PADDING + height * (ix as f32 + 0.5)),
            )
    });
    let space_left = {
        let bounds =
            browser.read_with(cx, |b, cx| b.tabs[b.active].pane.read(cx).list_bounds.get());
        bounds.origin + point(px(60.), px(300.))
    };
    carry(file_right, space_left, "", cx);
    assert_eq!(says(&browser, cx).unwrap(), "Copy a.txt to outside");
    press(cx, "escape");
    cx.simulate_mouse_up(space_left, MouseButton::Left, with(""));
}

#[gpui::test]
fn a_target_is_read_once_per_drag_and_one_that_cant_be_stays_a_copy(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    let world = world(vec![startup()], cx);
    let (one, two) = two_favorites(&world);
    let (browser, cx) = open(&world, &project, cx);
    let (first, second) = (center(cx, "place-2"), center(cx, "place-3"));
    let file = row(&browser, 2, cx);
    // On one volume: a move, however long it stays over the same place.
    carry(file, first, "", cx);
    let name = |path: &Path| path.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(
        says(&browser, cx).unwrap(),
        format!("Move a.txt to {}", name(&one))
    );
    for at in [second, first, second, first] {
        hover(at, "", cx);
    }
    let asked = |path: &Path| {
        let asked = world.fake.devices_asked.lock().unwrap();
        asked.iter().filter(|p| *p == path).count()
    };
    assert_eq!((asked(&one), asked(&two)), (1, 1));
    press(cx, "escape");
    cx.simulate_mouse_up(first, MouseButton::Left, with(""));
    // A place that could raise a privacy prompt is never read, so it's a copy.
    #[cfg(unix)]
    {
        world.fake.gated.lock().unwrap().push(two.clone());
        carry(file, second, "", cx);
        assert_eq!(
            says(&browser, cx).unwrap(),
            format!("Copy a.txt to {}", name(&two))
        );
        assert_eq!(asked(&two), 1);
        press(cx, "escape");
        cx.simulate_mouse_up(second, MouseButton::Left, with(""));
    }
}

#[gpui::test]
fn resting_on_a_favorite_or_a_drive_opens_it_in_the_pane_commands_act_on(cx: &mut TestAppContext) {
    let (_dir, project) = folder();
    let ext = tempfile::tempdir().unwrap();
    let drive = paths::canonical(ext.path()).unwrap();
    let world = world(vec![startup(), volume("Ext", &drive, "ext", 100, 10)], cx);
    let (one, _) = two_favorites(&world);
    let (browser, cx) = open(&world, &project, cx);
    let rest = |cx: &mut VisualTestContext| {
        cx.executor()
            .advance_clock(crate::browser::pane::drag::SPRING_DELAY);
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    };
    let last = favorites(&browser, cx).len() + 3;
    let (favorite, volume_row) = (center(cx, "place-2"), center(cx, &format!("place-{last}")));
    let file = row(&browser, 2, cx);
    carry(file, favorite, "", cx);
    rest(cx);
    assert_eq!(here(&browser, cx), one);
    hover(volume_row, "", cx);
    rest(cx);
    assert_eq!(here(&browser, cx), drive);
    press(cx, "escape");
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert_eq!(here(&browser, cx), project);
    cx.simulate_mouse_up(volume_row, MouseButton::Left, with(""));
}

#[cfg(unix)]
#[gpui::test]
fn a_folder_behind_a_privacy_prompt_never_opens_under_a_drag_but_takes_a_drop(
    cx: &mut TestAppContext,
) {
    // A temp home with Documents gated, a folder gated behind a link, and a
    // plain one to show the rest still opens.
    let home = tempfile::tempdir().unwrap();
    let home = paths::canonical(home.path()).unwrap();
    let (documents, real, plain) = (
        home.join("Documents"),
        home.join("real"),
        home.join("plain"),
    );
    std::fs::create_dir_all(real.join("secret")).unwrap();
    std::fs::create_dir(&documents).unwrap();
    std::fs::create_dir(&plain).unwrap();
    std::fs::write(home.join("a.txt"), "").unwrap();
    let via = home.join("via");
    std::os::unix::fs::symlink(&real, &via).unwrap();
    std::fs::write(real.join("b.txt"), "").unwrap();
    let world = world(vec![startup()], cx);
    {
        let mut gated = world.fake.gated.lock().unwrap();
        gated.push(documents.clone());
        gated.push(real.join("secret"));
    }
    let mut owned = own(cx);
    let (browser, cx) = open(&world, &home, cx);
    let row_of = |name: &str, cx: &mut VisualTestContext| {
        let ix = in_pane(&browser, cx, |pane, _| {
            pane.entries.iter().position(|e| e.name == name).unwrap()
        });
        row(&browser, ix, cx)
    };
    let rest = |cx: &mut VisualTestContext| {
        cx.executor()
            .advance_clock(crate::browser::pane::drag::SPRING_DELAY);
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    };
    let (file, over) = (row_of("a.txt", cx), row_of("Documents", cx));
    carry(file, over, "", cx);
    // Its volume can't be read either, so the pill says a copy.
    assert_eq!(says(&browser, cx).unwrap(), "Copy a.txt to Documents");
    rest(cx);
    assert_eq!(here(&browser, cx), home);
    press(cx, "space");
    assert_eq!(here(&browser, cx), home);
    // The rest of the home still opens, so the wait above wasn't the reason.
    let other = row_of("plain", cx);
    hover(other, "", cx);
    press(cx, "space");
    assert_eq!(here(&browser, cx), plain);
    press(cx, "escape");
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    cx.simulate_mouse_up(other, MouseButton::Left, with(""));
    // The drop still goes in: that's what the person asked for.
    carry(file, over, "", cx);
    assert_eq!(says(&browser, cx).unwrap(), "Copy a.txt to Documents");
    cx.simulate_mouse_up(over, MouseButton::Left, with(""));
    restart(&mut owned, cx);
    cx.executor().advance_clock(jobs::CHECK);
    cx.run_until_parked();
    assert!(documents.join("a.txt").exists());
    // Through a link, by where it really leads.
    let pane = pane_of(&browser, cx);
    pane.update_in(cx, |pane, window, cx| pane.go(via.clone(), window, cx));
    cx.run_until_parked();
    let (file, secret) = (row_of("b.txt", cx), row_of("secret", cx));
    carry(file, secret, "", cx);
    rest(cx);
    assert_eq!(here(&browser, cx), via);
    press(cx, "escape");
    cx.simulate_mouse_up(secret, MouseButton::Left, with(""));
    release(owned, cx);
}

/// The server's output, which ends the server it came from when the
/// connection lets go of it.
struct ServerOut {
    out: std::process::ChildStdout,
    child: std::process::Child,
}

impl std::io::Read for ServerOut {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.out.read(buf)
    }
}

impl Drop for ServerOut {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Connects every source to macOS's own `sftp-server` over pipes, with no
/// ssh, network or keys, except a host named in `refused`, whose host key
/// has changed.
pub(super) fn local_sftp(refused: &'static [&'static str]) -> monodrive_core::remote::Connector {
    use monodrive_core::places::Source;
    use monodrive_core::remote::{RemoteError, Transport};
    Arc::new(move |source: &Source| {
        if refused.contains(&source.host.as_str()) {
            return Err(RemoteError::HostKeyChanged(source.host.clone()));
        }
        // Where macOS, Arch and Debian keep OpenSSH's server.
        let server = [
            "/usr/libexec/sftp-server",
            "/usr/lib/ssh/sftp-server",
            "/usr/lib/openssh/sftp-server",
        ]
        .into_iter()
        .find(|server| Path::new(server).exists())
        .expect("OpenSSH's sftp-server");
        let mut child = std::process::Command::new(server)
            .current_dir("/")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| RemoteError::Failed(e.to_string()))?;
        let (stdin, out) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
        Ok(Transport::new(ServerOut { out, child }, stdin))
    })
}

/// The palette that's open.
pub(super) fn palette(
    browser: &Entity<Browser>,
    cx: &mut VisualTestContext,
) -> Entity<PaletteView> {
    browser.read_with(cx, |b, _| match &b.sheet {
        Some(Sheet::Palette(view)) => view.clone(),
        _ => panic!("the palette is open"),
    })
}

/// Each row's title, in its section.
pub(super) fn sections(
    view: &Entity<PaletteView>,
    cx: &mut VisualTestContext,
) -> Vec<(String, Vec<String>)> {
    view.read_with(cx, |view, _| {
        let mut out: Vec<(String, Vec<String>)> = Vec::new();
        for row in &view.rows {
            if out.last().is_none_or(|(name, _)| name != row.section) {
                out.push((row.section.to_string(), Vec::new()));
            }
            out.last_mut().unwrap().1.push(row.title.to_string());
        }
        out
    })
}

pub(super) fn titles(view: &Entity<PaletteView>, cx: &mut VisualTestContext) -> Vec<String> {
    view.read_with(cx, |view, _| {
        view.rows.iter().map(|row| row.title.to_string()).collect()
    })
}

pub(super) fn under_keys(view: &Entity<PaletteView>, cx: &mut VisualTestContext) -> Option<String> {
    view.read_with(cx, |view, _| {
        let row = view.rows.get(view.active?)?;
        Some(row.title.to_string())
    })
}

pub(super) fn type_in(cx: &mut VisualTestContext, text: &str) {
    cx.simulate_input(text);
    cx.run_until_parked();
}

fn found(path: &Path, kind: Kind) -> Entry {
    Entry {
        path: path.into(),
        name: path.file_name().unwrap().to_string_lossy().into_owned(),
        kind,
        size: 0,
        modified: 0,
        availability: monodrive_core::cloud::Availability::Unknown,
    }
}
