//! The in-app preview: it takes over the pane's list, with a bar above. It knows
//! nothing of where it sits, so a preview column can use it later. Every read
//! runs off the UI thread under a generation, so moving on drops a stale result.

mod clock;
#[cfg_attr(target_os = "linux", path = "preview/linux/html.rs")]
mod html;
mod markdown;
#[cfg_attr(target_os = "linux", path = "preview/linux/media.rs")]
mod media;
mod selection;
mod syntax;
#[cfg_attr(target_os = "linux", path = "preview/linux/system.rs")]
mod system;
#[cfg_attr(target_os = "linux", path = "preview/linux/tools.rs")]
mod tools;
mod zoom;

pub use tools::Saved;
/// Whether this platform has the preview's Edit mode.
pub const EDITS: bool = tools::AVAILABLE;

use crate::commands::{ClearSearch, OpenSelected};
use crate::downloads::{self, Changed, State};
use crate::theme::{self, ButtonLook, content, danger, text_button};
use clock::clock;
use gpui::{
    App, Asset, Bounds, Context, CursorStyle, Div, FontWeight, HighlightStyle, InteractiveText,
    ListAlignment, ListState, MouseButton, Pixels, RenderImage, Role, SharedString, StyledText,
    Subscription, Task, TextLayout, Toggled, UniformListScrollHandle, WeakEntity, Window, canvas,
    div, list, prelude::*, px, uniform_list,
};
use html::Page;
use markdown::{Block, Inline};
use media::Player;
use monodrive_core::archives::Archive;
use monodrive_core::cloud;
use monodrive_core::preview::{self, Kind, TEXT_LIMIT};
use monodrive_core::thumbnails;
use selection::{Caret, Selection, highlighted, line, word};
use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use syntax::{Line, Spans};
use system::SystemView;
use zoom::{Zoom, place};

/// Pixels asked for at 100%, as a picture's own size isn't known beforehand.
const FULL_SIDE: u32 = 8192;
/// The side a picture decodes at to fill the window: the window's longer side
/// in pixels, from the last one drawn, or a guess from the screen before that.
static FIT_SIDE: AtomicU32 = AtomicU32::new(0);

/// One picture at one size, from ImageIO, which reads HEIC and RAW, or a video's
/// frame from the system's generator.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Sharp {
    path: PathBuf,
    side: u32,
    modified: u64,
}

impl Asset for Sharp {
    type Source = Sharp;
    type Output = Option<Arc<RenderImage>>;

    #[allow(clippy::manual_async_fn)]
    fn load(
        sharp: Sharp,
        _: &mut App,
    ) -> impl std::future::Future<Output = Self::Output> + Send + 'static {
        async move {
            // A video or audio file has no picture of its own to decode.
            let bitmap = thumbnails::picture(&sharp.path, sharp.side)
                .or_else(|_| thumbnails::generate(&sharp.path, sharp.side, &|| false))
                .ok()?;
            crate::thumbnails::render_image(bitmap).map(Arc::new)
        }
    }
}

enum Body {
    Loading,
    /// Something to say in place of the file.
    Notice(String),
    /// A cloud placeholder, which only downloads when asked: arrowing through
    /// a cloud folder mustn't fetch every file it passes.
    NotDownloaded,
    Text {
        lines: Arc<Vec<Line>>,
        cut: bool,
        /// An env file's values, by line, blurred until revealed.
        secrets: Option<Secrets>,
        /// JSON or XML one value or tag per line, when that differs.
        pretty: Option<Arc<Vec<Line>>>,
    },
    Markdown {
        blocks: Arc<Vec<Block>>,
        source: Arc<Vec<Line>>,
    },
    /// Decoded to fill the window, along with the read, so it appears with
    /// the bar above it.
    Picture {
        modified: u64,
        image: Arc<RenderImage>,
    },
    Animated,
    Rows(Arc<Vec<String>>, Option<String>),
    System,
    Media {
        video: bool,
        modified: u64,
    },
    Html,
}

type Secrets = Arc<Vec<Option<Range<usize>>>>;

pub struct PreviewView {
    pub(crate) path: PathBuf,
    folder: bool,
    /// Where it is among what's selected: "3 of 12".
    position: (usize, usize),
    generation: u64,
    body: Body,
    show_source: bool,
    /// An env file's values show as written, until another file opens.
    revealed: bool,
    prettified: bool,
    zoom: Zoom,
    /// Actual Size was asked for, and waits on the full decode to know it.
    want_actual: bool,
    /// Where the picture's box was drawn, to zoom about the pointer.
    frame: Rc<Cell<Bounds<Pixels>>>,
    /// A drag moving a zoomed picture: where the pointer was last.
    panning: Option<gpui::Point<Pixels>>,
    pinch: Option<(zoom::Pinch, Task<()>)>,
    /// The file being read, which takes over once it's ready, so the bar and
    /// what's under it change together. What's shown stays until then.
    loading: Option<(PathBuf, bool, (usize, usize))>,
    /// A sheet or menu is up, which a native view would draw over.
    covered: bool,
    /// The tools and what they've done so far.
    edit: Option<tools::Edit>,
    /// What the selection moved to while an edit held this file on screen.
    wanted: Option<(PathBuf, bool, (usize, usize))>,
    held: Option<(Sharp, Option<Arc<RenderImage>>)>,
    scroll: UniformListScrollHandle,
    /// The Markdown's scrolling, which can't cross threads with `Body`.
    blocks: Option<ListState>,
    /// The text's or Markdown source's scrolling.
    lines: Option<ListState>,
    /// What's selected of the text shown.
    selected: Option<Selection>,
    /// A press in the text is dragging out `selected`.
    dragging_text: bool,
    /// The edit row's width, which decides what fits in it.
    #[cfg(target_os = "macos")]
    row_width: Rc<Cell<f32>>,
    native: Rc<RefCell<Option<SystemView>>>,
    player: Rc<RefCell<Option<Player>>>,
    page: Rc<RefCell<Option<Page>>>,
    /// Where the scrub track was drawn, to turn a press into a time.
    track: Rc<Cell<Bounds<Pixels>>>,
    /// Redraws the strip while it plays.
    _ticking: Option<Task<()>>,
    /// How many more redraws to wait for a file's length. A broken file never
    /// has one, and mustn't repaint forever.
    loading_ticks: u32,
    _reading: Option<Task<()>>,
    /// Hears downloads, once a placeholder has been shown.
    _downloads: Option<[Subscription; 2]>,
}

impl Default for PreviewView {
    fn default() -> Self {
        Self::new()
    }
}

impl PreviewView {
    pub fn new() -> Self {
        Self {
            path: PathBuf::new(),
            folder: false,
            position: (0, 0),
            generation: 0,
            body: Body::Loading,
            show_source: false,
            revealed: false,
            prettified: false,
            zoom: Zoom::default(),
            want_actual: false,
            frame: Rc::new(Cell::new(Bounds::default())),
            panning: None,
            pinch: None,
            loading: None,
            covered: false,
            edit: None,
            wanted: None,
            held: None,
            scroll: UniformListScrollHandle::new(),
            blocks: None,
            lines: None,
            selected: None,
            dragging_text: false,
            #[cfg(target_os = "macos")]
            row_width: Rc::new(Cell::new(0.)),
            native: Rc::new(RefCell::new(None)),
            player: Rc::new(RefCell::new(None)),
            page: Rc::new(RefCell::new(None)),
            track: Rc::new(Cell::new(Bounds::default())),
            _ticking: None,
            loading_ticks: 0,
            _reading: None,
            _downloads: None,
        }
    }

