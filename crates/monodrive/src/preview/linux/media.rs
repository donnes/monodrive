//! Video and audio through libmpv, opened when first needed, so a system
//! without it shows posters and no controls. GPUI can't host a video surface
//! on Linux, so mpv draws each frame into memory on a thread of its own and the
//! preview paints the newest one as an image, waking only when one arrives.

use super::{Zoom, place};
use gpui::{App, Bounds, Corners, Pixels, RenderImage, Window, px, size};
use monodrive_core::edits::Clip;
use std::cell::{Cell, RefCell};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::mem::ManuallyDrop;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;

pub struct Player {
    /// Taken in `drop`, to shut down off the UI thread.
    mpv: ManuallyDrop<Mpv>,
    /// `None` for audio, which has nothing to draw.
    video: Option<Video>,
    /// Muted with the strip's button.
    muted: Cell<bool>,
}

struct Video {
    frames: Arc<Frames>,
    renderer: Option<JoinHandle<()>>,
    /// The frame last painted, which leaves GPUI's atlas when the next one
    /// replaces it.
    painted: Rc<RefCell<Option<Arc<RenderImage>>>>,
}

impl Player {
    /// Whether this system can play anything: libmpv is installed.
    pub fn available() -> bool {
        Api::get().is_some()
    }

    /// Paused at the start. `None` when libmpv is missing or can't open it.
    pub fn new(path: &Path, video: bool, window: &Window, cx: &App) -> Option<Self> {
        let path = CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
        let mpv = Mpv::new()?;
        if video {
            mpv.option(c"vo", c"libmpv");
        } else {
            mpv.option(c"vid", c"no");
        }
        mpv.option(c"pause", c"yes");
        mpv.option(c"keep-open", c"yes");
        mpv.option(c"load-scripts", c"no");
        mpv.option(c"audio-client-name", c"Monodrive");
        mpv.initialize()?;
        let video = if video {
            Some(Video::new(&mpv, window, cx)?)
        } else {
            None
        };
        mpv.command(&[c"loadfile", &path]);
        Some(Self {
            mpv: ManuallyDrop::new(mpv),
            video,
            muted: Cell::new(false),
        })
    }

    /// Paints the newest frame in `bounds`, where the poster sat, and asks for
    /// the next ones at that size.
    pub fn place(&self, bounds: Bounds<Pixels>, window: &mut Window) {
        let Some(video) = &self.video else {
            return;
        };
        let Some((source, quarters)) = self.mpv.display_shape() else {
            return;
        };
        let (_, scale) = place(bounds, source, Zoom::default());
        let device = window.scale_factor() * scale;
        video.frames.resize(Target {
            size: (
                (source.0 * device).round() as i32,
                (source.1 * device).round() as i32,
            ),
            quarters,
        });
        let Some(frame) = video.frames.newest() else {
            return;
        };
        let replaced = video.painted.replace(Some(frame.clone()));
        if let Some(old) = replaced
            && !Arc::ptr_eq(&old, &frame)
        {
            let _ = window.drop_image(old);
        }
        let drawn = frame.size(0);
        let drawn = (
            drawn.width.0 as f32 / window.scale_factor(),
            drawn.height.0 as f32 / window.scale_factor(),
        );
        let (origin, scale) = place(bounds, drawn, Zoom::default());
        let at = Bounds::new(origin, size(px(drawn.0 * scale), px(drawn.1 * scale)));
        let _ = window.paint_image(at, at, Corners::default(), frame, 0, false);
    }

    /// Edit mode, which crops and turns, doesn't exist on Linux.
    pub fn reframe(&self, _clips: &[Clip]) {}

    /// Nothing sits above GPUI to move aside: a covered pane doesn't paint it.
    pub fn hide(&self) {}

    /// Whether a video's first frame is ready, when the poster can go.
    pub fn frame_ready(&self) -> bool {
        self.video
            .as_ref()
            .is_some_and(|video| video.frames.newest().is_some())
    }

    pub fn is_video(&self) -> bool {
        self.video.is_some()
    }

