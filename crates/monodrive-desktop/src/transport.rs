use crate::bridge::{self, Desk};
use crate::onboarding::IndexGate;
use crate::service::{Event, Request, Sender, Task, draw};
use serde::Serialize;
use std::{
    cell::RefCell,
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
};

#[derive(Serialize)]
struct Reply {
    id: u64,
    event: Event,
}

fn encode(id: u64, event: Event) -> Vec<u8> {
    // Pixel frames use tag 0 (picture) or tag 2 (video frame), little-endian ID/window, width, height and RGBA8.
    if let Event::Picture(bitmap) = event {
        let (w, h, rgba) = bitmap
            .map(|p| (p.width, p.height, p.rgba))
            .unwrap_or_default();
        let mut frame = Vec::with_capacity(17 + rgba.len());
        frame.push(0);
        frame.extend_from_slice(&id.to_le_bytes());
        frame.extend_from_slice(&w.to_le_bytes());
        frame.extend_from_slice(&h.to_le_bytes());
        frame.extend_from_slice(&rgba);
        frame
    } else if let Event::VideoFrame(vf) = event {
        let mut frame = Vec::with_capacity(17 + vf.rgba.len());
        frame.push(2);
        frame.extend_from_slice(&vf.window.to_le_bytes());
        frame.extend_from_slice(&vf.width.to_le_bytes());
        frame.extend_from_slice(&vf.height.to_le_bytes());
        frame.extend_from_slice(&vf.rgba);
        frame
    } else {
        serde_json::to_vec(&Reply { id, event }).unwrap_or_else(|_| {
            format!(
                r#"{{"id":{id},"event":{{"Failed":{{"error":"Couldn’t encode the reply."}}}}}}"#
            )
            .into_bytes()
        })
    }
}

struct Queue {
    submit: mpsc::Sender<Request>,
}

impl Queue {
    fn open(name: &str, replies: Sender) -> io::Result<Self> {
        let (submit, requests) = mpsc::channel::<Request>();
        thread::Builder::new().name(name.into()).spawn(move || {
            for request in requests {
                let event = catch_unwind(AssertUnwindSafe(|| draw(request.task)))
                    .unwrap_or_else(|_| Err("The desktop service failed.".into()))
                    .unwrap_or_else(|error| Event::Failed { error });
                replies.post(request.id, event);
            }
        })?;
        Ok(Self { submit })
    }
}

struct Desktop {
    pictures: Queue,
    #[cfg(target_os = "macos")]
    icons: Queue,
    replies: mpsc::Receiver<Vec<u8>>,
    pending: Option<Vec<u8>>,
    window: Arc<AtomicU64>,
    core: Arc<Desk>,
    desk: u64,
}

impl Desktop {
    fn open() -> io::Result<Self> {
        let window = Arc::new(AtomicU64::new(0));
        let (tx, replies) = mpsc::channel();
        let wake = window.clone();
        let sender = Sender::new(move |id, event| {
            if tx.send(encode(id, event)).is_err() {
                return;
            }
            crate::platform::wake(wake.load(Ordering::Acquire));
        });
        crate::drag::listen(Some(sender.clone()));
        let core = Arc::new(Desk::new(
            sender.clone(),
            IndexGate::system(),
            Arc::default(),
            window.clone(),
        ));
        Ok(Self {
            #[cfg(target_os = "macos")]
            icons: Queue::open("icons", sender.clone())?,
            pictures: Queue::open("pictures", sender)?,
            replies,
            pending: None,
            window,
            desk: bridge::open(Arc::clone(&core)),
            core,
        })
    }

    fn send(&mut self, request: Request) -> bool {
        if let Task::Dismiss { token } = &request.task {
            self.core.cancel(*token);
            self.core.dismiss(*token);
            self.core.post_done(request.id);
            return true;
        }
        let queue = match &request.task {
            #[cfg(target_os = "macos")]
            Task::Icon { .. } => &self.icons,
            _ => &self.pictures,
        };
        queue.submit.send(request).is_ok()
    }

    fn receive(&mut self, out: &mut [u8], wait: bool, window: u64) -> usize {
        if self.pending.is_none() {
            self.pending = if wait {
                self.replies.recv().ok()
            } else {
                self.window.store(window, Ordering::Release);
                self.replies.try_recv().ok()
            };
        }
        let Some(bytes) = self.pending.as_ref() else {
            return 0;
        };
        let size = bytes.len();
        if size <= out.len() {
            out[..size].copy_from_slice(bytes);
            self.pending = None;
        }
        size
    }

    fn close(self) {
        bridge::close(self.desk);
        crate::drag::listen(None);
        self.window.store(0, Ordering::Release);
    }
}

thread_local! {
    static DESKTOP: RefCell<Option<Desktop>> = const { RefCell::new(None) };
}

#[unsafe(no_mangle)]
extern "C" fn monodrive_attach() -> u64 {
    let Ok(desktop) = Desktop::open() else {
        return 0;
    };
    let desk = desktop.desk;
    DESKTOP.set(Some(desktop));
    desk
}

#[unsafe(no_mangle)]
extern "C" fn monodrive_detach() {
    if let Some(desktop) = DESKTOP.take() {
        desktop.close();
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn monodrive_send(bytes: *const u8, len: usize) -> u8 {
    if bytes.is_null() {
        return 0;
    }
    // Blood lends an immutable [u8] for this call only. Deserialization owns the request.
    let input = unsafe { std::slice::from_raw_parts(bytes, len) };
    let request = match serde_json::from_slice(input) {
        Ok(request) => request,
        Err(error) => {
            eprintln!("monodrive: invalid request: {error}");
            return 0;
        }
    };
    u8::from(DESKTOP.with_borrow_mut(|d| d.as_mut().is_some_and(|desktop| desktop.send(request))))
}

#[unsafe(no_mangle)]
unsafe extern "C" fn monodrive_receive(bytes: *mut u8, len: usize, wait: u8, window: u64) -> usize {
    if bytes.is_null() {
        return 0;
    }
    // Blood lends an exclusive, initialized [u8]. A larger return value requests a retry.
    let out = unsafe { std::slice::from_raw_parts_mut(bytes, len) };
    DESKTOP.with_borrow_mut(|d| {
        d.as_mut()
            .map_or(0, |desktop| desktop.receive(out, wait != 0, window))
    })
}