    /// Shows `path`; the same one again only updates where it is in the list.
    pub fn show(
        &mut self,
        path: &Path,
        folder: bool,
        position: (usize, usize),
        cx: &mut Context<Self>,
    ) {
        // Unsaved changes hold this file; the move lands when they're done with.
        if self.holding() && self.path != path {
            self.wanted = Some((path.to_path_buf(), folder, position));
            return;
        }
        self.wanted = None;
        if let Some(loading) = self.loading.as_mut().filter(|(at, ..)| at == path) {
            loading.2 = position;
            return;
        }
        // A save's reload must land even if the selection came back meanwhile,
        // as the file shown may have been replaced. While the save still writes,
        // it loads the file itself when it's done.
        if self.path == path && self.saving() && self.loading.is_some() {
            return self.load(path.to_path_buf(), folder, position, cx);
        }
        if self.path == path && !matches!(self.body, Body::Loading) {
            // Back on what's shown, nothing else is wanted.
            self.loading = None;
            self._reading = None;
            self.position = position;
            return cx.notify();
        }
        self.load(path.to_path_buf(), folder, position, cx);
    }

    /// Whether there's anything to show yet. Until then the list stays, so the
    /// preview never appears in pieces.
    pub fn ready(&self) -> bool {
        !matches!(self.body, Body::Loading)
    }

    /// Reads `path` off the UI thread; it takes over once it's ready.
    fn load(
        &mut self,
        path: PathBuf,
        folder: bool,
        position: (usize, usize),
        cx: &mut Context<Self>,
    ) {
        // Tools with nothing to lose close now, as they did before the next
        // file had to load, so no mark can be drawn on the way out and lost.
        if !self.holding()
            && let Some(edit) = self.edit.take()
        {
            tools::drop_images(edit, cx);
        }
        self.generation += 1;
        let generation = self.generation;
        self.loading = Some((path.clone(), folder, position));
        let side = fit_side(cx);
        let work = cx
            .background_executor()
            .spawn(async move { read(&path, side) });
        self._reading = Some(cx.spawn(async move |this, cx| {
            let body = work.await;
            let _ = this.update(cx, |this, cx| {
                // Moved on since: this is for a file no longer wanted.
                if this.generation == generation {
                    this.take_over(body, cx);
                } else {
                    drop_body(body, cx);
                }
            });
        }));
    }

    fn take_over(&mut self, body: Body, cx: &mut Context<Self>) {
        let Some((path, folder, position)) = self.loading.take() else {
            return drop_body(body, cx);
        };
        self.release(cx);
        self.path = path;
        self.folder = folder;
        self.position = position;
        self.loading_ticks = 40;
        self.show_source = false;
        self.revealed = false;
        self.prettified = false;
        self.selected = None;
        self.zoom = Zoom::default();
        self.want_actual = false;
        self.panning = None;
        self.scroll = UniformListScrollHandle::new();
        self.blocks = match &body {
            Body::Markdown { blocks, .. } => {
                Some(ListState::new(blocks.len(), ListAlignment::Top, px(400.)))
            }
            _ => None,
        };
        self.lines = match &body {
            Body::Text { lines, .. } | Body::Markdown { source: lines, .. } => {
                Some(ListState::new(lines.len(), ListAlignment::Top, px(400.)))
            }
            _ => None,
        };
        self.body = body;
        if matches!(self.body, Body::NotDownloaded) && self._downloads.is_none() {
            self.follow_downloads(cx);
        }
        // A save that replaced this file waited for it, and the selection may
        // have moved meanwhile.
        if let Some((path, folder, position)) = self.wanted.take() {
            self.show(&path, folder, position, cx);
        }
        cx.notify();
    }

    /// The text shown, row by row, when there's text to select.
    fn shown_text(&self) -> Option<Shown> {
        match &self.body {
            Body::Text {
                lines,
                secrets: Some(secrets),
                ..
            } if !self.revealed => Some(Shown::Hiding(lines.clone(), secrets.clone())),
            Body::Text { lines, pretty, .. } => Some(Shown::Lines(match pretty {
                Some(pretty) if self.prettified => pretty.clone(),
                _ => lines.clone(),
            })),
            Body::Markdown { source, .. } if self.show_source || self.blocks.is_none() => {
                Some(Shown::Lines(source.clone()))
            }
            Body::Markdown { blocks, .. } => Some(Shown::Blocks(blocks.clone())),
            _ => None,
        }
    }

    /// A press at `at`: a click places the start, a double click takes the
    /// word and a triple click the line, and Shift extends what's selected.
    fn press_text(&mut self, at: Caret, clicks: usize, extend: bool, cx: &mut Context<Self>) {
        let Some(shown) = self.shown_text() else {
            return;
        };
        let text = shown.text(at.row);
        let row = |range: Range<usize>| {
            Selection::between(
                Caret {
                    row: at.row,
                    offset: range.start,
                },
                Caret {
                    row: at.row,
                    offset: range.end,
                },
            )
        };
        self.selected = Some(match (clicks, self.selected) {
            (1, Some(mut selected)) if extend => {
                selected.head = at;
                selected
            }
            (1, _) => Selection::at(at),
            (2, _) => row(word(text, at.offset)),
            _ => row(line(text, at.offset)),
        });
        self.dragging_text = clicks == 1;
        cx.notify();
    }

    fn drag_text(&mut self, to: Caret, cx: &mut Context<Self>) {
        if let Some(selected) = self.selected.as_mut().filter(|_| self.dragging_text)
            && selected.head != to
        {
            selected.head = to;
            cx.notify();
        }
    }

    /// Selects all the text shown. False when there's none to select.
    pub fn select_all_text(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(shown) = self.shown_text() else {
            return false;
        };
        let last = shown.len().saturating_sub(1);
        self.selected = Some(Selection::between(
            Caret::default(),
            Caret {
                row: last,
                offset: shown.text(last).len(),
            },
        ));
        cx.notify();
        true
    }

    /// The text selected, if any is.
    pub fn selected_text(&self) -> Option<String> {
        let selected = self.selected.filter(|selected| !selected.is_empty())?;
        let shown = self.shown_text()?;
        Some(selected.text(|ix| shown.text(ix)))
    }

    /// A sheet or menu opened or closed over this.
    pub fn set_covered(&mut self, covered: bool, cx: &mut Context<Self>) {
        if self.covered != covered {
            self.covered = covered;
            if covered {
                if let Some(native) = self.native.borrow().as_ref() {
                    native.hide();
                }
                if let Some(player) = self.player.borrow().as_ref() {
                    player.hide();
                }
                if let Some(page) = self.page.borrow().as_ref() {
                    page.hide();
                }
            }
            cx.notify();
        }
    }

    /// Gives back what's held: the picture in memory and on the GPU, and the
    /// native view.
    /// Repaints as downloads start and end, and shows the file once it's here.
    fn follow_downloads(&mut self, cx: &mut Context<Self>) {
        let downloads = downloads::get(cx);
        self._downloads = Some([
            cx.observe(&downloads, |_, _, cx| cx.notify()),
            cx.subscribe(&downloads, |this, _, Changed(path), cx| {
                if *path == this.path && matches!(this.body, Body::NotDownloaded) {
                    this.load(path.clone(), this.folder, this.position, cx);
                }
            }),
        ]);
    }

