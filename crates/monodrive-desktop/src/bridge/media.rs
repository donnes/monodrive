//! Thin libmpv (Linux) and AVPlayer (macOS) player table for Blood's media lane.
//! Playback state, toggle/range logic, muting/silencing, clamping, and error
//! wording live in Blood; only the live FFI handles and 60 Hz frame pump live here.

use super::{Answer, Run, json, lock};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

/// Straight-alpha sRGB RGBA8 video frame delivered out-of-band (binary tag 2).
pub(crate) struct VideoFrame {
    pub(crate) window: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) rgba: Vec<u8>,
}

pub(crate) fn available() -> bool {
    platform::available()
}

#[derive(Default)]
pub(super) struct State {
    next: AtomicU64,
    players: Mutex<HashMap<u64, platform::Player>>,
}

#[derive(Deserialize)]
pub(super) enum Ask {
    Available,
    Open {
        window: u64,
        path: PathBuf,
        video: bool,
        max_w: u32,
        max_h: u32,
        options: Vec<(String, String)>,
    },
    Play {
        id: u64,
        end: Option<f64>,
    },
    Pause {
        id: u64,
    },
    Seek {
        id: u64,
        seconds: f64,
    },
    SetMuted {
        id: u64,
        muted: bool,
    },
    Resize {
        id: u64,
        max_w: u32,
        max_h: u32,
    },
    Status {
        id: u64,
    },
    Close {
        id: u64,
    },
}

#[derive(Serialize)]
struct PlayerStatus {
    playing: bool,
    position: f64,
    duration: Option<f64>,
    eof: bool,
    frame_ready: bool,
    width: u32,
    height: u32,
}