    /// At its end, mpv keeps the last frame and pauses.
    pub fn playing(&self) -> bool {
        self.mpv.flag(c"pause") == Some(false)
    }

    /// Play or pause, within `range` when there is one, stopping at its end.
    /// Playing from its end or from outside it starts at its start.
    pub fn toggle(&self, range: Option<(f64, f64)>) {
        if self.playing() {
            self.mpv.set_flag(c"pause", true);
            return;
        }
        let Some((from, to)) = range.or_else(|| Some((0., self.duration()?))) else {
            return;
        };
        let end = range.map_or_else(|| c"none".to_owned(), |(_, to)| seconds(to));
        self.mpv.set_string(c"end", &end);
        let at = self.position();
        if at < from || at >= to - 0.05 {
            self.seek(from);
        } else if self.mpv.flag(c"eof-reached") == Some(true) {
            // Stopped at an earlier end, mpv plays on only after a seek.
            self.seek(at);
        }
        self.mpv.set_flag(c"pause", false);
    }

    /// Seconds in.
    pub fn position(&self) -> f64 {
        self.mpv.double(c"time-pos").unwrap_or(0.)
    }

    /// Seconds long, once the file has loaded.
    pub fn duration(&self) -> Option<f64> {
        self.mpv
            .double(c"duration")
            .filter(|seconds| seconds.is_finite() && *seconds > 0.)
    }

    pub fn seek(&self, seconds_in: f64) {
        self.mpv
            .command(&[c"seek", &seconds(seconds_in), c"absolute+exact"]);
    }

    pub fn muted(&self) -> bool {
        self.muted.get()
    }

    pub fn toggle_muted(&self) {
        self.muted.set(!self.muted.get());
        self.mpv.set_flag(c"mute", self.muted.get());
    }

    /// Edit mode, which removes sound, doesn't exist on Linux.
    pub fn silence(&self, _silenced: bool) {}
}

impl Drop for Player {
    /// Shutting mpv down waits for its threads and the sound output, so it
    /// happens off the UI thread. The renderer stops first, as mpv must be
    /// left with no render context.
    fn drop(&mut self) {
        self.mpv.set_flag(c"pause", true);
        let renderer = self.video.as_mut().map(|video| {
            video.frames.stop();
            video.renderer.take()
        });
        // SAFETY: nothing uses `self.mpv` after this.
        let mpv = unsafe { ManuallyDrop::take(&mut self.mpv) };
        std::thread::spawn(move || {
            if let Some(Some(renderer)) = renderer {
                let _ = renderer.join();
            }
            drop(mpv);
        });
    }
}

fn seconds(seconds: f64) -> CString {
    CString::new(format!("{seconds:.3}")).unwrap_or_default()
}

impl Video {
    fn new(mpv: &Mpv, window: &Window, cx: &App) -> Option<Self> {
        let frames = Arc::new(Frames::default());
        let context = RenderContext::new(mpv, &frames)?;
        let (woken, wake) = async_channel::bounded::<()>(1);
        let renderer = {
            let frames = frames.clone();
            std::thread::Builder::new()
                .name("mpv-render".into())
                .spawn(move || frames.render(context, &woken))
                .ok()?
        };
        let painted = Rc::new(RefCell::new(None::<Arc<RenderImage>>));
        let view = window.current_view();
        let held = painted.clone();
        // Lives until the renderer stops, then takes the last frame out of the
        // atlas, which only the window can do.
        window
            .spawn(cx, async move |cx| {
                while wake.recv().await.is_ok() {
                    if cx.update(|_, cx| cx.notify(view)).is_err() {
                        return;
                    }
                }
                let _ = cx.update(|window, _| {
                    if let Some(frame) = held.take() {
                        let _ = window.drop_image(frame);
                    }
                });
            })
            .detach();
        Some(Self {
            frames,
            renderer: Some(renderer),
            painted,
        })
    }
}

/// What the render thread and the preview share.
#[derive(Default)]
struct Frames {
    state: Mutex<FrameState>,
    changed: Condvar,
}