    /// Says the file isn't here, with Download, then what the download is
    /// doing: "Downloading…", or why it failed, with Try Again.
    fn not_downloaded(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let downloads = downloads::get(cx);
        let state = downloads.read(cx).state(&self.path).cloned();
        let name = self
            .path
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        let (said, ink, label, look) = match &state {
            Some(State::Running) => (
                "Downloading…".to_string(),
                content(0.65),
                "Downloading…",
                ButtonLook::Disabled,
            ),
            Some(State::Failed(why)) => (why.clone(), danger(), "Try Again", ButtonLook::Caution),
            None => (
                "Download it to preview it.".to_string(),
                content(0.65),
                "Download",
                ButtonLook::Primary,
            ),
        };
        let path = self.path.clone();
        div()
            .debug_selector(|| "preview-notice".into())
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_2()
            .px_6()
            .child(
                div()
                    .text_size(px(theme::TEXT_TITLE))
                    .font_weight(FontWeight::MEDIUM)
                    .child(format!("\"{name}\" isn't downloaded.")),
            )
            .child(
                div()
                    .text_size(px(theme::TEXT_BODY))
                    .text_color(ink)
                    .text_center()
                    .child(said),
            )
            .child(
                text_button("preview-download", label, look)
                    .debug_selector(|| "preview-download".into())
                    .mt_2()
                    .when(look != ButtonLook::Disabled, |d| {
                        d.on_click(move |_, _, cx| {
                            let path = path.clone();
                            downloads.update(cx, |downloads, cx| {
                                downloads.download(vec![path], Rc::new(|_, _, _| {}), cx)
                            });
                        })
                    }),
            )
            .into_any_element()
    }

    /// Space: plays or pauses a video or song, and does nothing to the rest.
    pub fn toggle_playing(&mut self, cx: &mut Context<Self>) {
        if let Some(player) = self.player.borrow().as_ref() {
            player.toggle(self.trimmed(player.duration()));
        }
        cx.notify();
    }