impl Ask {
    pub(super) fn answer(self, run: &Run) -> Answer {
        let state = &run.desk.media;
        match self {
            Self::Available => json(&platform::available()),
            Self::Open {
                window,
                path,
                video,
                max_w,
                max_h,
                options,
            } => {
                let opened = platform::Player::open(
                    &path,
                    video,
                    window,
                    (max_w, max_h),
                    &options,
                    &run.desk.replies,
                )?;
                let id = opened.map(|player| {
                    let id = state.next.fetch_add(1, Ordering::Relaxed) + 1;
                    lock(&state.players).insert(id, player);
                    id
                });
                json(&id)
            }
            Self::Play { id, end } => {
                if let Some(player) = lock(&state.players).get_mut(&id) {
                    player.play(end);
                }
                json(&())
            }
            Self::Pause { id } => {
                if let Some(player) = lock(&state.players).get_mut(&id) {
                    player.pause();
                }
                json(&())
            }
            Self::Seek { id, seconds } => {
                if let Some(player) = lock(&state.players).get_mut(&id) {
                    player.seek(seconds);
                }
                json(&())
            }
            Self::SetMuted { id, muted } => {
                if let Some(player) = lock(&state.players).get_mut(&id) {
                    player.set_muted(muted);
                }
                json(&())
            }
            Self::Resize { id, max_w, max_h } => {
                if let Some(player) = lock(&state.players).get_mut(&id) {
                    player.resize(max_w, max_h);
                }
                json(&())
            }
            Self::Status { id } => {
                let players = lock(&state.players);
                let status = players.get(&id).map(platform::Player::status);
                json(&status)
            }
            Self::Close { id } => {
                lock(&state.players).remove(&id);
                json(&())
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::{PlayerStatus, VideoFrame};
    use crate::service::{Event, Sender};
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::mem::ManuallyDrop;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Arc, Condvar, Mutex, OnceLock};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    const FRAME_PACE: Duration = Duration::from_millis(16);

    pub(super) fn available() -> bool {
        Api::get().is_some()
    }

    pub(super) struct Player {
        mpv: ManuallyDrop<Mpv>,
        video: Option<Video>,
    }

    struct Video {
        frames: Arc<Frames>,
        renderer: Option<JoinHandle<()>>,
    }

    impl Player {
        pub(super) fn open(
            path: &Path,
            video: bool,
            window: u64,
            max_box: (u32, u32),
            options: &[(String, String)],
            tx: &Sender,
        ) -> Result<Option<Self>, String> {
            let Some(mpv) = Mpv::new() else {
                return Ok(None);
            };
            let c_path = CString::new(path.as_os_str().as_encoded_bytes())
                .map_err(|_| "That path can't be played.".to_string())?;
            for (name, val) in options {
                if let (Ok(k), Ok(v)) = (CString::new(name.as_str()), CString::new(val.as_str())) {
                    mpv.option(&k, &v);
                }
            }
            if mpv.initialize().is_none() {
                return Err("Couldn't start media playback.".into());
            }
            let video_state = if video {
                Video::new(&mpv, window, max_box, tx.clone())
            } else {
                None
            };
            mpv.command(&[c"loadfile", &c_path]);
            Ok(Some(Self {
                mpv: ManuallyDrop::new(mpv),
                video: video_state,
            }))
        }

        pub(super) fn resize(&mut self, max_w: u32, max_h: u32) {
            if let Some(video) = &self.video {
                video.frames.set_box(max_w, max_h);
            }
        }

        pub(super) fn play(&mut self, end: Option<f64>) {
            let end_val = end.map_or_else(|| c"none".to_owned(), seconds);
            self.mpv.set_string(c"end", &end_val);
            self.mpv.set_flag(c"pause", false);
        }

        pub(super) fn pause(&mut self) {
            self.mpv.set_flag(c"pause", true);
        }

        pub(super) fn seek(&mut self, seconds_in: f64) {
            self.mpv
                .command(&[c"seek", &seconds(seconds_in), c"absolute+exact"]);
        }

        pub(super) fn set_muted(&mut self, muted: bool) {
            self.mpv.set_flag(c"mute", muted);
        }

        pub(super) fn status(&self) -> PlayerStatus {
            let (frame_ready, width, height) = match &self.video {
                Some(video) => (
                    video.frames.ready.load(Ordering::Acquire),
                    video.frames.last_w.load(Ordering::Acquire),
                    video.frames.last_h.load(Ordering::Acquire),
                ),
                None => (false, 0, 0),
            };
            PlayerStatus {
                playing: self.mpv.flag(c"pause") == Some(false),
                position: self.mpv.double(c"time-pos").unwrap_or(0.0),
                duration: self
                    .mpv
                    .double(c"duration")
                    .filter(|s| s.is_finite() && *s > 0.0),
                eof: self.mpv.flag(c"eof-reached") == Some(true),
                frame_ready,
                width,
                height,
            }
        }
    }

    impl Drop for Player {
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
        fn new(mpv: &Mpv, window: u64, max_box: (u32, u32), tx: Sender) -> Option<Self> {
            let frames = Arc::new(Frames::new(max_box));
            let context = RenderContext::new(mpv, &frames)?;
            let handle = mpv.handle as usize;
            let api = mpv.api;
            let renderer = {
                let frames = frames.clone();
                std::thread::Builder::new()
                    .name("mpv-render".into())
                    .spawn(move || frames.render(context, api, handle as *mut c_void, window, tx))
                    .ok()?
            };
            Some(Self {
                frames,
                renderer: Some(renderer),
            })
        }
    }

    struct Frames {
        state: Mutex<FrameState>,
        changed: Condvar,
        ready: AtomicBool,
        last_w: AtomicU32,
        last_h: AtomicU32,
    }

    struct FrameState {
        max_box: (u32, u32),
        due: bool,
        stopped: bool,
    }

    impl Frames {
        fn new(max_box: (u32, u32)) -> Self {
            Self {
                state: Mutex::new(FrameState {
                    max_box,
                    due: true,
                    stopped: false,
                }),
                changed: Condvar::new(),
                ready: AtomicBool::new(false),
                last_w: AtomicU32::new(0),
                last_h: AtomicU32::new(0),
            }
        }

        fn set_box(&self, w: u32, h: u32) {
            let mut state = self.lock();
            if state.max_box != (w, h) {
                state.max_box = (w, h);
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

        fn render(
            &self,
            context: RenderContext,
            api: &'static Api,
            mpv_handle: *mut c_void,
            window: u64,
            tx: Sender,
        ) {
            let mut last_sent = Instant::now() - FRAME_PACE;
            loop {
                let max_box = {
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
                    state.max_box
                };
                context.update();
                let Some((source, quarters)) = display_shape(api, mpv_handle) else {
                    continue;
                };
                let fit = (max_box.0 as f32 / source.0)
                    .min(max_box.1 as f32 / source.1)
                    .min(1.0);
                let target_w = ((source.0 * fit).round() as i32).max(2);
                let target_h = ((source.1 * fit).round() as i32).max(2);
                let playing = get_flag(api, mpv_handle, c"pause") == Some(false);
                if playing {
                    let elapsed = last_sent.elapsed();
                    if elapsed < FRAME_PACE {
                        let state = self.lock();
                        let (next, _) = self
                            .changed
                            .wait_timeout(state, FRAME_PACE - elapsed)
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if next.stopped {
                            return;
                        }
                    }
                }
                let Some((w, h, rgba)) = context.render((target_w, target_h), quarters) else {
                    continue;
                };
                last_sent = Instant::now();
                self.last_w.store(w, Ordering::Release);
                self.last_h.store(h, Ordering::Release);
                self.ready.store(true, Ordering::Release);
                tx.post(
                    0,
                    Event::VideoFrame(VideoFrame {
                        window,
                        width: w,
                        height: h,
                        rgba,
                    }),
                );
            }
        }
    }

    fn get_int(api: &'static Api, handle: *mut c_void, name: &CStr) -> Option<i64> {
        let mut value = 0i64;
        // SAFETY: libmpv client API is thread-safe and handle outlives the render thread.
        let status = unsafe {
            (api.get_property)(handle, name.as_ptr(), FORMAT_INT64, (&raw mut value).cast())
        };
        (status >= 0).then_some(value)
    }

    fn get_flag(api: &'static Api, handle: *mut c_void, name: &CStr) -> Option<bool> {
        let mut value = 0 as c_int;
        // SAFETY: libmpv client API is thread-safe and handle outlives the render thread.
        let status = unsafe {
            (api.get_property)(handle, name.as_ptr(), FORMAT_FLAG, (&raw mut value).cast())
        };
        (status >= 0).then_some(value != 0)
    }

    fn display_shape(api: &'static Api, handle: *mut c_void) -> Option<((f32, f32), u32)> {
        let width = get_int(api, handle, c"video-out-params/dw").filter(|s| *s > 0)? as f32;
        let height = get_int(api, handle, c"video-out-params/dh").filter(|s| *s > 0)? as f32;
        let quarters = (get_int(api, handle, c"video-out-params/rotate").unwrap_or(0) / 90)
            .rem_euclid(4) as u32;
        let size = if quarters % 2 == 1 {
            (height, width)
        } else {
            (width, height)
        };
        Some((size, quarters))
    }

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
            API.get_or_init(|| unsafe {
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
            })
            .as_ref()
        }
    }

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
            // SAFETY: plain constructor.
            let handle = unsafe { (api.create)() };
            (!handle.is_null()).then_some(Self { api, handle })
        }

        fn initialize(&self) -> Option<()> {
            // SAFETY: live handle, initialized once.
            (unsafe { (self.api.initialize)(self.handle) } >= 0).then_some(())
        }

        fn option(&self, name: &CStr, value: &CStr) {
            // SAFETY: live handle and NUL-terminated strings.
            unsafe { (self.api.set_option_string)(self.handle, name.as_ptr(), value.as_ptr()) };
        }

        fn command(&self, args: &[&CStr]) {
            let mut args: Vec<*const c_char> = args.iter().map(|arg| arg.as_ptr()).collect();
            args.push(std::ptr::null());
            // SAFETY: live handle and NULL-terminated array of strings.
            unsafe { (self.api.command)(self.handle, args.as_mut_ptr()) };
        }

        fn set_flag(&self, name: &CStr, value: bool) {
            let mut value = c_int::from(value);
            // SAFETY: live handle and c_int for FORMAT_FLAG.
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
            // SAFETY: live handle and char* for FORMAT_STRING.
            unsafe {
                (self.api.set_property)(
                    self.handle,
                    name.as_ptr(),
                    FORMAT_STRING,
                    (&raw mut value).cast(),
                )
            };
        }

        fn flag(&self, name: &CStr) -> Option<bool> {
            get_flag(self.api, self.handle, name)
        }

        fn double(&self, name: &CStr) -> Option<f64> {
            let mut value = 0.0f64;
            // SAFETY: live handle and f64 for FORMAT_DOUBLE.
            let status = unsafe {
                (self.api.get_property)(
                    self.handle,
                    name.as_ptr(),
                    FORMAT_DOUBLE,
                    (&raw mut value).cast(),
                )
            };
            (status >= 0 && value.is_finite()).then_some(value)
        }
    }