#[derive(Default)]
struct FrameState {
    target: Target,
    newest: Option<Arc<RenderImage>>,
    /// mpv has an update, or the size changed.
    due: bool,
    stopped: bool,
}

/// How the preview paints frames.
#[derive(Clone, Copy, Default, PartialEq)]
struct Target {
    /// In device pixels, upright.
    size: (i32, i32),
    /// Quarter turns clockwise, which mpv's software renderer leaves to us.
    quarters: u32,
}

impl Frames {
    fn newest(&self) -> Option<Arc<RenderImage>> {
        self.lock().newest.clone()
    }

    fn resize(&self, target: Target) {
        let mut state = self.lock();
        if state.target != target {
            state.target = target;
            state.due = true;
            self.changed.notify_one();
        }
    }

    fn stop(&self) {
        self.lock().stopped = true;
        self.changed.notify_one();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FrameState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The render thread: draws a frame whenever mpv has one or the size
    /// changes, until stopped. It calls nothing but the render API, as mpv
    /// requires.
    fn render(&self, context: RenderContext, woken: &async_channel::Sender<()>) {
        loop {
            let target = {
                let mut state = self.lock();
                while !state.due && !state.stopped {
                    state = self
                        .changed
                        .wait(state)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
                if state.stopped {
                    return;
                }
                state.due = false;
                state.target
            };
            context.update();
            let Some(frame) = context.render(target) else {
                continue;
            };
            self.lock().newest = Some(Arc::new(frame));
            let _ = woken.try_send(());
        }
    }
}

/// libmpv's functions, opened once.
struct Api {
    _library: libloading::Library,
    create: unsafe extern "C" fn() -> *mut c_void,
    initialize: unsafe extern "C" fn(*mut c_void) -> c_int,
    terminate_destroy: unsafe extern "C" fn(*mut c_void),
    set_option_string: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> c_int,
    command: unsafe extern "C" fn(*mut c_void, *mut *const c_char) -> c_int,
    set_property: unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut c_void) -> c_int,
    get_property: unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut c_void) -> c_int,
    render_context_create:
        unsafe extern "C" fn(*mut *mut c_void, *mut c_void, *mut RenderParam) -> c_int,
    render_context_set_update_callback:
        unsafe extern "C" fn(*mut c_void, unsafe extern "C" fn(*mut c_void), *mut c_void),
    render_context_update: unsafe extern "C" fn(*mut c_void) -> u64,
    render_context_render: unsafe extern "C" fn(*mut c_void, *mut RenderParam) -> c_int,
    render_context_free: unsafe extern "C" fn(*mut c_void),
}

const FORMAT_STRING: c_int = 1;
const FORMAT_FLAG: c_int = 3;
const FORMAT_INT64: c_int = 4;
const FORMAT_DOUBLE: c_int = 5;

#[repr(C)]
struct RenderParam {
    kind: c_int,
    data: *mut c_void,
}

const PARAM_INVALID: c_int = 0;
const PARAM_API_TYPE: c_int = 1;
const PARAM_SW_SIZE: c_int = 17;
const PARAM_SW_FORMAT: c_int = 18;
const PARAM_SW_STRIDE: c_int = 19;
const PARAM_SW_POINTER: c_int = 20;

impl Api {
    fn get() -> Option<&'static Self> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(|| {
            // SAFETY: libmpv's initializers are safe to run, and each symbol
            // has the signature mpv's client.h and render.h give it.
            unsafe {
                let library = libloading::Library::new("libmpv.so.2").ok()?;
                Some(Api {
                    create: *library.get(b"mpv_create\0").ok()?,
                    initialize: *library.get(b"mpv_initialize\0").ok()?,
                    terminate_destroy: *library.get(b"mpv_terminate_destroy\0").ok()?,
                    set_option_string: *library.get(b"mpv_set_option_string\0").ok()?,
                    command: *library.get(b"mpv_command\0").ok()?,
                    set_property: *library.get(b"mpv_set_property\0").ok()?,
                    get_property: *library.get(b"mpv_get_property\0").ok()?,
                    render_context_create: *library.get(b"mpv_render_context_create\0").ok()?,
                    render_context_set_update_callback: *library
                        .get(b"mpv_render_context_set_update_callback\0")
                        .ok()?,
                    render_context_update: *library.get(b"mpv_render_context_update\0").ok()?,
                    render_context_render: *library.get(b"mpv_render_context_render\0").ok()?,
                    render_context_free: *library.get(b"mpv_render_context_free\0").ok()?,
                    _library: library,
                })
            }
        })
        .as_ref()
    }
}