    pub fn release(&mut self, cx: &mut App) {
        if let Body::Picture { image, .. } = std::mem::replace(&mut self.body, Body::Loading) {
            give_back_image(image, cx);
        }
        if let Some(edit) = self.edit.take() {
            tools::drop_images(edit, cx);
        }
        self.pinch = None;
        if let Some((sharp, image)) = self.held.take() {
            cx.remove_asset::<Sharp>(&sharp);
            if let Some(image) = image {
                give_back_image(image, cx);
            }
        }
        self.native.borrow_mut().take();
        self.player.borrow_mut().take();
        self.page.borrow_mut().take();
        self._ticking = None;
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let name = self
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (at, of) = self.position;
        let toggle: Option<gpui::Stateful<gpui::Div>> = match &self.body {
            Body::Markdown { .. } => {
                let label = if self.show_source {
                    "Preview"
                } else {
                    "Source"
                };
                Some(
                    text_button("preview-source", label, ButtonLook::Ghost)
                        .debug_selector(|| "preview-source".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show_source = !this.show_source;
                            this.selected = None;
                            cx.notify();
                        })),
                )
            }
            Body::Text {
                secrets: Some(_), ..
            } => {
                let label = if self.revealed {
                    "Hide Values"
                } else {
                    "Reveal Values"
                };
                Some(
                    text_button("preview-reveal", label, ButtonLook::Ghost)
                        .debug_selector(|| "preview-reveal".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.revealed = !this.revealed;
                            this.selected = None;
                            cx.notify();
                        })),
                )
            }
            Body::Text {
                lines,
                pretty: Some(pretty),
                ..
            } => {
                let on = self.prettified;
                let (original, pretty) = (lines.len(), pretty.len());
                Some(
                    theme::button("preview-prettify", ButtonLook::Ghost)
                        .role(Role::CheckBox)
                        .aria_label("Prettify")
                        .aria_toggled(if on { Toggled::True } else { Toggled::False })
                        .debug_selector(|| "preview-prettify".into())
                        .child(theme::checkbox(on))
                        .child("Prettify")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.prettified = !this.prettified;
                            this.selected = None;
                            let shown = if this.prettified { pretty } else { original };
                            this.lines = Some(ListState::new(shown, ListAlignment::Top, px(400.)));
                            cx.notify();
                        })),
                )
            }
            Body::Picture { .. } => {
                let zoomed = self.zoom.zoomed() || self.want_actual;
                let label = if zoomed { "Fit" } else { "Actual Size" };
                Some(
                    theme::tip(
                        theme::icon_button("preview-zoom", label, "tool-zoom", true),
                        label,
                    )
                    .debug_selector(|| "preview-zoom".into())
                    .when(zoomed, |d| d.bg(content(0.14)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.zoom = Zoom::default();
                        this.want_actual = !zoomed;
                        cx.notify();
                    })),
                )
            }
            _ => None,
        };
        let can_edit = tools::AVAILABLE
            && matches!(
                self.body,
                Body::Picture { .. } | Body::Media { video: true, .. }
            );
        let edit_button = can_edit.then(|| {
            theme::tip(
                theme::icon_button("preview-edit", "Edit", "pencil", true),
                "Edit (E)",
            )
            .debug_selector(|| "preview-edit".into())
            .on_click(cx.listener(|this, _, window, cx| this.toggle_edit(window, cx)))
        });
        theme::pane_bar(theme::TITLE_BAR_HEIGHT)
            .gap_2()
            .flex_shrink_0()
            .border_b_1()
            .border_color(content(0.06))
            .child(
                div()
                    .debug_selector(|| "preview-name".into())
                    .min_w_0()
                    .truncate()
                    .text_size(px(theme::TEXT_BODY))
                    .font_weight(FontWeight::MEDIUM)
                    .child(name),
            )
            .when(of > 1, |d| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(content(0.65))
                        .child(format!("{} of {of}", at + 1)),
                )
            })
            .child(div().flex_1())
            .children(toggle)
            .children(edit_button)
            .child(
                text_button("preview-open", "Open", ButtonLook::Secondary)
                    .debug_selector(|| "preview-open".into())
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(OpenSelected), cx)),
            )
            .child(
                theme::tip(
                    theme::icon_button("preview-close", "Close", "cancel-01", true),
                    "Close (Esc)",
                )
                .debug_selector(|| "preview-close".into())
                .on_click(|_, window, cx| window.dispatch_action(Box::new(ClearSearch), cx)),
            )
    }

    /// A video's or song's picture, fit, until its first frame is ready.
    fn poster(
        &mut self,
        modified: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let sharp = Sharp {
            path: self.path.clone(),
            side: fit_side(cx),
            modified,
        };
        let image = window.use_asset::<Sharp>(&sharp, cx).flatten();
        self.hold(sharp, image.clone(), window, cx);
        // Audio without artwork has no poster, and that's no failure.
        match image {
            Some(image) => placed(image, Zoom::default(), None).into_any_element(),
            None => div().size_full().into_any_element(),
        }
    }

    /// Keeps `image` until something else is asked for, which gives it back.
    fn hold(
        &mut self,
        sharp: Sharp,
        image: Option<Arc<RenderImage>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.held.as_ref().is_some_and(|(held, _)| *held != sharp) {
            self.give_back(window, cx);
        }
        self.held = Some((sharp, image));
    }

    fn give_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((old, old_image)) = self.held.take() {
            cx.remove_asset::<Sharp>(&old);
            if let Some(old_image) = old_image {
                cx.drop_image(old_image, Some(window));
            }
        }
    }

    /// The picture, fit or zoomed. Zoomed past what the fitted decode holds, it
    /// decodes in full, and the fitted one stands in until that's ready.
    fn picture(
        &mut self,
        image: Arc<RenderImage>,
        modified: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let bounds = self.frame.get();
        let source = tools::image_size(&image);
        let (_, scale) = place(bounds, source, self.zoom);
        let sharper =
            self.want_actual || (self.zoom.zoomed() && scale * window.scale_factor() > 1.);
        let full = if sharper {
            let sharp = Sharp {
                path: self.path.clone(),
                side: FULL_SIDE,
                modified,
            };
            let full = window.use_asset::<Sharp>(&sharp, cx).flatten();
            self.hold(sharp, full.clone(), window, cx);
            full
        } else {
            self.give_back(window, cx);
            None
        };
        if self.want_actual
            && let Some(full) = &full
            && bounds.size.width > px(0.)
        {
            // One of its pixels to each of the screen's.
            let (_, fit) = place(bounds, tools::image_size(full), Zoom::default());
            let factor = 1. / (fit * window.scale_factor());
            // Zooming stays at fit or closer; only this goes below it.
            self.zoom = if factor < 1. {
                Zoom {
                    level: factor,
                    ..Zoom::default()
                }
            } else {
                Zoom::default().around(factor, bounds.center(), bounds, source)
            };
            self.want_actual = false;
        }
        let movable = self.zoom.movable();
        let grabbing = self.panning.is_some();
        div()
            .id("preview-picture")
            .debug_selector(|| "preview-picture".into())
            .relative()
            .size_full()
            .overflow_hidden()
            .when(movable, |d| {
                d.cursor(if grabbing {
                    gpui::CursorStyle::ClosedHand
                } else {
                    gpui::CursorStyle::OpenHand
                })
            })
            .on_scroll(cx.listener(move |this, event, _, cx| {
                this.scrolled(event, source, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                    if this.zoom.movable() {
                        this.panning = Some(event.position);
                        cx.notify();
                    }
                }),
            )
            .on_mouse_move(
                cx.listener(move |this, event: &gpui::MouseMoveEvent, _, cx| {
                    let Some(last) = this.panning.filter(|_| event.dragging()) else {
                        return;
                    };
                    this.zoom = this
                        .zoom
                        .panned(event.position - last, this.frame.get(), source);
                    this.panning = Some(event.position);
                    cx.notify();
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.panning.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.panning.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .child(placed(
                full.unwrap_or(image),
                self.zoom,
                Some(self.frame.clone()),
            ))
            .child(legend(if movable {
                zoom::MOVE_OR_ZOOM
            } else {
                zoom::ZOOM
            }))
            .into_any_element()
    }

    /// ⌘-scroll zooms what's shown, and scrolling moves it once zoomed.
    pub(super) fn scrolled(
        &mut self,
        event: &gpui::ScrollEvent,
        image: (f32, f32),
        cx: &mut Context<Self>,
    ) {
        if self.rezoom(|zoom, bounds| zoom.scrolled(event, bounds, image)) {
            cx.stop_propagation();
            cx.notify();
        }
    }

    /// Changes the zoom of what's shown, the edit's while it shows a picture,
    /// in the box it's drawn in. Says whether it changed.
    fn rezoom(&mut self, change: impl FnOnce(Zoom, Bounds<Pixels>) -> Option<Zoom>) -> bool {
        if self.editing_image() {
            let Some((bounds, zoom)) = self.edit_zoom() else {
                return false;
            };
            return change(*zoom, bounds).map(|next| *zoom = next).is_some();
        }
        let Some(next) = change(self.zoom, self.frame.get()) else {
            return false;
        };
        self.zoom = next;
        self.want_actual = false;
        true
    }

    /// The size of the picture on screen, the edit's or the preview's.
    fn shown_size(&self) -> Option<(f32, f32)> {
        if self.editing_image() {
            return self.edit_size();
        }
        match &self.body {
            Body::Picture { image, .. } => Some(tools::image_size(image)),
            _ => None,
        }
    }

    /// A pinch zooms the picture under it.
    fn listen_for_pinch(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.pinch.is_some() {
            return;
        }
        let Some(pinch) = zoom::pinch(window) else {
            return;
        };
        let events = pinch.events();
        let task = cx.spawn_in(window, async move |this, cx| {
            while let Ok((delta, at)) = events.recv().await {
                let pinched = this.update_in(cx, |this, window, cx| {
                    // AppKit's points, before the app's UI scale.
                    let at = at / window.content_zoom();
                    let Some(image) = this.shown_size().filter(|_| !this.covered) else {
                        return;
                    };
                    let zoomed = this.rezoom(|zoom, bounds| {
                        bounds
                            .contains(&at)
                            .then(|| zoom.around(1. + delta, at, bounds, image))
                    });
                    if zoomed {
                        cx.notify();
                    }
                });
                if pinched.is_err() {
                    break;
                }
            }
        });
        self.pinch = Some((pinch, task));
    }

    fn html(&self) -> gpui::AnyElement {
        let page = self.page.clone();
        let path = self.path.clone();
        let covered = self.covered;
        canvas(
            |_, _, _| {},
            move |bounds: Bounds<Pixels>, _, window, _| {
                if covered {
                    return;
                }
                let mut page = page.borrow_mut();
                if page.is_none() {
                    *page = Page::new(&path, window);
                }
                if let Some(page) = page.as_ref() {
                    page.place(bounds, window);
                }
            },
        )
        .size_full()
        .into_any_element()
    }

    /// The picture, with the poster under it until its first frame, and the
    /// strip below. Audio has its artwork there instead.
    fn media(
        &mut self,
        video: bool,
        modified: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let framed = self
            .player
            .borrow()
            .as_ref()
            .is_some_and(Player::frame_ready);
        // The player steps aside for an open menu, and this stands in for it.
        let poster = (!framed || self.menu_open()).then(|| self.poster(modified, window, cx));
        let player = self.player.clone();
        let path = self.path.clone();
        let framing = self
            .edit
            .as_ref()
            .map(tools::Edit::framing)
            .unwrap_or_default();
        let silenced = self.edit.as_ref().is_some_and(tools::Edit::sound_removed);
        // Only floating cards cut through the player, so it steps aside for a
        // menu's scrim.
        let covered = self.covered || self.menu_open();
        if self.menu_open()
            && let Some(player) = self.player.borrow().as_ref()
        {
            player.hide();
        }
        let surface = canvas(
            |_, _, _| {},
            move |bounds: Bounds<Pixels>, _, window, cx| {
                if covered {
                    return;
                }
                let mut player = player.borrow_mut();
                if player.is_none() {
                    *player = Player::new(&path, video, window, cx);
                }
                if let Some(player) = player.as_ref() {
                    player.reframe(&framing);
                    player.silence(silenced);
                    player.place(bounds, window);
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        let strip = match self.trim_bar(cx) {
            Some(bar) => bar,
            None => self.strip(cx).into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .debug_selector(|| "preview-media".into())
                    .relative()
                    .flex_1()
                    .min_h_0()
                    // Laid out in the box, as a picture's own height would run
                    // over the strip below.
                    .overflow_hidden()
                    .children(
                        poster.map(|poster| {
                            div().absolute().top_0().left_0().size_full().child(poster)
                        }),
                    )
                    .child(surface),
            )
            .child(strip)
            .into_any_element()
    }

    /// Redraws about 4 times a second while it plays, and while a file loads,
    /// as nothing else says when its length is known. Not at all otherwise.
    fn keep_ticking(&mut self, cx: &mut Context<Self>) {
        let (playing, loaded) = self.player.borrow().as_ref().map_or((false, false), |p| {
            (
                p.playing(),
                p.duration().is_some() && (p.frame_ready() || !p.is_video()),
            )
        });
        if self._ticking.is_some() || !(playing || (!loaded && self.loading_ticks > 0)) {
            return;
        }
        self._ticking = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(250))
                    .await;
                let going = this.update(cx, |this, cx| {
                    cx.notify();
                    let player = this.player.borrow();
                    let playing = player.as_ref().is_some_and(Player::playing);
                    let known = player.as_ref().is_some_and(|p| {
                        p.duration().is_some() && (p.frame_ready() || !p.is_video())
                    });
                    drop(player);
                    this.loading_ticks = this.loading_ticks.saturating_sub(1);
                    let going = playing || (!known && this.loading_ticks > 0);
                    if !going {
                        this._ticking = None;
                    }
                    going
                });
                if !matches!(going, Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// Play, the scrub track, the time and mute. A trimmed video's strip
    /// covers only what's kept.
    fn strip(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let held = self.player.borrow();
        let playing = held.as_ref().is_some_and(Player::playing);
        // Remove Sound decides while it's on, so the button can't contradict it.
        // Read from the edit, as the player only hears of it when it's painted.
        let silenced = self.edit.as_ref().is_some_and(tools::Edit::sound_removed);
        let muted = silenced || held.as_ref().is_some_and(Player::muted);
        let position = held.as_ref().map_or(0., Player::position);
        let duration = held.as_ref().and_then(Player::duration);
        drop(held);
        self.keep_ticking(cx);
        let range = self.trimmed(duration);
        let (from, span) = match (range, duration) {
            (Some((from, to)), _) => (from, Some(to - from)),
            (None, total) => (0., total),
        };
        let position = (position - from).max(0.);
        // Each button's name and the icon that shows the state it's in.
        let play = if playing {
            ("Pause", "pause")
        } else {
            ("Play", "play")
        };
        let mute = if muted {
            ("Unmute", "tool-mute")
        } else {
            ("Mute", "volume")
        };
        let fraction = span.map_or(0., |span| (position / span).clamp(0., 1.)) as f32;
        let track = self.track.clone();
        let measured = self.track.clone();
        theme::pane_bar(theme::TITLE_BAR_HEIGHT)
            .gap_3()
            .flex_shrink_0()
            .border_t_1()
            .border_color(content(0.06))
            .child(
                theme::tip_below(
                    theme::icon_button("preview-play", play.0, play.1, true),
                    play.0,
                )
                .debug_selector(|| "preview-play".into())
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(player) = this.player.borrow().as_ref() {
                        player.toggle(range);
                    }
                    cx.notify();
                })),
            )
            .child(
                div()
                    .id("preview-track")
                    .flex_1()
                    .min_w_0()
                    .h(px(theme::BUTTON_HEIGHT))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                            let bounds = track.get();
                            let width = bounds.size.width.as_f32();
                            if width <= 0. {
                                return;
                            }
                            let at = (event.position.x - bounds.origin.x).as_f32() / width;
                            if let Some(player) = this.player.borrow().as_ref()
                                && let Some(span) = span
                            {
                                player.seek(from + f64::from(at.clamp(0., 1.)) * span);
                            }
                            cx.notify();
                        }),
                    )
                    .child(
                        theme::progress_track()
                            .w_full()
                            .child(theme::progress_fill(fraction))
                            .child(
                                canvas(move |bounds, _, _| measured.set(bounds), |_, _, _, _| {})
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .size_full(),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(theme::TEXT_SMALL))
                    .text_color(content(0.65))
                    .child(match span {
                        Some(span) => format!("{} / {}", clock(position), clock(span)),
                        None => clock(position),
                    }),
            )
            .child(
                theme::tip_below(
                    theme::icon_button("preview-mute", mute.0, mute.1, !silenced),
                    mute.0,
                )
                .debug_selector(|| "preview-mute".into())
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(player) = this.player.borrow().as_ref()
                        && !silenced
                    {
                        player.toggle_muted();
                    }
                    cx.notify();
                })),
            )
    }

    fn system(&self) -> gpui::AnyElement {
        let native = self.native.clone();
        let covered = self.covered;
        let path = self.path.clone();
        let folder = self.folder;
        canvas(
            |_, _, _| {},
            move |bounds: Bounds<Pixels>, _, window, _| {
                if covered {
                    return;
                }
                let mut native = native.borrow_mut();
                if native.is_none() {
                    *native = SystemView::new(window);
                }
                if let Some(native) = native.as_mut() {
                    native.show(&path, folder, bounds, window);
                }
            },
        )
        .size_full()
        .into_any_element()
    }
}

