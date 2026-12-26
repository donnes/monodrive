//! The Monodrive app. `main.rs` decodes the command line; benchmarks build
//! views from here.

pub use monodrive_core::agents;
pub mod app_icon;
pub mod assets;
mod background;
pub mod browser;
#[cfg(target_os = "linux")]
pub(crate) mod chooser;
pub mod commands;
pub mod connect;
pub mod downloads;
mod empty_trash;
mod feedback;
pub mod file_icons;
pub mod finder;
pub mod format;
mod frame;
mod goto;
mod held;
mod jobs;
mod keys;
mod localsend;
mod localsend_ask;
mod menu;
mod motion;
pub mod native;
mod native_view;
mod notify;
pub mod onboarding;
mod overview;
mod palette;
mod palettes;
mod pasteboard;
pub mod preferences;
pub mod preview;
#[cfg(feature = "profile")]
mod profile;
mod quick_look;
mod remove_worktree;
mod review_duplicates;
mod selection;
pub mod session;
mod settings;
pub mod sharing;
pub mod system;
mod text_field;
mod theme;
mod thumbnails;
mod traffic_lights;
pub mod updates;
mod usage;
mod workspace;

use commands::{CloseWindow, Hide, HideOthers, Minimize, NewWindow, Quit, ShowAll, ShowWelcome};
use gpui::{
    App, Entity, Focusable, Global, TitlebarOptions, Window, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowOptions, point, prelude::*, px, size,
};
use monodrive_core::index::Index;
use monodrive_core::ops;
use preferences::Preferences;
use session::{Shows, WindowState};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

/// Who hears what the app's one watch on something says: each window.
#[derive(Clone, Default)]
struct Hub(Arc<Mutex<Vec<async_channel::Sender<()>>>>);

impl Hub {
    /// Tells every window that's still listening.
    fn say(&self) {
        let mut heard = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        heard.retain(|window| window.try_send(()).is_ok());
    }

    fn listen(&self) -> async_channel::Receiver<()> {
        let (send, receive) = async_channel::unbounded();
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(send);
        receive
    }
}

/// What every window shares: the watches, kept for as long as the app runs.
struct Shared {
    jobs: Hub,
    volumes: Hub,
    lists: Hub,
    _watches: Box<dyn std::any::Any>,
}

impl Global for Shared {}

/// Builds the keymap: each view's own keys, then the commands' shortcuts.
pub fn apply_keymap(cx: &mut App) {
    commands::apply(cx, |cx| {
        text_field::bind(cx);
        browser::bind(cx);
        settings::bind(cx);
        palette::bind(cx);
        goto::bind(cx);
        connect::bind(cx);
        jobs::bind(cx);
        updates::bind(cx);
        empty_trash::bind(cx);
        localsend_ask::bind(cx);
        remove_worktree::bind(cx);
        review_duplicates::bind(cx);
        menu::bind(cx);
        onboarding::bind(cx);
    });
}

/// The window's connection to the operation owner, shared with background
/// work. `run` sets it; without it, as in benchmarks, Undo and Redo do
/// nothing.
pub struct Operations(pub Arc<Mutex<ops::Client>>);
impl Global for Operations {}

pub(crate) fn lock(ops: &Mutex<ops::Client>) -> MutexGuard<'_, ops::Client> {
    ops.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The one index all of the app's windows share. `run` sets it; without it, as
/// in tests and benchmarks, a window has its own that nothing starts.
pub struct SharedIndex(pub Arc<OnceLock<Result<Index, String>>>);
impl Global for SharedIndex {}

/// Whether a browser window is open. Another app's dialog isn't one.
pub(crate) fn any_window(cx: &App) -> bool {
    cx.windows()
        .iter()
        .any(|window| browsing(*window, cx).is_some())
}

/// `window` as a browser window, unless it's another app's dialog.
fn browsing(window: gpui::AnyWindowHandle, cx: &App) -> Option<WindowHandle<browser::Browser>> {
    let window = window.downcast::<browser::Browser>()?;
    (!window.read(cx).ok()?.choosing()).then_some(window)
}

/// What Wayland and X11 know the windows by, the name of the desktop entry
/// that gives them their icon. macOS goes by the bundle instead.
pub(crate) const APP_ID: &str = if monodrive_core::DEV {
    "monodrive-dev"
} else {
    "monodrive"
};