/// One mpv instance, which its client API lets any thread use.
struct Mpv {
    api: &'static Api,
    handle: *mut c_void,
}

// SAFETY: libmpv's client API is thread-safe.
unsafe impl Send for Mpv {}
// SAFETY: as above.
unsafe impl Sync for Mpv {}

impl Mpv {
    fn new() -> Option<Self> {
        let api = Api::get()?;
        // SAFETY: a plain constructor.
        let handle = unsafe { (api.create)() };
        (!handle.is_null()).then_some(Self { api, handle })
    }

    fn initialize(&self) -> Option<()> {
        // SAFETY: a live handle, initialized once.
        (unsafe { (self.api.initialize)(self.handle) } >= 0).then_some(())
    }

    fn option(&self, name: &CStr, value: &CStr) {
        // SAFETY: a live handle and NUL-terminated strings.
        unsafe { (self.api.set_option_string)(self.handle, name.as_ptr(), value.as_ptr()) };
    }

    fn command(&self, args: &[&CStr]) {
        let mut args: Vec<*const c_char> = args.iter().map(|arg| arg.as_ptr()).collect();
        args.push(std::ptr::null());
        // SAFETY: a live handle and a NULL-terminated array of strings.
        unsafe { (self.api.command)(self.handle, args.as_mut_ptr()) };
    }

    fn set_flag(&self, name: &CStr, value: bool) {
        let mut value = c_int::from(value);
        // SAFETY: a live handle, and an int as FORMAT_FLAG asks.
        unsafe {
            (self.api.set_property)(
                self.handle,
                name.as_ptr(),
                FORMAT_FLAG,
                (&raw mut value).cast(),
            )
        };
    }

    fn set_string(&self, name: &CStr, value: &CStr) {
        let mut value = value.as_ptr();
        // SAFETY: a live handle, and a pointer to a string as FORMAT_STRING asks.
        unsafe {
            (self.api.set_property)(
                self.handle,
                name.as_ptr(),
                FORMAT_STRING,
                (&raw mut value).cast(),
            )
        };
    }

    fn get<T: Default>(&self, name: &CStr, format: c_int) -> Option<T> {
        let mut value = T::default();
        // SAFETY: a live handle, and a `T` the size `format` writes.
        let status = unsafe {
            (self.api.get_property)(self.handle, name.as_ptr(), format, (&raw mut value).cast())
        };
        (status >= 0).then_some(value)
    }

    fn flag(&self, name: &CStr) -> Option<bool> {
        self.get::<c_int>(name, FORMAT_FLAG).map(|flag| flag != 0)
    }

    /// The video's size as shown, once decoded, and the quarter turns
    /// clockwise that show it upright.
    fn display_shape(&self) -> Option<((f32, f32), u32)> {
        let int = |name| self.get::<i64>(name, FORMAT_INT64);
        let width = int(c"video-out-params/dw").filter(|side| *side > 0)? as f32;
        let height = int(c"video-out-params/dh").filter(|side| *side > 0)? as f32;
        let quarters = (int(c"video-out-params/rotate").unwrap_or(0) / 90).rem_euclid(4) as u32;
        let size = if quarters % 2 == 1 {
            (height, width)
        } else {
            (width, height)
        };
        Some((size, quarters))
    }

    fn double(&self, name: &CStr) -> Option<f64> {
        self.get::<f64>(name, FORMAT_DOUBLE)
            .filter(|value| value.is_finite())
    }
}

impl Drop for Mpv {
    fn drop(&mut self) {
        // SAFETY: its render context is already freed.
        unsafe { (self.api.terminate_destroy)(self.handle) };
    }
}