/// Something to say in place of the file.
fn notice(why: impl Into<SharedString>) -> gpui::AnyElement {
    div()
        .debug_selector(|| "preview-notice".into())
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(theme::TEXT_BODY))
        .text_color(content(0.65))
        .child(why.into())
        .into_any_element()
}

/// A picture where `place` puts it, painted there rather than laid out, so what's
/// drawn and where a mark lands can't disagree. Left to layout, a picture's own
/// height overruns a box shorter than it is. `frame` learns the box it's in.
fn placed(
    image: Arc<RenderImage>,
    zoom: Zoom,
    frame: Option<Rc<Cell<Bounds<Pixels>>>>,
) -> impl IntoElement {
    canvas(
        move |bounds, _, _| {
            if let Some(frame) = &frame {
                frame.set(bounds);
            }
        },
        move |bounds: Bounds<Pixels>, _, window, _| {
            let source = tools::image_size(&image);
            let (origin, scale) = place(bounds, source, zoom);
            let drawn = Bounds::new(
                origin,
                gpui::size(px(source.0 * scale), px(source.1 * scale)),
            );
            let _ = window.paint_image(
                drawn,
                drawn,
                gpui::Corners::default(),
                image.clone(),
                0,
                false,
            );
        },
    )
    .size_full()
}

/// How to zoom, in a corner over the picture.
fn legend(text: &'static str) -> impl IntoElement {
    div().absolute().right_2().bottom_2().child(
        theme::floating(theme::Elevation::Popover)
            .debug_selector(|| "preview-legend".into())
            .px_2()
            .py_1()
            .text_size(px(theme::TEXT_SMALL))
            .text_color(content(0.65))
            .child(text),
    )
}