pub(crate) fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/".into())
}

/// The folders of apps that a person doesn't keep dotfiles in, for a home
/// folder at `home`.
pub fn application_roots(home: &Path) -> Vec<PathBuf> {
    vec![
        "/Applications".into(),
        "/System/Applications".into(),
        home.join("Applications"),
    ]
}

/// The browser window used last. Requests land there while another app is in
/// front, since a Wayland compositor then names no window of ours active.
#[derive(Default)]
struct LastUsed(Option<WindowHandle<browser::Browser>>);
impl Global for LastUsed {}

/// Lands what's waiting in the window in front, and brings it forward. Call
/// it again once a window opens.
pub(crate) fn deliver(cx: &mut App) {
    let open = cx.windows();
    let last = cx
        .try_global::<LastUsed>()
        .and_then(|last| last.0)
        .filter(|last| {
            open.iter()
                .any(|window| window.window_id() == last.window_id())
        })
        .and_then(|last| browsing(last.into(), cx));
    let front = cx
        .active_window()
        .and_then(|window| browsing(window, cx))
        .or(last)
        .or_else(|| open.iter().find_map(|window| browsing(*window, cx)));
    let Some(front): Option<WindowHandle<browser::Browser>> = front else {
        // Started for a dialog, the app has no window of its own to land
        // what another app asks to see in, so it opens one.
        #[cfg(target_os = "linux")]
        if cx.has_global::<DialogsOnly>() {
            let waiting = cx.default_global::<finder::Waiting>();
            if !waiting.moves.is_empty() || !waiting.sending.is_empty() {
                open_window(Opening::Folder(home()), cx);
            }
        }
        return;
    };
    let finder::Waiting {
        moves,
        sending,
        token,
    } = std::mem::take(cx.default_global::<finder::Waiting>());
    if moves.is_empty() && sending.is_empty() {
        return;
    }
    // A command may be running inside that window's own update.
    cx.defer(move |cx| {
        let _ = front.update(cx, |browser, window, cx| {
            for to in moves {
                browser.land(to, window, cx);
            }
            if !sending.is_empty() {
                browser.send_with_localsend(sending, window, cx);
            }
            match token {
                Some(token) => window.activate_window_with_token(&token),
                None => window.activate_window(),
            }
        });
        frame::bring_forward(cx);
    });
}

/// Sends a press on a notification where it belongs. GPUI takes one handler
/// for the whole app.
fn hear_notifications(cx: &mut App) {
    cx.on_system_notification_response(|response, cx| {
        let action = response.action_id.as_deref();
        match response.tag.as_ref() {
            notify::LOW_DISK => show_page(Shows::Overview, cx),
            notify::WORKTREES => show_page(Shows::Worktrees, cx),
            tag => {
                if !localsend::respond(tag, action, cx) {
                    frame::bring_forward(cx);
                }
            }
        }
    });
}

/// Brings the window in front forward, showing `page`.
fn show_page(page: Shows, cx: &mut App) {
    let front = cx
        .window_stack()
        .into_iter()
        .flatten()
        .chain(cx.windows())
        .find_map(|window| browsing(window, cx));
    if let Some(window) = front {
        let _ = window.update(cx, |browser, window, cx| browser.show(page, window, cx));
    }
    frame::bring_forward(cx);
}

/// What a window opens on.
enum Opening {
    Folder(PathBuf),
    Restored(WindowState),
    /// Another app's Open or Save dialog.
    #[cfg(target_os = "linux")]
    Choose(chooser::Ask),
}

/// What the app was started for.
pub enum Launch {
    /// The windows of the last session, or a folder.
    Folder(Option<PathBuf>),
    /// Another app's Open or Save dialog, by the portal. It quits with the
    /// dialog's window.
    #[cfg(target_os = "linux")]
    FileChooser,
}

/// How long launch holds its windows back for their listings: a 10,000 entry
/// folder's budget. A slower folder, or a volume that hangs, opens without one.
const LISTING_WAIT: Duration = Duration::from_millis(40);
/// How long after launch the Overview's folders start being measured.
const MEASURE_AFTER: Duration = Duration::from_secs(10);
/// How long a launch for a dialog waits for one. The portal starts its
/// backend when it starts, as well as for a dialog.
#[cfg(target_os = "linux")]
const UNASKED: Duration = Duration::from_secs(30);