/// mpv's software renderer, used only on the render thread once made.
struct RenderContext {
    api: &'static Api,
    context: *mut c_void,
    /// Kept alive for the update callback, which points at it.
    _frames: Arc<Frames>,
}

// SAFETY: made on one thread and then used only on the render thread.
unsafe impl Send for RenderContext {}

impl RenderContext {
    fn new(mpv: &Mpv, frames: &Arc<Frames>) -> Option<Self> {
        let mut params = [
            RenderParam {
                kind: PARAM_API_TYPE,
                data: c"sw".as_ptr().cast_mut().cast(),
            },
            RenderParam {
                kind: PARAM_INVALID,
                data: std::ptr::null_mut(),
            },
        ];
        let mut context = std::ptr::null_mut();
        // SAFETY: a live, initialized handle and a terminated parameter list.
        let status = unsafe {
            (mpv.api.render_context_create)(&raw mut context, mpv.handle, params.as_mut_ptr())
        };
        if status < 0 {
            return None;
        }
        // SAFETY: `frames` outlives the context, which this struct frees first.
        unsafe {
            (mpv.api.render_context_set_update_callback)(
                context,
                on_update,
                Arc::as_ptr(frames).cast_mut().cast(),
            );
        }
        Some(Self {
            api: mpv.api,
            context,
            _frames: frames.clone(),
        })
    }

    fn update(&self) {
        // SAFETY: on the render thread. The flags don't matter: every render
        // draws the current frame.
        unsafe { (self.api.render_context_update)(self.context) };
    }

    /// The current frame at `target`, as GPUI's BGRA.
    fn render(&self, target: Target) -> Option<RenderImage> {
        let (width, height) = if target.quarters % 2 == 1 {
            (target.size.1, target.size.0)
        } else {
            target.size
        };
        if width <= 0 || height <= 0 {
            return None;
        }
        let mut stride = width as usize * 4;
        let mut pixels = vec![0u8; stride * height as usize];
        let mut size = [width, height];
        let mut params = [
            RenderParam {
                kind: PARAM_SW_SIZE,
                data: size.as_mut_ptr().cast(),
            },
            RenderParam {
                kind: PARAM_SW_FORMAT,
                data: c"bgr0".as_ptr().cast_mut().cast(),
            },
            RenderParam {
                kind: PARAM_SW_STRIDE,
                data: (&raw mut stride).cast(),
            },
            RenderParam {
                kind: PARAM_SW_POINTER,
                data: pixels.as_mut_ptr().cast(),
            },
            RenderParam {
                kind: PARAM_INVALID,
                data: std::ptr::null_mut(),
            },
        ];
        // SAFETY: on the render thread, into a buffer of `stride * height`
        // bytes that the allocator aligns past the 4 bytes a pixel needs.
        let status = unsafe { (self.api.render_context_render)(self.context, params.as_mut_ptr()) };
        if status < 0 {
            return None;
        }
        // The fourth byte is padding, not alpha.
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel[3] = u8::MAX;
        }
        let pixels = image::RgbaImage::from_raw(width as u32, height as u32, pixels)?;
        let pixels = match target.quarters {
            1 => image::imageops::rotate90(&pixels),
            2 => image::imageops::rotate180(&pixels),
            3 => image::imageops::rotate270(&pixels),
            _ => pixels,
        };
        Some(RenderImage::new(vec![image::Frame::new(pixels)]))
    }
}

impl Drop for RenderContext {
    fn drop(&mut self) {
        // SAFETY: on the render thread, before mpv itself goes.
        unsafe { (self.api.render_context_free)(self.context) };
    }
}

/// mpv has a frame or needs a redraw. It may call no mpv function, so it only
/// wakes the render thread.
unsafe extern "C" fn on_update(frames: *mut c_void) {
    // SAFETY: the `Frames` the render context keeps alive.
    let frames = unsafe { &*frames.cast::<Frames>() };
    frames.lock().due = true;
    frames.changed.notify_one();
}