/// The side to decode a picture at to fill the window.
fn fit_side(cx: &App) -> u32 {
    match FIT_SIDE.load(Ordering::Relaxed) {
        0 => cx.primary_display().map_or(4096, |display| {
            let size = display.bounds().size;
            // Screens are Retina, and a bigger decode only costs a little.
            (size.width.max(size.height).as_f32() * 2.).ceil() as u32
        }),
        side => side,
    }
}

/// A read nobody wants any more gives its picture back.
fn drop_body(body: Body, cx: &mut App) {
    if let Body::Picture { image, .. } = body {
        give_back_image(image, cx);
    }
}

/// Frees `image` on the GPU once the window being updated is back among the
/// app's windows, as `drop_image` can't reach it during its own update.
pub(super) fn give_back_image(image: Arc<RenderImage>, cx: &mut App) {
    cx.defer(move |cx| cx.drop_image(image, None));
}

/// Whether this platform hosts the native views that draw web pages and
/// everything else Quick Look reads.
const NATIVE_VIEWS: bool = cfg!(target_os = "macos");

fn read(path: &Path, side: u32) -> Body {
    let notice = |why: &str| Body::Notice(why.to_string());
    let kind = match preview::classify(path) {
        // Without a web view, a page is its source.
        Kind::Html if !NATIVE_VIEWS => Kind::Text,
        // mpv plays what AVFoundation can't.
        Kind::Unplayable if !NATIVE_VIEWS && Player::available() => Kind::Video,
        Kind::Video | Kind::Audio if !Player::available() => Kind::System,
        kind => kind,
    };
    match kind {
        Kind::NotDownloaded => Body::NotDownloaded,
        Kind::NeedsAccess => notice("Needs Full Disk Access to preview."),
        // What the installed thumbnailer draws: a PDF's first page, a video's
        // frame.
        Kind::Unplayable | Kind::System if !NATIVE_VIEWS => {
            let drawn = thumbnails::generate(path, side, &|| false)
                .ok()
                .and_then(crate::thumbnails::render_image);
            match drawn {
                Some(image) => Body::Picture {
                    modified: modified(path),
                    image: Arc::new(image),
                },
                None => notice("There's no preview of this kind of file here. Use Open With."),
            }
        }
        Kind::Unplayable => notice("macOS can't play this format. Use Open With."),
        Kind::System => Body::System,
        Kind::Html => Body::Html,
        Kind::Video => Body::Media {
            video: true,
            modified: modified(path),
        },
        Kind::Audio => Body::Media {
            video: false,
            modified: modified(path),
        },
        Kind::Animated => Body::Animated,
        Kind::Picture => {
            let decoded = thumbnails::picture(path, side)
                .ok()
                .and_then(crate::thumbnails::render_image);
            match decoded {
                Some(image) => Body::Picture {
                    modified: modified(path),
                    image: Arc::new(image),
                },
                None => notice("This picture can't be shown."),
            }
        }
        Kind::Archive => archive_rows(path),
        Kind::Text => match preview::read_text(path) {
            Ok(file) => Body::Text {
                lines: Arc::new(syntax::file(&file.text, path)),
                pretty: preview::prettified(&file, path)
                    .map(|pretty| Arc::new(syntax::file(&pretty, path))),
                cut: file.cut,
                secrets: None,
            },
            Err(why) => Body::Notice(why),
        },
        Kind::Env => match preview::read_text(path) {
            Ok(file) => Body::Text {
                lines: Arc::new(syntax::env(&file.text)),
                cut: file.cut,
                secrets: Some(Arc::new(preview::env_values(&file.text))),
                pretty: None,
            },
            Err(why) => Body::Notice(why),
        },
        Kind::Markdown => match preview::read_text(path) {
            Ok(file) => {
                let folder = path.parent().unwrap_or(path);
                let mut blocks = markdown::parse(&file.text, folder);
                // GPUI reads an image with no gate, so only what can't prompt
                // or download gets that far.
                blocks.retain(|block| match block {
                    Block::Image(path) => {
                        matches!(preview::classify(path), Kind::Picture | Kind::Animated)
                    }
                    _ => true,
                });
                Body::Markdown {
                    blocks: Arc::new(blocks),
                    source: Arc::new(syntax::file(&file.text, path)),
                }
            }
            Err(why) => Body::Notice(why),
        },
    }
}

fn modified(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |at| at.as_secs())
}

fn archive_rows(path: &Path) -> Body {
    match cloud::without_downloads(|| Archive::open(path)) {
        Ok(archive) => {
            let names: Vec<String> = archive.names().map(String::from).collect();
            let said = format!(
                "{} {}",
                archive.total,
                if archive.total == 1 { "item" } else { "items" }
            );
            Body::Rows(Arc::new(names), Some(said))
        }
        Err(why) => Body::Notice(why),
    }
}

/// Text a preview shows as rows, for selecting and copying.
enum Shown {
    Lines(Arc<Vec<Line>>),
    /// An env file's lines, each up to the value it hides.
    Hiding(Arc<Vec<Line>>, Secrets),
    Blocks(Arc<Vec<Block>>),
}

impl Shown {
    fn len(&self) -> usize {
        match self {
            Shown::Lines(lines) | Shown::Hiding(lines, _) => lines.len(),
            Shown::Blocks(blocks) => blocks.len(),
        }
    }

    fn text(&self, row: usize) -> &str {
        match self {
            Shown::Lines(lines) => lines.get(row).map_or("", |line| &line.text),
            Shown::Hiding(lines, secrets) => {
                lines
                    .get(row)
                    .map_or("", |line| match secrets.get(row).cloned().flatten() {
                        Some(secret) => &line.text[..secret.start],
                        None => &line.text,
                    })
            }
            Shown::Blocks(blocks) => blocks.get(row).map_or("", Block::text),
        }
    }
}

/// What the rows of shown text need to be selected: the view to tell, and
/// what's selected now.
#[derive(Clone)]
struct Selecting {
    view: WeakEntity<PreviewView>,
    selected: Option<Selection>,
}

impl Selecting {
    /// `styles` for row `row`, `len` bytes long, with what's selected of it
    /// painted over them.
    fn paint(&self, row: usize, len: usize, styles: Spanned) -> Spanned {
        let selected = self.selected.and_then(|selected| selected.in_row(row, len));
        highlighted(styles, selected, theme::accent().opacity(0.35))
    }

    /// `element`, row `row`, selecting the text laid out in `layout` as it's
    /// pressed and dragged.
    fn row(&self, row: usize, layout: TextLayout, element: Div) -> Div {
        let caret = move |layout: &TextLayout, at| Caret {
            row,
            offset: layout
                .index_for_position(at)
                .unwrap_or_else(|nearest| nearest),
        };
        let (pressed, dragged) = (self.view.clone(), self.view.clone());
        let pressed_layout = layout.clone();
        element
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(MouseButton::Left, move |event, _, cx| {
                let at = caret(&pressed_layout, event.position);
                let (clicks, extend) = (event.click_count, event.modifiers.shift);
                pressed
                    .update(cx, |this, cx| this.press_text(at, clicks, extend, cx))
                    .ok();
            })
            .on_mouse_move(move |event, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    let at = caret(&layout, event.position);
                    dragged.update(cx, |this, cx| this.drag_text(at, cx)).ok();
                }
            })
    }
}

/// Styles over ranges of a text, sorted and apart.
type Spanned = Vec<(Range<usize>, HighlightStyle)>;