/// Opens the app: onboarding if it's due, else the windows. With a folder,
/// only the window, and the session stays as it was for the next launch
/// without one. Started for a dialog, only that.
pub fn run(launch: Launch) {
    let (folder, choosing) = match launch {
        Launch::Folder(folder) => (folder, false),
        #[cfg(target_os = "linux")]
        Launch::FileChooser => (None, true),
    };
    // Before launch finishes: a Show in Finder that launches the app arrives
    // before `run`'s callback does. Claimed before the platform starts, so a
    // second launch hands off without connecting to the display.
    let (requests, arrived) = async_channel::unbounded();
    finder::claim(&requests, folder.as_deref(), choosing);
    let platform = gpui_platform::current_platform(false);
    let app = gpui::Application::with_platform(platform).with_assets(assets::Assets);
    let opened = requests.clone();
    app.on_open_urls(move |urls| {
        let _ = opened.try_send(finder::Request::opened(&urls));
    });
    app.run(move |cx: &mut App| {
        #[cfg(feature = "profile")]
        profile::start(cx);
        #[cfg(target_os = "linux")]
        follow_omarchy(cx);
        preferences::init(cx);
        #[cfg(target_os = "macos")]
        {
            let mut icon = cx.global::<Preferences>().app_icon;
            app_icon::apply(icon, true, cx);
            cx.observe_global::<Preferences>(move |cx| {
                let chosen = cx.global::<Preferences>().app_icon;
                if chosen != icon {
                    icon = chosen;
                    app_icon::apply(chosen, false, cx);
                }
            })
            .detach();
        }
        // Read at launch. GPUI's animations and the sidebar's slide skip
        // to where they end with it.
        cx.set_reduce_motion(motion::system_reduces());
        let index: SharedIndex = SharedIndex(Arc::default());
        let setup = Arc::new(onboarding::System::new(index.0.clone()));
        cx.set_global(index);
        cx.set_global(browser::DiskChanges::default());
        let (jobs, volumes, lists) = (Hub::default(), Hub::default(), Hub::default());
        // Connects on the first change or look at the jobs, starting the
        // owner if needed. The watch on its journal connects to nothing.
        let mut job_watch = None;
        if let Some(paths) = monodrive_core::ops::Paths::user() {
            let client = monodrive_core::ops::Client::new(paths, frame::owner_exe());
            let heard = jobs.clone();
            job_watch = client.watch(move || heard.say()).ok();
            cx.set_global(Operations(Arc::new(Mutex::new(client))));
        }
        let mut place_watches = None;
        if let (Some(store), Some(paths)) = (
            monodrive_core::places::Store::user(),
            monodrive_core::ops::Paths::user(),
        ) {
            let (heard_volumes, heard_lists) = (volumes.clone(), lists.clone());
            place_watches = Some((
                monodrive_core::volumes::watch(move || heard_volumes.say()).ok(),
                store.watch(move || heard_lists.say()).ok(),
            ));
            cx.set_global(system::Places {
                previews: monodrive_core::support_dir()
                    .unwrap_or_default()
                    .join("previews"),
                remote: Arc::new(monodrive_core::remote::Connections::new(
                    store.clone(),
                    monodrive_core::remote::ssh::connector(),
                )),
                store,
                trash: paths.trash,
                home: home(),
                drives: Arc::new(system::System),
                applications: application_roots(&home()),
                root: monodrive_core::paths::startup_disk(),
            });
        }
        cx.set_global(Shared {
            jobs,
            volumes,
            lists,
            _watches: Box::new((job_watch, place_watches)),
        });
        cx.set_global(pasteboard::Pasteboard::general());
        cx.set_global(feedback::Feedback::default());
        apply_keymap(cx);
        // A changed shortcut rebuilds the keymap and the menu bar; Show
        // Hidden Files' checkmark rebuilds the menu bar alone.
        cx.observe_global::<Preferences>(|cx| {
            apply_keymap(cx);
            commands::refresh_menus(cx);
        })
        .detach();
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_action(|_: &Hide, cx| cx.hide());
        cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
        cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
        cx.on_action(|_: &NewWindow, cx| {
            // During first launch, the windows onboarding is holding back.
            if !onboarding::open_windows_now(cx) {
                open_window(Opening::Folder(home()), cx);
            }
            frame::bring_forward(cx);
        });
        cx.on_action(|_: &ShowWelcome, cx| onboarding::show(onboarding::Step::Welcome, cx));
        window_commands(cx);
        finder::serve(requests, arrived, cx);
        #[cfg(target_os = "linux")]
        hear_dialogs(cx);
        hear_notifications(cx);
        #[cfg(target_os = "linux")]
        if choosing {
            // As for a folder asked for by name: no onboarding, and the index
            // starts with the dialog's window.
            onboarding::launch(true, setup, |_| {}, open_main_window, cx);
            cx.set_global(DialogsOnly);
            cx.spawn(async |cx| {
                cx.background_executor().timer(UNASKED).await;
                cx.update(|cx| {
                    if cx.windows().is_empty() {
                        cx.quit();
                    }
                });
            })
            .detach();
            return;
        }
        updates::start(cx);
        localsend::start(cx);
        usage::start(cx);
        // Once the first listings are done, so it doesn't compete with them.
        cx.spawn(async |cx| {
            cx.background_executor().timer(MEASURE_AFTER).await;
            cx.update(overview::measure_overview);
            cx.update(overview::watch_storage);
        })
        .detach();
        let explicit = folder.is_some();
        // Closing onboarding opens the windows at once: the app quits when
        // its last window closes and none has replaced it.
        let wait_for_listing = !onboarding::due(explicit, cx);
        onboarding::launch(
            explicit,
            setup,
            move |cx| open_windows(folder, wait_for_listing, cx),
            open_main_window,
            cx,
        );
    });
}