    impl Drop for Mpv {
        fn drop(&mut self) {
            // SAFETY: render context is already freed.
            unsafe { (self.api.terminate_destroy)(self.handle) };
        }
    }

    struct RenderContext {
        api: &'static Api,
        context: *mut c_void,
        _frames: Arc<Frames>,
    }

    // SAFETY: created on one thread and used only on the render thread.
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
            // SAFETY: live initialized mpv handle and terminated param list.
            let status = unsafe {
                (mpv.api.render_context_create)(&raw mut context, mpv.handle, params.as_mut_ptr())
            };
            if status < 0 {
                return None;
            }
            // SAFETY: `frames` is kept alive by `_frames`, dropped after `render_context_free`.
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
            // SAFETY: on render thread.
            unsafe { (self.api.render_context_update)(self.context) };
        }

        fn render(&self, target: (i32, i32), quarters: u32) -> Option<(u32, u32, Vec<u8>)> {
            let (width, height) = if quarters % 2 == 1 {
                (target.1, target.0)
            } else {
                target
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
                    data: c"rgb0".as_ptr().cast_mut().cast(),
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
            // SAFETY: on render thread with valid buffer of `stride * height` bytes.
            let status =
                unsafe { (self.api.render_context_render)(self.context, params.as_mut_ptr()) };
            if status < 0 {
                return None;
            }
            for pixel in pixels.as_chunks_mut::<4>().0 {
                pixel[3] = u8::MAX;
            }
            if quarters == 0 {
                return Some((width as u32, height as u32, pixels));
            }
            let img = image::RgbaImage::from_raw(width as u32, height as u32, pixels)?;
            let rotated = match quarters {
                1 => image::imageops::rotate90(&img),
                2 => image::imageops::rotate180(&img),
                3 => image::imageops::rotate270(&img),
                _ => img,
            };
            let (rw, rh) = rotated.dimensions();
            Some((rw, rh, rotated.into_raw()))
        }
    }

    impl Drop for RenderContext {
        fn drop(&mut self) {
            // SAFETY: on render thread before mpv is destroyed.
            unsafe { (self.api.render_context_free)(self.context) };
        }
    }

    unsafe extern "C" fn on_update(frames: *mut c_void) {
        // SAFETY: `frames` is kept alive by `RenderContext._frames`.
        let frames = unsafe { &*frames.cast::<Frames>() };
        frames.lock().due = true;
        frames.changed.notify_one();
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{PlayerStatus, VideoFrame};
    use crate::service::{Event, Sender};
    use dispatch2::{DispatchQueue, MainThreadBound, run_on_main};
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{AnyThread, MainThreadMarker};
    use objc2_av_foundation::{AVPlayer, AVPlayerItem, AVPlayerItemVideoOutput};
    use objc2_core_media::{CMTime, kCMTimeInvalid};
    use objc2_core_video::{
        CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight,
        CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
        CVPixelBufferUnlockBaseAddress, kCVPixelBufferPixelFormatTypeKey,
        kCVPixelFormatType_32BGRA,
    };
    use objc2_foundation::{NSDictionary, NSNumber, NSProcessInfo, NSString, NSURL};
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::thread::JoinHandle;
    use std::time::Duration;

    const FRAME_PACE: Duration = Duration::from_millis(16);

    pub(super) fn available() -> bool {
        true
    }

    pub(super) struct Player {
        player: Option<Arc<MainThreadBound<Retained<AVPlayer>>>>,
        video: Option<VideoPump>,
    }

    struct VideoPump {
        state: Arc<PumpState>,
        thread: Option<JoinHandle<()>>,
    }

    struct PumpState {
        wake: Mutex<PumpFlags>,
        cond: Condvar,
        ready: AtomicBool,
        width: AtomicU32,
        height: AtomicU32,
    }

    struct PumpFlags {
        playing: bool,
        one_shot: bool,
        stopped: bool,
    }

    impl Player {
        pub(super) fn open(
            path: &Path,
            video: bool,
            window: u64,
            _max_box: (u32, u32),
            _options: &[(String, String)],
            tx: &Sender,
        ) -> Result<Option<Self>, String> {
            let path = path.to_string_lossy().into_owned();
            let (player, output) = run_on_main(move |mtm| {
                let url = NSURL::fileURLWithPath(&NSString::from_str(&path));
                // SAFETY: a local file's URL, on the main thread.
                let item = unsafe { AVPlayerItem::playerItemWithURL(&url, mtm) };
                let output = video.then(|| {
                    // SAFETY: CoreVideo's own key, a CFString, and a number it takes.
                    let attrs = unsafe {
                        let key: &NSString =
                            &*(kCVPixelBufferPixelFormatTypeKey as *const _ as *const NSString);
                        let val = NSNumber::numberWithUnsignedInt(kCVPixelFormatType_32BGRA);
                        NSDictionary::<NSString, AnyObject>::from_slices(&[key], &[val.as_ref()])
                    };
                    // SAFETY: attributes as above, and an item nothing plays yet.
                    unsafe {
                        let out = AVPlayerItemVideoOutput::initWithPixelBufferAttributes(
                            AVPlayerItemVideoOutput::alloc(),
                            Some(&attrs),
                        );
                        item.addOutput(&out);
                        Output(out)
                    }
                });
                // SAFETY: the item was made here, for this player alone.
                let player = unsafe { AVPlayer::playerWithPlayerItem(Some(&item), mtm) };
                (Arc::new(MainThreadBound::new(player, mtm)), output)
            });
            let pump = output.map(|out| {
                let state = Arc::new(PumpState {
                    wake: Mutex::new(PumpFlags {
                        playing: false,
                        one_shot: true,
                        stopped: false,
                    }),
                    cond: Condvar::new(),
                    ready: AtomicBool::new(false),
                    width: AtomicU32::new(0),
                    height: AtomicU32::new(0),
                });
                let pump_state = state.clone();
                let pump_tx = tx.clone();
                let thread = std::thread::Builder::new()
                    .name("avplayer-frames".into())
                    .spawn(move || pump_loop(out, pump_state, window, pump_tx))
                    .ok();
                VideoPump { state, thread }
            });
            Ok(Some(Self {
                player: Some(player),
                video: pump,
            }))
        }

        pub(super) fn resize(&mut self, _max_w: u32, _max_h: u32) {}

        fn on_main<R: Send + Default>(&self, ask: impl FnOnce(&AVPlayer) -> R + Send) -> R {
            self.player
                .as_ref()
                .map(|player| player.get_on_main(|player| ask(player)))
                .unwrap_or_default()
        }

        fn playing(&self) -> bool {
            // SAFETY: on the main thread, as for each call below.
            self.on_main(|player| unsafe { player.rate() } > 0.0)
        }

        pub(super) fn play(&mut self, end: Option<f64>) {
            self.on_main(|player| unsafe {
                if let Some(item) = player.currentItem() {
                    item.setForwardPlaybackEndTime(
                        end.map_or(kCMTimeInvalid, |to| CMTime::with_seconds(to, 600)),
                    );
                }
                player.play();
            });
            self.notify_pump(true, true);
        }

        pub(super) fn pause(&mut self) {
            self.on_main(|player| unsafe { player.pause() });
            self.notify_pump(false, false);
        }

        pub(super) fn seek(&mut self, seconds_in: f64) {
            self.on_main(|player| unsafe {
                let exact = CMTime::with_seconds(0.0, 600);
                player.seekToTime_toleranceBefore_toleranceAfter(
                    CMTime::with_seconds(seconds_in, 600),
                    exact,
                    exact,
                );
            });
            self.notify_pump(self.playing(), true);
        }

        pub(super) fn set_muted(&mut self, muted: bool) {
            self.on_main(|player| unsafe { player.setMuted(muted) });
        }

        fn notify_pump(&self, playing: bool, one_shot: bool) {
            if let Some(video) = &self.video {
                let mut flags = video.state.wake.lock().unwrap_or_else(|e| e.into_inner());
                flags.playing = playing;
                if one_shot {
                    flags.one_shot = true;
                }
                video.state.cond.notify_one();
            }
        }

        pub(super) fn status(&self) -> PlayerStatus {
            let (frame_ready, width, height) = match &self.video {
                Some(video) => (
                    video.state.ready.load(Ordering::Acquire),
                    video.state.width.load(Ordering::Acquire),
                    video.state.height.load(Ordering::Acquire),
                ),
                None => (false, 0, 0),
            };
            let (playing, position, duration) = self.on_main(|player| unsafe {
                let playing = player.rate() > 0.0;
                let pos = player.currentTime().seconds();
                let dur = player
                    .currentItem()
                    .map(|item| item.duration().seconds())
                    .filter(|s| s.is_finite() && *s > 0.0);
                (playing, if pos.is_finite() { pos } else { 0.0 }, dur)
            });
            PlayerStatus {
                playing,
                position,
                duration,
                eof: false,
                frame_ready,
                width,
                height,
            }
        }
    }

    impl Drop for Player {
        fn drop(&mut self) {
            if let Some(player) = self.player.take() {
                DispatchQueue::main().exec_async(move || {
                    if let Some(mtm) = MainThreadMarker::new() {
                        // SAFETY: on the main thread.
                        unsafe { player.get(mtm).pause() };
                    }
                });
            }
            if let Some(video) = &mut self.video {
                {
                    let mut flags = video.state.wake.lock().unwrap_or_else(|e| e.into_inner());
                    flags.stopped = true;
                    video.state.cond.notify_one();
                }
                if let Some(handle) = video.thread.take() {
                    let _ = handle.join();
                }
            }
        }
    }

    struct Output(Retained<AVPlayerItemVideoOutput>);
    // SAFETY: only the pump's thread uses it once it's made.
    unsafe impl Send for Output {}

    const STILL: u32 = 60;

    fn pump_loop(output: Output, state: Arc<PumpState>, window: u64, tx: Sender) {
        let Output(output) = output;
        let mut still = 0;
        loop {
            let playing = {
                let mut flags = state.wake.lock().unwrap_or_else(|e| e.into_inner());
                while !flags.playing && !flags.one_shot && !flags.stopped {
                    flags = state.cond.wait(flags).unwrap_or_else(|e| e.into_inner());
                }
                if flags.stopped {
                    return;
                }
                flags.one_shot = false;
                flags.playing
            };
            still += 1;
            // SAFETY: this thread alone reads the output, and holds each buffer's
            // lock while it copies from it.
            unsafe {
                let now = output.itemTimeForHostTime(NSProcessInfo::processInfo().systemUptime());
                if output.hasNewPixelBufferForItemTime(now)
                    && let Some(buf) = output
                        .copyPixelBufferForItemTime_itemTimeForDisplay(now, std::ptr::null_mut())
                {
                    still = 0;
                    CVPixelBufferLockBaseAddress(&buf, CVPixelBufferLockFlags::ReadOnly);
                    let w = CVPixelBufferGetWidth(&buf);
                    let h = CVPixelBufferGetHeight(&buf);
                    let stride = CVPixelBufferGetBytesPerRow(&buf);
                    let base = CVPixelBufferGetBaseAddress(&buf).cast::<u8>();
                    if !base.is_null() && w > 0 && h > 0 && w <= 4096 && h <= 4096 {
                        let mut rgba = Vec::with_capacity(w * h * 4);
                        for row in 0..h {
                            let src = std::slice::from_raw_parts(base.add(row * stride), w * 4);
                            for px in src.as_chunks::<4>().0 {
                                rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
                            }
                        }
                        state.width.store(w as u32, Ordering::Release);
                        state.height.store(h as u32, Ordering::Release);
                        state.ready.store(true, Ordering::Release);
                        tx.post(
                            0,
                            Event::VideoFrame(VideoFrame {
                                window,
                                width: w as u32,
                                height: h as u32,
                                rgba,
                            }),
                        );
                    }
                    CVPixelBufferUnlockBaseAddress(&buf, CVPixelBufferLockFlags::ReadOnly);
                }
            }
            if playing && still > STILL {
                still = 0;
                let mut flags = state.wake.lock().unwrap_or_else(|e| e.into_inner());
                flags.playing = false;
            }
            if playing {
                let flags = state.wake.lock().unwrap_or_else(|e| e.into_inner());
                let (flags, _) = state
                    .cond
                    .wait_timeout(flags, FRAME_PACE)
                    .unwrap_or_else(|e| e.into_inner());
                if flags.stopped {
                    return;
                }
            }
        }
    }
}