/// What `spans` say each piece of code is, in the palette's colors.
fn colors(spans: &Spans) -> Spanned {
    spans
        .iter()
        .map(|(range, kind)| {
            let style = HighlightStyle {
                color: Some(theme::syntax(*kind)),
                ..Default::default()
            };
            (range.clone(), style)
        })
        .collect()
}

/// `hidden` blurs those parts of the lines. Long lines wrap at the pane's edge.
fn text_rows(
    lines: Arc<Vec<Line>>,
    hidden: Option<Secrets>,
    selecting: Option<Selecting>,
    state: Option<ListState>,
) -> gpui::AnyElement {
    let Some(state) = state else {
        return div().into_any_element();
    };
    let digits = lines.len().max(1).ilog10() as usize + 1;
    let rows = list(state, move |ix, _, _| {
        let line = &lines[ix];
        let secret = hidden.as_ref().and_then(|hidden| hidden.get(ix)?.clone());
        // A hidden value's line shows up to the value, then a blur.
        let end = secret
            .as_ref()
            .map_or(line.text.len(), |secret| secret.start);
        let shown = &line.text[..end];
        let spans: Spans = line
            .spans
            .iter()
            .filter(|(range, _)| range.start < end)
            .map(|(range, kind)| (range.start..range.end.min(end), *kind))
            .collect();
        let styles = match &selecting {
            Some(selecting) => selecting.paint(ix, end, colors(&spans)),
            None => colors(&spans),
        };
        let styled = StyledText::new(shown.to_string()).with_highlights(styles);
        let layout = styled.layout().clone();
        let text = match secret {
            Some(_) => {
                let mut seed = DefaultHasher::new();
                (ix, shown).hash(&mut seed);
                div()
                    .flex()
                    .flex_wrap()
                    .child(div().max_w_full().child(styled))
                    .child(
                        div()
                            .h(px(theme::ROW_HEIGHT - 8.))
                            .child(blurred(seed.finish())),
                    )
                    .into_any_element()
            }
            None => styled.into_any_element(),
        };
        let row = div()
            .w_full()
            .px_3()
            .flex()
            .gap_3()
            .line_height(px(theme::ROW_HEIGHT - 8.))
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(content(0.65))
                    .child(format!("{:>digits$}", ix + 1)),
            )
            .child(div().flex_1().min_w_0().child(text));
        match &selecting {
            Some(selecting) => selecting.row(ix, layout, row).into_any_element(),
            None => row.into_any_element(),
        }
    })
    .size_full()
    .py_3();
    div()
        .size_full()
        .font_family(theme::mono_font())
        .text_size(px(theme::TEXT_SMALL))
        .child(rows)
        .into_any_element()
}

/// Blurred letters where a value would be, made up from `seed`. Values are
/// never drawn, so the blur gives nothing of them away.
fn blurred(seed: u64) -> impl IntoElement {
    const LETTERS: &[u8] = b"abcdefghijklmnopqrstuvwxyzaceimnorsuvwxzAKRT2479-_.";
    let mut state = seed | 1;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let count = 16 + next() % 17;
    let stand_in =
        (0..count).map(move |_| char::from(LETTERS[(next() % LETTERS.len() as u64) as usize]));
    div()
        .debug_selector(|| "preview-secret".into())
        .h_full()
        .flex()
        .items_end()
        .pb(px(10.5))
        .children(stand_in.map(|letter| {
            let (height, lift) = match letter {
                'A'..='Z' | '0'..='9' | 'b' | 'd' | 'f' | 'h' | 'k' | 'l' | 't' => (4., 0.),
                'g' | 'j' | 'p' | 'q' | 'y' => (4., -3.),
                'a'..='z' => (1., 0.),
                _ => (0., 0.),
            };
            div()
                .flex_shrink_0()
                .w_0()
                .mx(px(4.))
                .mb(px(lift))
                .h(px(height))
                .when(height > 0., |d| d.shadow(theme::blurred_letter()))
        }))
}

/// `inline`'s text with its styles, and where it's laid out. `paint` adds to
/// the styles. A link doesn't open from a press that selected text in `view`.
fn inline_text(
    id: (&'static str, usize),
    inline: &Inline,
    paint: impl Fn(Spanned) -> Spanned,
    view: Option<WeakEntity<PreviewView>>,
) -> (gpui::AnyElement, TextLayout) {
    let mut spans: Spanned = Vec::new();
    for range in &inline.bold {
        spans.push((
            range.clone(),
            HighlightStyle {
                font_weight: Some(FontWeight::SEMIBOLD),
                ..Default::default()
            },
        ));
    }
    for range in &inline.italic {
        spans.push((
            range.clone(),
            HighlightStyle {
                font_style: Some(gpui::FontStyle::Italic),
                ..Default::default()
            },
        ));
    }
    for range in &inline.code {
        spans.push((
            range.clone(),
            HighlightStyle {
                background_color: Some(content(0.08)),
                ..Default::default()
            },
        ));
    }
    let links = inline.links.clone();
    for (range, _) in &links {
        spans.push((
            range.clone(),
            HighlightStyle {
                color: Some(theme::accent()),
                ..Default::default()
            },
        ));
    }
    spans.sort_by_key(|(range, _)| range.start);
    // Overlapping styles aren't allowed, so the first wins.
    let mut end = 0;
    spans.retain(|(range, _)| {
        let keep = range.start >= end;
        if keep {
            end = range.end;
        }
        keep
    });
    let styled = StyledText::new(inline.text.clone()).with_highlights(paint(spans));
    let layout = styled.layout().clone();
    if links.is_empty() {
        return (styled.into_any_element(), layout);
    }
    let ranges: Vec<_> = links.iter().map(|(range, _)| range.clone()).collect();
    let text = InteractiveText::new(id, styled)
        .on_click(ranges, move |ix, _, cx| {
            let selecting = view
                .as_ref()
                .and_then(WeakEntity::upgrade)
                .is_some_and(|view| {
                    view.read(cx)
                        .selected
                        .is_some_and(|selected| !selected.is_empty())
                });
            if selecting {
                return;
            }
            let url = &links[ix].1;
            // Only out to the browser, and only when clicked.
            if url.starts_with("https://") || url.starts_with("http://") {
                cx.open_url(url);
            }
        })
        .into_any_element();
    (text, layout)
}

/// Block `ix` and, when it has text, where that's laid out.
fn block(
    ix: usize,
    block: &Block,
    selecting: Option<&Selecting>,
) -> (gpui::AnyElement, Option<TextLayout>) {
    let id = ("markdown", ix);
    let paint = |styles| match selecting {
        Some(selecting) => selecting.paint(ix, block.text().len(), styles),
        None => styles,
    };
    let view = || selecting.map(|selecting| selecting.view.clone());
    match block {
        Block::Heading(level, inline) => {
            let (text, layout) = inline_text(id, inline, paint, view());
            let heading = div()
                .pt_3()
                .pb_1()
                .font_weight(FontWeight::SEMIBOLD)
                .text_size(px(match level {
                    1 => theme::TEXT_TITLE + 4.,
                    2 => theme::TEXT_TITLE + 2.,
                    _ => theme::TEXT_TITLE,
                }))
                .child(text);
            (heading.into_any_element(), Some(layout))
        }
        Block::Paragraph(inline) => {
            let (text, layout) = inline_text(id, inline, paint, view());
            (div().pb_2().child(text).into_any_element(), Some(layout))
        }
        Block::Quote(inline) => {
            let (text, layout) = inline_text(id, inline, paint, view());
            let quote = div()
                .pb_2()
                .pl_3()
                .border_l_2()
                .border_color(content(0.12))
                .text_color(content(0.65))
                .child(text);
            (quote.into_any_element(), Some(layout))
        }
        Block::Item(marker, depth, inline) => {
            let (text, layout) = inline_text(id, inline, paint, view());
            let item = div()
                .pb_1()
                .pl(px(16. * *depth as f32))
                .flex()
                .gap_2()
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(content(0.65))
                        .child(marker.clone()),
                )
                .child(div().min_w_0().child(text));
            (item.into_any_element(), Some(layout))
        }
        Block::Code(text, spans) => {
            let text = StyledText::new(text.clone()).with_highlights(paint(colors(spans)));
            let layout = text.layout().clone();
            let code = div()
                .mb_2()
                .p_2()
                .rounded(px(theme::radius_row()))
                .bg(content(0.06))
                .font_family(theme::mono_font())
                .text_size(px(theme::TEXT_SMALL))
                .child(text);
            (code.into_any_element(), Some(layout))
        }
        Block::Image(path) => {
            let image = div().pb_2().child(
                gpui::img(path.clone())
                    .max_w_full()
                    .max_h(px(480.))
                    .object_fit(gpui::ObjectFit::ScaleDown),
            );
            (image.into_any_element(), None)
        }
        Block::Rule => (
            div().my_2().h(px(1.)).bg(content(0.12)).into_any_element(),
            None,
        ),
    }
}