/// Opens `folder`, or the windows of the last session. The session starts
/// saving only here, so quitting during onboarding leaves the last one alone.
fn open_windows(folder: Option<PathBuf>, wait_for_listing: bool, cx: &mut App) {
    let openings = match folder {
        Some(folder) => vec![Opening::Folder(folder)],
        None => {
            let saved = session::path().and_then(|path| {
                let saved = session::load(&path);
                session::init(path, cx);
                saved
            });
            match saved {
                Some(saved) => saved.windows.into_iter().map(Opening::Restored).collect(),
                None => vec![Opening::Folder(home())],
            }
        }
    };
    let several = openings.len() > 1;
    let windows: Vec<_> = openings
        .into_iter()
        .map(|opening| {
            let frame = match &opening {
                Opening::Restored(state) if several => state.frame,
                _ => None,
            };
            (browser_for(opening, cx), frame)
        })
        .collect();
    let views = windows.iter().map(|(view, _)| view.clone()).collect();
    let show = move |cx: &mut App| {
        for (view, frame) in windows {
            show_window(view, frame, cx);
        }
        frame::bring_forward(cx);
        deliver(cx);
    };
    if wait_for_listing {
        when_listed(views, show, cx);
    } else {
        show(cx);
    }
}

/// Runs `then` once `views` have listed their folders, or after `LISTING_WAIT`.
/// A window opened first draws empty, and the listing that was ready as it
/// drew then waits behind AppKit activating the app. Nothing here blocks: the
/// main thread stays free, and no window is showing yet.
fn when_listed(
    views: Vec<Entity<browser::Browser>>,
    then: impl FnOnce(&mut App) + 'static,
    cx: &mut App,
) {
    let listed = |views: &[Entity<browser::Browser>], cx: &App| {
        views.iter().all(|view| !view.read(cx).is_listing(cx))
    };
    if listed(&views, cx) {
        return then(cx);
    }
    let (done, finished) = async_channel::bounded(1);
    let timer = cx.background_executor().timer(LISTING_WAIT);
    let timed_out = done.clone();
    cx.background_executor()
        .spawn(async move {
            timer.await;
            let _ = timed_out.try_send(());
        })
        .detach();
    let watches: Vec<_> = views
        .iter()
        .map(|view| {
            let (views, done) = (views.clone(), done.clone());
            cx.observe(view, move |_, cx| {
                if listed(&views, cx) {
                    let _ = done.try_send(());
                }
            })
        })
        .collect();
    cx.spawn(async move |cx| {
        let _ = finished.recv().await;
        drop(watches);
        cx.update(then);
    })
    .detach();
}

