//! Thin D-Bus server for the `org.freedesktop.impl.portal.FileChooser`
//! backend. All `portals.conf` editing, version probing, filter/path decoding
//! and answer validation live in Blood (`app/core_linux_portal.blood`).

use crate::service::{Event, Sender};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{
    Arc, LazyLock, Mutex, PoisonError,
    atomic::{AtomicU64, Ordering},
};
use std::task::{Context, Wake, Waker};
use std::thread;
use std::time::{Duration, Instant};
use zbus::object_server::ResponseDispatchNotifier;
use zbus::zvariant::{DeserializeDict, OwnedObjectPath, SerializeDict, Type};

/// The bus name the portal reaches the backend by, which Monodrive's
/// `.portal` file gives.
pub const NAME: &str = "org.freedesktop.impl.portal.desktop.monodrive";
/// Where every portal backend serves its interfaces.
pub const PATH: &str = "/org/freedesktop/portal/desktop";

/// Upper bound on concurrent unanswered portal dialogs.
const MAX_PENDING: usize = 32;

/// A portal filter as it travels over D-Bus: its name and `(kind, pattern)` rules.
pub(crate) type WireFilter = (String, Vec<(u32, String)>);
type Choice = (String, String, Vec<(String, String)>, String);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct RawFilter {
    pub(crate) name: String,
    pub(crate) rules: Vec<(u32, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct RawChoice {
    id: String,
    label: String,
    options: Vec<(String, String)>,
    default_id: String,
}

/// Raw D-Bus `FileChooser` ask delivered directly to Blood for decoding.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct RawPortalAsk {
    pub(crate) id: u64,
    pub(crate) kind: &'static str,
    pub(crate) title: String,
    pub(crate) parent_window: String,
    pub(crate) accept_label: Option<String>,
    pub(crate) multiple: bool,
    pub(crate) directory: bool,
    pub(crate) filters: Vec<RawFilter>,
    pub(crate) current_filter: Option<RawFilter>,
    pub(crate) choices: Vec<RawChoice>,
    pub(crate) current_folder: Option<Vec<u8>>,
    pub(crate) current_name: Option<String>,
    pub(crate) current_file: Option<Vec<u8>>,
    pub(crate) files: Vec<Vec<u8>>,
}

#[derive(Default, DeserializeDict, Type)]
#[zvariant(signature = "a{sv}", crate = "zbus::zvariant")]
struct Options {
    accept_label: Option<String>,
    multiple: Option<bool>,
    directory: Option<bool>,
    filters: Option<Vec<WireFilter>>,
    current_filter: Option<WireFilter>,
    choices: Option<Vec<Choice>>,
    current_folder: Option<Vec<u8>>,
    current_name: Option<String>,
    current_file: Option<Vec<u8>>,
    files: Option<Vec<Vec<u8>>>,
}

#[derive(Default, SerializeDict, Type)]
#[zvariant(signature = "a{sv}", crate = "zbus::zvariant")]
struct Results {
    uris: Option<Vec<String>>,
    choices: Option<Vec<(String, String)>>,
    current_filter: Option<WireFilter>,
}

struct Pending {
    answer: async_channel::Sender<(u32, Results)>,
    done: async_channel::Receiver<()>,
}

#[derive(Default)]
struct Table {
    sender: Option<Sender>,
    pending: HashMap<u64, Pending>,
    in_flight: Vec<async_channel::Receiver<()>>,
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static TABLE: LazyLock<Mutex<Table>> = LazyLock::new(Mutex::default);

fn lock() -> std::sync::MutexGuard<'static, Table> {
    TABLE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Connects the D-Bus portal backend to the desktop event sender.
pub(crate) fn listen(tx: Sender) {
    lock().sender = Some(tx);
}

/// Delivers Blood's validated answer to a pending D-Bus portal request.
pub(crate) fn reply(
    id: u64,
    code: u32,
    uris: Vec<String>,
    choices: Vec<(String, String)>,
    current_filter: Option<RawFilter>,
) {
    let results = if code == 0 {
        Results {
            uris: Some(uris),
            choices: Some(choices),
            current_filter: current_filter.map(|f| (f.name, f.rules)),
        }
    } else {
        Results::default()
    };
    let mut table = lock();
    if let Some(pending) = table.pending.remove(&id) {
        let _ = pending.answer.try_send((code, results));
        table.in_flight.retain(|d| !d.is_closed());
        table.in_flight.push(pending.done);
    }
}

/// Cancels any unanswered portal dialogs and waits up to `timeout` for replies
/// already handed to zbus to finish dispatching.
pub(crate) fn shutdown(timeout: Duration) {
    let dones = {
        let mut table = lock();
        table.sender = None;
        let pending = std::mem::take(&mut table.pending);
        for (_, pending) in pending {
            let _ = pending.answer.try_send((1, Results::default()));
            table.in_flight.push(pending.done);
        }
        table.in_flight.retain(|d| !d.is_closed());
        std::mem::take(&mut table.in_flight)
    };
    if dones.is_empty() {
        return;
    }
    struct ThreadWaker(thread::Thread);
    impl Wake for ThreadWaker {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(ThreadWaker(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut futs: Vec<Pin<Box<dyn Future<Output = ()>>>> = dones
        .into_iter()
        .map(|done| {
            Box::pin(async move {
                let _ = done.recv().await;
            }) as Pin<Box<dyn Future<Output = ()>>>
        })
        .collect();
    let deadline = Instant::now() + timeout;
    loop {
        let mut i = 0;
        while i < futs.len() {
            if futs[i].as_mut().poll(&mut cx).is_ready() {
                drop(futs.swap_remove(i));
            } else {
                i += 1;
            }
        }
        if futs.is_empty() {
            return;
        }
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            return;
        };
        if left.is_zero() {
            return;
        }
        thread::park_timeout(left);
    }
}

/// The portal's FileChooser D-Bus interface.
pub struct Portal;

#[zbus::interface(name = "org.freedesktop.impl.portal.FileChooser")]
impl Portal {
    async fn open_file(
        &self,
        handle: OwnedObjectPath,
        _app_id: &str,
        parent_window: &str,
        title: String,
        options: Options,
        #[zbus(connection)] bus: &zbus::Connection,
    ) -> ResponseDispatchNotifier<(u32, Results)> {
        dispatch("open", handle, title, parent_window, options, bus).await
    }

    async fn save_file(
        &self,
        handle: OwnedObjectPath,
        _app_id: &str,
        parent_window: &str,
        title: String,
        options: Options,
        #[zbus(connection)] bus: &zbus::Connection,
    ) -> ResponseDispatchNotifier<(u32, Results)> {
        dispatch("save", handle, title, parent_window, options, bus).await
    }

    async fn save_files(
        &self,
        handle: OwnedObjectPath,
        _app_id: &str,
        parent_window: &str,
        title: String,
        options: Options,
        #[zbus(connection)] bus: &zbus::Connection,
    ) -> ResponseDispatchNotifier<(u32, Results)> {
        dispatch("save_files", handle, title, parent_window, options, bus).await
    }
}

struct Request {
    id: u64,
    answer: async_channel::Sender<(u32, Results)>,
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Request")]
impl Request {
    fn close(&self) {
        let sender = {
            let mut table = lock();
            if table.pending.remove(&self.id).is_some() {
                table.sender.clone()
            } else {
                None
            }
        };
        let _ = self.answer.try_send((2, Results::default()));
        if let Some(tx) = sender {
            tx.post(0, Event::PickerClosed { picker: self.id });
        }
    }
}

fn ended() -> ResponseDispatchNotifier<(u32, Results)> {
    ResponseDispatchNotifier::new((2, Results::default())).0
}

async fn dispatch(
    kind: &'static str,
    handle: OwnedObjectPath,
    title: String,
    parent_window: &str,
    options: Options,
    bus: &zbus::Connection,
) -> ResponseDispatchNotifier<(u32, Results)> {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let (answer_tx, answer_rx) = async_channel::bounded(1);
    let (alive, done) = async_channel::bounded(1);
    let server = bus.object_server();
    let request = Request {
        id,
        answer: answer_tx.clone(),
    };
    if !server.at(&handle, request).await.unwrap_or(false) {
        return ended();
    }
    let sender = {
        let mut table = lock();
        if table.pending.len() >= MAX_PENDING {
            None
        } else if let Some(tx) = table.sender.clone() {
            table.pending.insert(
                id,
                Pending {
                    answer: answer_tx,
                    done,
                },
            );
            Some(tx)
        } else {
            None
        }
    };
    let Some(tx) = sender else {
        let _ = server.remove::<Request, _>(&handle).await;
        return ended();
    };
    let raw = RawPortalAsk {
        id,
        kind,
        title,
        parent_window: parent_window.to_owned(),
        accept_label: options.accept_label,
        multiple: options.multiple.unwrap_or(false),
        directory: options.directory.unwrap_or(false),
        filters: options
            .filters
            .unwrap_or_default()
            .into_iter()
            .map(|(name, rules)| RawFilter { name, rules })
            .collect(),
        current_filter: options
            .current_filter
            .map(|(name, rules)| RawFilter { name, rules }),
        choices: options
            .choices
            .unwrap_or_default()
            .into_iter()
            .map(|(id, label, options, default_id)| RawChoice {
                id,
                label,
                options,
                default_id,
            })
            .collect(),
        current_folder: options.current_folder,
        current_name: options.current_name,
        current_file: options.current_file,
        files: options.files.unwrap_or_default(),
    };
    tx.post(0, Event::PortalAsk { raw: Box::new(raw) });
    let result = answer_rx.recv().await.unwrap_or((1, Results::default()));
    let _ = server.remove::<Request, _>(&handle).await;
    let (reply, sent) = ResponseDispatchNotifier::new(result);
    bus.executor()
        .spawn(
            async move {
                sent.await;
                drop(alive);
            },
            "chooser reply",
        )
        .detach();
    reply
}