impl Render for PreviewView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let side = viewport.width.max(viewport.height).as_f32() * window.scale_factor();
        FIT_SIDE.store(side.ceil() as u32, Ordering::Relaxed);
        if matches!(self.body, Body::Picture { .. }) || self.editing_image() {
            self.listen_for_pinch(window, cx);
        } else {
            self.pinch = None;
        }
        // Editing, the title row itself holds the tools.
        let header = match self.edit_row(cx) {
            Some(row) => row,
            None => self.header(cx).into_any_element(),
        };
        let edit_error = self.edit_error();
        if !matches!(self.body, Body::System) {
            self.native.borrow_mut().take();
        }
        if !matches!(self.body, Body::Media { .. }) {
            self.player.borrow_mut().take();
        }
        if !matches!(self.body, Body::Html) {
            self.page.borrow_mut().take();
        }
        let selecting = self.shown_text().map(|_| Selecting {
            view: cx.entity().downgrade(),
            selected: self.selected,
        });
        let content_view: gpui::AnyElement = match &self.body {
            Body::Loading => div().size_full().into_any_element(),
            Body::Notice(why) => notice(why.clone()),
            Body::NotDownloaded => self.not_downloaded(cx),
            Body::Text {
                lines,
                cut,
                secrets,
                pretty,
            } => {
                let cut = *cut;
                let hidden = secrets.clone().filter(|_| !self.revealed);
                let lines = match pretty {
                    Some(pretty) if self.prettified => pretty.clone(),
                    _ => lines.clone(),
                };
                let rows = text_rows(lines, hidden, selecting, self.lines.clone());
                div()
                    .debug_selector(|| "preview-text".into())
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(div().flex_1().min_h_0().child(rows))
                    .when(cut, |d| {
                        d.child(
                            theme::pane_bar(theme::PATH_BAR_HEIGHT)
                                .flex_shrink_0()
                                .text_size(px(theme::TEXT_SMALL))
                                .text_color(content(0.65))
                                .child(format!(
                                    "Showing the first {} MB.",
                                    TEXT_LIMIT / 1024 / 1024
                                )),
                        )
                    })
                    .into_any_element()
            }
            Body::Markdown { blocks, source } => {
                if self.show_source || self.blocks.is_none() {
                    text_rows(source.clone(), None, selecting, self.lines.clone())
                } else {
                    let blocks = blocks.clone();
                    let state = self
                        .blocks
                        .clone()
                        .unwrap_or_else(|| ListState::new(0, ListAlignment::Top, px(400.)));
                    div()
                        .debug_selector(|| "preview-markdown".into())
                        .size_full()
                        .text_size(px(theme::TEXT_BODY))
                        .child(
                            list(state, move |ix, _, _| {
                                let (element, layout) = block(ix, &blocks[ix], selecting.as_ref());
                                let row = div().px_4().child(element);
                                match (&selecting, layout) {
                                    (Some(selecting), Some(layout)) => {
                                        selecting.row(ix, layout, row).into_any_element()
                                    }
                                    _ => row.into_any_element(),
                                }
                            })
                            .size_full()
                            .py_2(),
                        )
                        .into_any_element()
                }
            }
            Body::Picture { .. } if self.editing_image() => self.edit_surface(window, cx),
            Body::Picture { modified, image } => {
                let (modified, image) = (*modified, image.clone());
                self.picture(image, modified, window, cx)
            }
            // Out of flow, as a tall picture's height would otherwise run out of
            // the box.
            Body::Animated => div()
                .relative()
                .size_full()
                .overflow_hidden()
                .child(
                    gpui::img(self.path.clone())
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .object_fit(gpui::ObjectFit::Contain),
                )
                .into_any_element(),
            Body::Rows(names, said) => {
                let names = names.clone();
                let said = said.clone();
                div()
                    .debug_selector(|| "preview-rows".into())
                    .size_full()
                    .flex()
                    .flex_col()
                    .children(said.map(|said| {
                        theme::pane_bar(theme::PATH_BAR_HEIGHT)
                            .flex_shrink_0()
                            .text_size(px(theme::TEXT_SMALL))
                            .text_color(content(0.65))
                            .child(said)
                    }))
                    .child(
                        uniform_list("preview-rows", names.len(), move |range, _, _| {
                            range
                                .map(|ix| {
                                    div()
                                        .h(px(theme::ROW_HEIGHT))
                                        .px_3()
                                        .flex()
                                        .items_center()
                                        .truncate()
                                        .text_size(px(theme::TEXT_BODY))
                                        .child(names[ix].clone())
                                })
                                .collect()
                        })
                        .track_scroll(&self.scroll)
                        .flex_1(),
                    )
                    .into_any_element()
            }
            Body::System => self.system(),
            Body::Html => self.html(),
            Body::Media { .. } if self.editing_image() => {
                // Under the crop's handles, in place of the player.
                if let Some(player) = self.player.borrow().as_ref() {
                    player.hide();
                }
                self.edit_surface(window, cx)
            }
            Body::Media { video, modified } => {
                let (video, modified) = (*video, *modified);
                self.media(video, modified, window, cx)
            }
        };
        div()
            .debug_selector(|| "preview".into())
            // Not a press on the list, which would let go of the selection.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.dragging_text = false;
                    cx.stop_propagation();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.dragging_text = false),
            )
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(header)
            .children(edit_error)
            .child(div().flex_1().min_h_0().child(content_view))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_that_cant_be_decoded_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let broken = dir.path().join("broken.png");
        std::fs::write(&broken, b"not a picture").unwrap();
        assert!(matches!(
            read(&broken, 256),
            Body::Notice(why) if why == "This picture can't be shown."
        ));
    }
}