/// Wears the theme Omarchy applied in its preset, and the next one each time
/// another is applied.
#[cfg(target_os = "linux")]
fn follow_omarchy(cx: &mut App) {
    if let Some(desktop) = palettes::read_omarchy() {
        palettes::wear_omarchy(desktop);
    }
    let (applied, heard) = async_channel::bounded(1);
    let Some(watch) = monodrive_core::omarchy::watch(move || {
        let _ = applied.try_send(());
    }) else {
        return;
    };
    let reads = cx.background_executor().clone();
    cx.spawn(async move |cx| {
        let _watch = watch;
        while heard.recv().await.is_ok() {
            let Some(desktop) = reads.spawn(async { palettes::read_omarchy() }).await else {
                continue;
            };
            cx.update(|cx| {
                if !palettes::wear_omarchy(desktop) {
                    return;
                }
                preferences::update(cx, Preferences::follow_desktop_theme);
                cx.refresh_windows();
            });
        }
    })
    .detach();
}

/// Opens a main window where the last one was, for when the app has none left
/// and isn't quitting.
fn open_main_window(cx: &mut App) {
    let opening =
        session::last_closed(cx).map_or_else(|| Opening::Folder(home()), Opening::Restored);
    open_window(opening, cx);
    frame::bring_forward(cx);
}

/// Runs `act` on the window in front, once the command that asked has returned:
/// commands dispatch inside that window's own update, and updating a window from
/// inside itself fails.
fn on_front_window(cx: &mut App, act: impl FnOnce(&mut Window) + 'static) {
    if let Some(front) = cx.active_window() {
        cx.defer(move |cx| {
            let _ = front.update(cx, |_, window, _| act(window));
        });
    }
}

/// The commands on the window in front, and what follows a window closing.
fn window_commands(cx: &mut App) {
    cx.on_action(|_: &CloseWindow, cx| on_front_window(cx, Window::remove_window));
    cx.on_action(|_: &Minimize, cx| on_front_window(cx, |window| window.minimize_window()));
    cx.on_window_closed(|cx, window| {
        session::forget(window.as_u64(), any_window(cx), cx);
        onboarding::closed(window, cx);
        if cx.windows().is_empty() {
            cx.quit();
        }
    })
    .detach();
}

/// The app was started for another app's dialog, and has no window of its
/// own until something asks for one.
#[cfg(target_os = "linux")]
struct DialogsOnly;
#[cfg(target_os = "linux")]
impl Global for DialogsOnly {}

/// Opens a window for each dialog an app asks for. Quitting waits, within
/// GPUI's shutdown time, for each dialog's answer to be on its way: closing
/// the last window quits, and a dialog's window can close with its answer
/// still to send.
#[cfg(target_os = "linux")]
fn hear_dialogs(cx: &mut App) {
    let pending: std::rc::Rc<std::cell::RefCell<Vec<chooser::Done>>> = Default::default();
    let asked = chooser::asked();
    let waiting = pending.clone();
    cx.spawn(async move |cx| {
        while let Ok(ask) = asked.recv().await {
            let mut waiting = waiting.borrow_mut();
            waiting.retain(|done| !done.is_done());
            waiting.push(ask.reply.done());
            drop(waiting);
            cx.update(|cx| open_window(Opening::Choose(ask), cx));
        }
    })
    .detach();
    cx.on_app_quit(move |_| {
        let answers = std::mem::take(&mut *pending.borrow_mut());
        async move {
            for answered in answers {
                answered.wait().await;
            }
        }
    })
    .detach();
}

/// Opens a window straight away, for an app that's already running.
fn open_window(opening: Opening, cx: &mut App) {
    let view = browser_for(opening, cx);
    show_window(view, None, cx);
    deliver(cx);
}

/// A browser on `opening`, its listing on the way, with no window yet.
fn browser_for(opening: Opening, cx: &mut App) -> Entity<browser::Browser> {
    cx.new(|cx| {
        let mut browser = match opening {
            Opening::Folder(folder) => browser::Browser::new(folder, cx),
            Opening::Restored(state) => browser::Browser::restored(state, cx),
            #[cfg(target_os = "linux")]
            Opening::Choose(ask) => browser::Browser::dialog(ask, cx),
        };
        browser.start_index(cx);
        let (jobs, volumes, lists) = {
            let shared = cx.global::<Shared>();
            (
                shared.jobs.listen(),
                shared.volumes.listen(),
                shared.lists.listen(),
            )
        };
        browser.hear_jobs(jobs, cx);
        browser.hear_places((), volumes, lists, cx);
        browser
    })
}

/// Opens a window on `view`, moved along from the ones already showing. Given
/// `saved_frame`, it goes back there, or restored windows would all land on
/// the same spot.
fn show_window(
    view: Entity<browser::Browser>,
    saved_frame: Option<preferences::Frame>,
    cx: &mut App,
) {
    let screens: Vec<_> = cx
        .displays()
        .iter()
        .map(|display| display.bounds())
        .collect();
    let others = cx.windows().len();
    let title = view.read(cx).window_title();
    #[cfg(target_os = "linux")]
    let foreign_parent = view.read(cx).dialog_parent();
    // The part clear of the menu bar and the Dock, as `frame::apply` uses.
    // Wayland names no primary display, so there the first one sizes it.
    let screen = cx
        .primary_display()
        .or_else(|| cx.displays().into_iter().next())
        .map(|display| display.visible_bounds());
    let bounds = screen.map(|screen| {
        let prefs = cx.global::<Preferences>();
        let size = if saved_frame.is_some() {
            preferences::WindowSize::LastUsed
        } else {
            prefs.window_size
        };
        let last = saved_frame.or(prefs.window_frame);
        let bounds = frame::opening(size, last, screen, &screens);
        WindowBounds::Windowed(if frame::unattended() {
            frame::out_of_the_way(bounds, &screens)
        } else if saved_frame.is_some() {
            bounds
        } else {
            frame::cascaded(bounds, others)
        })
    });
    #[cfg(target_os = "linux")]
    frame::place(cx.global::<Preferences>().window_placement);
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: bounds,
            window_min_size: Some(size(px(frame::MIN_WIDTH), px(frame::MIN_HEIGHT))),
            window_background: WindowBackgroundAppearance::Blurred,
            app_id: Some(APP_ID.into()),
            // Another app's dialog floats over that app's window.
            #[cfg(target_os = "linux")]
            foreign_parent,
            // GPUI draws the titlebar; AppKit must not treat its
            // buttons as drag or double-click targets.
            app_owns_titlebar_drag: true,
            titlebar: Some(TitlebarOptions {
                title: Some(title),
                appears_transparent: true,
                traffic_light_position: Some(point(
                    px(12.),
                    px((theme::TITLE_BAR_HEIGHT - 14.) / 2.),
                )),
            }),
            ..Default::default()
        },
        |window, cx| {
            let key = window.window_handle().window_id().as_u64();
            view.update(cx, |browser, cx| browser.keep_session(key, cx));
            window.focus(&view.focus_handle(cx), cx);
            traffic_lights::pin(window, theme::TITLE_BAR_HEIGHT * window.content_zoom());
            // AppKit rebuilds the buttons on some titlebar changes.
            view.update(cx, |_, cx| {
                cx.observe_button_layout_changed(window, |_, _, cx| cx.notify())
                    .detach();
                cx.observe_window_activation(window, |browser, window, cx| {
                    traffic_lights::pin(window, theme::TITLE_BAR_HEIGHT * window.content_zoom());
                    if window.is_window_active() {
                        // Files may have come and gone while away.
                        browser.load_volumes(cx);
                        browser.window_activated(cx);
                        cx.set_global(LastUsed(window.window_handle().downcast()));
                    }
                })
                .detach();
                // The System theme follows macOS's appearance.
                cx.observe_window_appearance(window, |_, _, cx| cx.notify())
                    .detach();
            });
            // Kept always, so choosing Last Used works at once.
            view.update(cx, |browser, cx| browser.track_frame(window, cx));
            window.activate_window();
            #[cfg(feature = "profile")]
            profile::on_launch(&view, window, cx);
            // Building the menus takes over 10 ms: not before the first frame
            // has reached the display.
            window.on_next_frame(|window, _| {
                window.on_next_frame(|_, cx| commands::menus_ready(cx));
            });
            view
        },
    );
    opened.expect("open the Monodrive window");
}
