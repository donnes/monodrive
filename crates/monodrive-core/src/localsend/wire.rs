//! Minimal Rust transport wrappers around the `localsend` crate for the Blood
//! desktop and MCP server: certificate generation, filename sanitization,
//! interface listing, HTTP client/server, discovery and multicast, each driven
//! by small asks from Blood. All policy, wording, naming, sessions, merging and
//! state machines live in Blood.

use super::runtime;
use futures_util::StreamExt;
use localsend::discovery::{
    self, DeviceIdentity, DiscoveredDevice, DiscoveryConfig, DiscoveryEvent,
};
use localsend::http::client::{ClientError, LsHttpClientV2};
use localsend::http::dto_v2::{PrepareUploadRequestDtoV2, RegisterDtoV2};
use localsend::http::server::common::save::FileUploadTarget;
use localsend::http::server::v2::{PrepareUploadDecisionV2, ServerEventV2, SessionEndReasonV2};
use localsend::http::server::web::WebConfig;
use localsend::http::server::{ServerConfigV2, ServerHandle, TlsConfig, start_with_port};
use localsend::http::state::ClientInfo;
use localsend::model::discovery::{DeviceType, PROTOCOL_VERSION_V2, ProtocolType};
use localsend::model::transfer::{FileContent, FileDto, FileMetadata};
use localsend::multicast::{self, MulticastConfig, MulticastDevice, MulticastEvent};
use localsend::util::error::ErrorChain;
use localsend::util::filename::{Rules, sanitize};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::Duration;
use tokio::sync::{mpsc as tokio_mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// How many hosts a subnet probe asks at once, matching LocalSend's own scan.
const PROBE_AT_ONCE: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireKind {
    Phone,
    Computer,
    Browser,
    Headless,
    Server,
}

impl WireKind {
    fn of(kind: Option<&DeviceType>) -> Self {
        match kind {
            Some(DeviceType::Mobile) => Self::Phone,
            Some(DeviceType::Web) => Self::Browser,
            Some(DeviceType::Headless) => Self::Headless,
            Some(DeviceType::Server) => Self::Server,
            Some(DeviceType::Desktop) | None => Self::Computer,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Cert {
    pub cert_pem: String,
    pub key_pem: String,
    pub fingerprint: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct WireSelf {
    pub cert_pem: String,
    pub key_pem: String,
    pub alias: String,
    pub model: String,
    pub fingerprint: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct WirePeer {
    pub cert_pem: String,
    pub key_pem: String,
    pub pinned: Option<String>,
    pub https: bool,
    pub host: String,
    pub port: u16,
}

impl WirePeer {
    fn client(&self, timeout_ms: Option<u64>) -> Result<LsHttpClientV2, String> {
        make_client(
            &self.cert_pem,
            &self.key_pem,
            self.pinned.as_deref(),
            timeout_ms,
        )
    }

    fn protocol(&self) -> ProtocolType {
        protocol_of(self.https)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PeerInfo {
    pub alias: String,
    pub fingerprint: String,
    pub kind: WireKind,
    pub model: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RegisterInfo {
    pub alias: String,
    pub fingerprint: String,
    pub kind: WireKind,
    pub model: Option<String>,
    pub port: u16,
    pub https: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WireFileMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accessed: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WireFileDto {
    pub id: String,
    pub file_name: String,
    pub size: u64,
    pub file_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<WireFileMeta>,
}

impl From<FileDto> for WireFileDto {
    fn from(dto: FileDto) -> Self {
        Self {
            id: dto.id,
            file_name: dto.file_name,
            size: dto.size,
            file_type: dto.file_type,
            sha256: dto.sha256,
            preview: dto.preview,
            metadata: dto.metadata.map(|m| WireFileMeta {
                modified: m.modified,
                accessed: m.accessed,
            }),
        }
    }
}

impl From<WireFileDto> for FileDto {
    fn from(dto: WireFileDto) -> Self {
        Self {
            id: dto.id,
            file_name: dto.file_name,
            size: dto.size,
            file_type: dto.file_type,
            sha256: dto.sha256,
            preview: dto.preview,
            metadata: dto.metadata.map(|m| FileMetadata {
                modified: m.modified,
                accessed: m.accessed,
            }),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct FsEntry {
    pub name: String,
    pub path: String,
    pub is_file: bool,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<String>,
    pub accessed: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub enum StatEntry {
    Ok { entry: FsEntry },
    Missing,
    Err { message: String },
}

#[derive(Clone, Debug, Serialize)]
pub enum StartOutcome {
    Started { port: u16 },
    Elsewhere,
    Failed { error: String },
}

#[derive(Clone, Debug, Serialize)]
pub enum ClientErr {
    Cancelled,
    Timeout,
    Status { code: u16, message: Option<String> },
    Unreachable { message: String },
    Failed { message: String },
}

impl ClientErr {
    fn from_client(e: ClientError) -> Self {
        match e {
            ClientError::Cancelled => Self::Cancelled,
            ClientError::StatusCode(status) => Self::Status {
                code: status.status,
                message: status.message,
            },
            e if e.is_unreachable() => Self::Unreachable {
                message: ErrorChain(&e).to_string(),
            },
            e => Self::Failed {
                message: ErrorChain(&e).to_string(),
            },
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub enum PrepareOutcome {
    Ok {
        status: u16,
        session_id: Option<String>,
        files: Vec<(String, String)>,
    },
    Err {
        error: ClientErr,
    },
}

#[derive(Clone, Debug, Serialize)]
pub enum RawEvent {
    Woken,
    ServerStopped {
        server_id: u64,
    },
    ServerRegister {
        server_id: u64,
        host: String,
        info: RegisterInfo,
    },
    ServerDiscovered {
        server_id: u64,
        host: String,
        info: RegisterInfo,
    },
    ServerPrepareUpload {
        server_id: u64,
        decision_id: u64,
        session_id: String,
        host: String,
        info: RegisterInfo,
        cert_fingerprint: Option<String>,
        files: Vec<WireFileDto>,
    },
    ServerFileUpload {
        server_id: u64,
        upload_id: u64,
        session_id: String,
        file_id: String,
    },
    ServerUploadProgress {
        server_id: u64,
        session_id: String,
        file_id: String,
        bytes: u64,
    },
    ServerUploadResult {
        server_id: u64,
        upload_id: u64,
        session_id: String,
        file_id: String,
        error: Option<String>,
    },
    ServerSessionEnd {
        server_id: u64,
        session_id: String,
        cancelled: bool,
    },
    ServerPrepareAborted {
        server_id: u64,
        session_id: String,
    },
    ServerListenerFailed {
        server_id: u64,
        error: String,
    },
    MulticastDiscovered {
        listener_id: u64,
        host: String,
        info: RegisterInfo,
    },
    ProbeHit {
        scan_id: u64,
        host: String,
        port: u16,
        info: PeerInfo,
    },
    ProbeDone {
        scan_id: u64,
    },
    Checked {
        check_id: u64,
        info: Option<PeerInfo>,
    },
    Prepared {
        op_id: u64,
        outcome: PrepareOutcome,
    },
    SendProgress {
        op_id: u64,
        bytes: u64,
    },
    Uploaded {
        op_id: u64,
        error: Option<ClientErr>,
    },
}

pub fn generate_cert() -> Result<Cert, String> {
    let made = localsend::crypto::cert::generate_self_signed()
        .map_err(|e| format!("Couldn't make LocalSend's certificate: {e:#}"))?;
    Ok(Cert {
        cert_pem: made.certificate_pem,
        key_pem: made.private_key_pem,
        fingerprint: made.fingerprint,
    })
}

pub fn sanitize_names(names: &[String]) -> Vec<String> {
    names.iter().map(|n| sanitize(n, Rules::Hfs)).collect()
}

pub fn local_ipv4_interfaces() -> Vec<(String, String)> {
    let Ok(interfaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    interfaces
        .into_iter()
        .filter_map(|iface| match iface.ip() {
            IpAddr::V4(ip) => Some((iface.name, ip.to_string())),
            IpAddr::V6(_) => None,
        })
        .collect()
}

fn entry_from_meta(path: &Path, name: String, meta: &std::fs::Metadata) -> FsEntry {
    let times = if meta.is_file() {
        FileMetadata::from_fs_metadata(meta)
    } else {
        None
    };
    FsEntry {
        name,
        path: path.to_string_lossy().into_owned(),
        is_file: meta.is_file(),
        is_dir: meta.is_dir(),
        size: if meta.is_file() { meta.len() } else { 0 },
        modified: times.as_ref().and_then(|t| t.modified.clone()),
        accessed: times.and_then(|t| t.accessed),
    }
}

pub fn stat_paths(paths: &[PathBuf]) -> Vec<StatEntry> {
    paths
        .iter()
        .map(|path| match path.symlink_metadata() {
            Ok(meta) => {
                let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                    return StatEntry::Missing;
                };
                StatEntry::Ok {
                    entry: entry_from_meta(path, name, &meta),
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => StatEntry::Missing,
            Err(e) => StatEntry::Err {
                message: e.to_string(),
            },
        })
        .collect()
}

pub fn read_dir(path: &Path) -> Result<Vec<FsEntry>, String> {
    let mut out = Vec::new();
    let entries = std::fs::read_dir(path).map_err(|e| format!("{}: {e}", path.display()))?;
    for item in entries {
        let item = item.map_err(|e| format!("{}: {e}", path.display()))?;
        let child = item.path();
        let meta = child
            .symlink_metadata()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let name = item.file_name().to_string_lossy().into_owned();
        out.push(entry_from_meta(&child, name, &meta));
    }
    Ok(out)
}

fn protocol_of(https: bool) -> ProtocolType {
    if https {
        ProtocolType::Https
    } else {
        ProtocolType::Http
    }
}

fn make_client(
    cert_pem: &str,
    key_pem: &str,
    pinned: Option<&str>,
    timeout_ms: Option<u64>,
) -> Result<LsHttpClientV2, String> {
    LsHttpClientV2::try_new(
        key_pem,
        cert_pem,
        pinned.map(str::to_owned),
        timeout_ms.map(Duration::from_millis),
    )
    .map_err(|e| format!("Couldn't set up LocalSend's connection: {e}"))
}

fn register_info(info: &RegisterDtoV2) -> RegisterInfo {
    RegisterInfo {
        alias: info.alias.clone(),
        fingerprint: info.fingerprint.clone(),
        kind: WireKind::of(info.device_type.as_ref()),
        model: info.device_model.clone(),
        port: info.port,
        https: info.protocol == ProtocolType::Https,
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

struct RunningServer {
    server: Arc<ServerHandle>,
    discovery: Option<Arc<discovery::DiscoveryHandle>>,
    stops: Vec<oneshot::Sender<()>>,
}

struct PendingUpload {
    server_id: u64,
    session_id: String,
    file_id: String,
    target_tx: oneshot::Sender<FileUploadTarget>,
}

#[derive(Default)]
struct Table {
    next_id: u64,
    servers: HashMap<u64, RunningServer>,
    stopping: Vec<tokio::task::JoinHandle<()>>,
    decisions: HashMap<u64, oneshot::Sender<PrepareUploadDecisionV2>>,
    uploads: HashMap<u64, PendingUpload>,
    multicasts: HashMap<u64, oneshot::Sender<()>>,
    probes: HashMap<u64, tokio::task::JoinHandle<()>>,
    cancels: HashMap<u64, CancellationToken>,
    clients: HashMap<u64, Arc<LsHttpClientV2>>,
}

impl Table {
    fn alloc(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
}

/// Live handles for one attached desk (or MCP session). Nothing here makes
/// policy decisions; Blood owns all state and calls each method as one ask.
pub struct Hub {
    events_tx: mpsc::Sender<RawEvent>,
    events_rx: Mutex<mpsc::Receiver<RawEvent>>,
    table: Arc<Mutex<Table>>,
}

impl Default for Hub {
    fn default() -> Self {
        Self::new()
    }
}

impl Hub {
    pub fn new() -> Self {
        let (events_tx, events_rx) = mpsc::channel();
        Self {
            events_tx,
            events_rx: Mutex::new(events_rx),
            table: Arc::default(),
        }
    }

    pub fn wake(&self) {
        let _ = self.events_tx.send(RawEvent::Woken);
    }

    pub fn next_event(&self, timeout_ms: Option<u64>) -> Option<RawEvent> {
        let rx = lock(&self.events_rx);
        match timeout_ms {
            Some(ms) => rx.recv_timeout(Duration::from_millis(ms)).ok(),
            None => rx.recv().ok(),
        }
    }

    pub fn start_server(
        &self,
        server_id: u64,
        me: WireSelf,
        port: u16,
        pin: Option<String>,
        discover: bool,
    ) -> StartOutcome {
        let events_tx = self.events_tx.clone();
        let table = Arc::clone(&self.table);
        runtime().block_on(async move {
            let (server_events, mut hearing) = tokio_mpsc::channel(64);
            let mut stops = Vec::new();
            let (stop, stopped) = oneshot::channel();
            let client_info = ClientInfo {
                alias: me.alias.clone(),
                version: PROTOCOL_VERSION_V2.into(),
                device_model: Some(me.model.clone()),
                device_type: Some(DeviceType::Desktop),
                token: me.fingerprint.clone(),
            };
            let started = start_with_port(
                port,
                Some(TlsConfig {
                    cert: me.cert_pem.clone(),
                    private_key: me.key_pem.clone(),
                }),
                client_info,
                None,
                Some(ServerConfigV2 {
                    pin,
                    verify_checksums: true,
                    event_tx: server_events,
                }),
                WebConfig::default(),
                stopped,
            )
            .await;
            let server = match started {
                Ok(handle) => {
                    stops.push(stop);
                    Arc::new(handle)
                }
                Err(e)
                    if e.downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::AddrInUse) =>
                {
                    return StartOutcome::Elsewhere;
                }
                Err(e) => {
                    return StartOutcome::Failed {
                        error: format!("Couldn't start receiving: {e:#}"),
                    };
                }
            };
            let bound = server.port();

            let discovery = if discover {
                let (found, mut finding) = tokio_mpsc::channel(64);
                let (dstop, dstopped) = oneshot::channel();
                stops.push(dstop);
                let handle = Arc::new(
                    discovery::start(
                        DiscoveryConfig {
                            group: multicast::DEFAULT_MULTICAST_GROUP,
                            group_v6: Some(multicast::DEFAULT_MULTICAST_GROUP_V6),
                            port: super::PORT,
                            interface_filter: Default::default(),
                            device: MulticastDevice {
                                alias: me.alias,
                                version: PROTOCOL_VERSION_V2.into(),
                                device_model: Some(me.model),
                                device_type: Some(DeviceType::Desktop),
                                fingerprint: me.fingerprint,
                                port: bound,
                                protocol: ProtocolType::Https,
                                download: false,
                            },
                            identity: DeviceIdentity {
                                cert_pem: me.cert_pem,
                                private_key_pem: me.key_pem,
                            },
                            timeout: discovery::DEFAULT_DISCOVERY_TIMEOUT,
                            event_tx: Some(found),
                        },
                        dstopped,
                    )
                    .await,
                );
                let tx = events_tx.clone();
                tokio::spawn(async move {
                    while let Some(event) = finding.recv().await {
                        if let DiscoveryEvent::Discovered { device }
                        | DiscoveryEvent::Updated { device } = event
                            && let Some(http) = device.http().cloned()
                        {
                            let _ = tx.send(RawEvent::ServerDiscovered {
                                server_id,
                                host: http.host,
                                info: RegisterInfo {
                                    alias: device.alias,
                                    fingerprint: device.fingerprint,
                                    kind: WireKind::of(device.device_type.as_ref()),
                                    model: device.device_model,
                                    port: http.port,
                                    https: http.protocol == ProtocolType::Https,
                                },
                            });
                        }
                    }
                });
                let announce_handle = Arc::clone(&handle);
                tokio::spawn(async move { announce_handle.announce().await });
                Some(handle)
            } else {
                None
            };

            let disc_for_events = discovery.clone();
            let tx = events_tx.clone();
            let tbl = Arc::clone(&table);
            tokio::spawn(async move {
                while let Some(event) = hearing.recv().await {
                    match event {
                        ServerEventV2::Register { ip, info } => {
                            if let Some(d) = &disc_for_events {
                                d.observe_inbound(DiscoveredDevice {
                                    alias: info.alias.clone(),
                                    version: info.version.clone(),
                                    device_model: info.device_model.clone(),
                                    device_type: info.device_type.clone(),
                                    fingerprint: info.fingerprint.clone(),
                                    channel: discovery::DeviceChannel::Http(
                                        discovery::HttpChannel {
                                            host: ip.to_string(),
                                            port: info.port,
                                            protocol: info.protocol,
                                        },
                                    ),
                                    download: info.download,
                                })
                                .await;
                            }
                            let _ = tx.send(RawEvent::ServerRegister {
                                server_id,
                                host: ip.to_string(),
                                info: register_info(&info),
                            });
                        }
                        ServerEventV2::PrepareUpload {
                            session_id,
                            ip,
                            info,
                            cert_fingerprint,
                            files,
                            decision_tx,
                        } => {
                            let decision_id = {
                                let mut t = lock(&tbl);
                                let id = t.alloc();
                                t.decisions.insert(id, decision_tx);
                                id
                            };
                            let _ = tx.send(RawEvent::ServerPrepareUpload {
                                server_id,
                                decision_id,
                                session_id,
                                host: ip.to_string(),
                                info: register_info(&info),
                                cert_fingerprint,
                                files: files.into_values().map(WireFileDto::from).collect(),
                            });
                        }
                        ServerEventV2::FileUpload {
                            session_id,
                            file_id,
                            target_tx,
                            ..
                        } => {
                            let upload_id = {
                                let mut t = lock(&tbl);
                                let id = t.alloc();
                                t.uploads.insert(
                                    id,
                                    PendingUpload {
                                        server_id,
                                        session_id: session_id.clone(),
                                        file_id: file_id.clone(),
                                        target_tx,
                                    },
                                );
                                id
                            };
                            let _ = tx.send(RawEvent::ServerFileUpload {
                                server_id,
                                upload_id,
                                session_id,
                                file_id,
                            });
                        }
                        ServerEventV2::SessionEnd { session_id, reason } => {
                            let _ = tx.send(RawEvent::ServerSessionEnd {
                                server_id,
                                session_id,
                                cancelled: reason == SessionEndReasonV2::Cancelled,
                            });
                        }
                        ServerEventV2::PrepareUploadAborted { session_id } => {
                            let _ = tx.send(RawEvent::ServerPrepareAborted {
                                server_id,
                                session_id,
                            });
                        }
                        ServerEventV2::CancelReceived { .. } => {}
                        ServerEventV2::ListenerFailed { error } => {
                            let _ = tx.send(RawEvent::ServerListenerFailed { server_id, error });
                        }
                    }
                }
            });

            lock(&table).servers.insert(
                server_id,
                RunningServer {
                    server,
                    discovery,
                    stops,
                },
            );
            StartOutcome::Started { port: bound }
        })
    }

    pub fn stop_server(&self, server_id: u64) {
        let running = lock(&self.table).servers.remove(&server_id);
        let tx = self.events_tx.clone();
        let Some(mut running) = running else {
            let _ = tx.send(RawEvent::ServerStopped { server_id });
            return;
        };
        for stop in running.stops.drain(..) {
            let _ = stop.send(());
        }
        let handle = runtime().spawn(async move {
            running.server.wait_stopped().await;
            if let Some(discovery) = running.discovery {
                discovery.wait_stopped().await;
            }
            let _ = tx.send(RawEvent::ServerStopped { server_id });
        });
        let mut t = lock(&self.table);
        t.stopping.retain(|h| !h.is_finished());
        t.stopping.push(handle);
    }

    pub fn announce(&self, server_id: u64) {
        let discovery = lock(&self.table)
            .servers
            .get(&server_id)
            .and_then(|s| s.discovery.clone());
        if let Some(discovery) = discovery {
            runtime().spawn(async move { discovery.announce().await });
        }
    }

    pub fn cancel_server_session(&self, server_id: u64, session_id: String) {
        let server = lock(&self.table)
            .servers
            .get(&server_id)
            .map(|s| Arc::clone(&s.server));
        if let Some(server) = server {
            runtime().spawn(async move {
                server.cancel_v2_session(&session_id).await;
            });
        }
    }

    pub fn answer_prepare(&self, decision_id: u64, accept_ids: Option<Vec<String>>) -> bool {
        let Some(tx) = lock(&self.table).decisions.remove(&decision_id) else {
            return false;
        };
        let decision = match accept_ids {
            Some(ids) => PrepareUploadDecisionV2::Accept(ids.into_iter().collect::<HashSet<_>>()),
            None => PrepareUploadDecisionV2::Decline,
        };
        tx.send(decision).is_ok()
    }

    pub fn answer_upload(&self, upload_id: u64, temp_path: Option<PathBuf>) {
        let Some(pending) = lock(&self.table).uploads.remove(&upload_id) else {
            return;
        };
        let Some(path) = temp_path else {
            return;
        };
        let tx = self.events_tx.clone();
        // Refuse to write through an existing file or symlink at the temp path.
        if path.symlink_metadata().is_ok() {
            let _ = tx.send(RawEvent::ServerUploadResult {
                server_id: pending.server_id,
                upload_id,
                session_id: pending.session_id,
                file_id: pending.file_id,
                error: Some("Temporary upload path already exists.".into()),
            });
            return;
        }
        let (progress_tx, mut progress) = tokio_mpsc::channel(16);
        let (result_tx, result) = oneshot::channel();
        let sent = pending.target_tx.send(FileUploadTarget::Path {
            path,
            result_tx,
            progress_tx: Some(progress_tx),
        });
        let p_tx = tx.clone();
        let (sid, s_id, f_id) = (
            pending.server_id,
            pending.session_id.clone(),
            pending.file_id.clone(),
        );
        runtime().spawn(async move {
            while let Some(bytes) = progress.recv().await {
                let _ = p_tx.send(RawEvent::ServerUploadProgress {
                    server_id: sid,
                    session_id: s_id.clone(),
                    file_id: f_id.clone(),
                    bytes,
                });
            }
        });
        runtime().spawn(async move {
            let error = match (sent, result.await) {
                (Ok(()), Ok(Ok(()))) => None,
                (Ok(()), Ok(Err(why))) => Some(why),
                _ => Some("The upload stopped.".to_owned()),
            };
            let _ = tx.send(RawEvent::ServerUploadResult {
                server_id: pending.server_id,
                upload_id,
                session_id: pending.session_id,
                file_id: pending.file_id,
                error,
            });
        });
    }

    pub fn start_multicast(&self, listener_id: u64, me: WireSelf, port: u16) {
        let (stop, stopped) = oneshot::channel();
        lock(&self.table).multicasts.insert(listener_id, stop);
        let tx = self.events_tx.clone();
        runtime().spawn(async move {
            let (heard, mut hearing) = tokio_mpsc::channel(64);
            let started = multicast::start(
                MulticastConfig {
                    group: multicast::DEFAULT_MULTICAST_GROUP,
                    group_v6: Some(multicast::DEFAULT_MULTICAST_GROUP_V6),
                    port,
                    interface_filter: Default::default(),
                    device: MulticastDevice {
                        alias: me.alias,
                        version: PROTOCOL_VERSION_V2.into(),
                        device_model: Some(me.model),
                        device_type: Some(DeviceType::Desktop),
                        fingerprint: me.fingerprint,
                        port,
                        protocol: ProtocolType::Https,
                        download: false,
                    },
                    event_tx: heard,
                },
                stopped,
            )
            .await;
            let Ok(_multicast) = started else {
                return;
            };
            while let Some(event) = hearing.recv().await {
                if let MulticastEvent::Discovered {
                    ip,
                    scope_id,
                    message,
                } = event
                {
                    let host = match scope_id {
                        Some(scope) => format!("{ip}%{scope}"),
                        None => ip.to_string(),
                    };
                    let _ = tx.send(RawEvent::MulticastDiscovered {
                        listener_id,
                        host,
                        info: RegisterInfo {
                            alias: message.alias,
                            fingerprint: message.fingerprint,
                            kind: WireKind::of(message.device_type.as_ref()),
                            model: message.device_model,
                            port: message.port,
                            https: message.protocol == ProtocolType::Https,
                        },
                    });
                }
            }
        });
    }

    pub fn stop_multicast(&self, listener_id: u64) {
        if let Some(stop) = lock(&self.table).multicasts.remove(&listener_id) {
            let _ = stop.send(());
        }
    }

    pub fn probe_hosts(
        &self,
        scan_id: u64,
        cert_pem: String,
        key_pem: String,
        hosts: Vec<String>,
        port: u16,
        timeout_ms: u64,
    ) {
        let tx = self.events_tx.clone();
        let handle = runtime().spawn(async move {
            if let Ok(client) = make_client(&cert_pem, &key_pem, None, Some(timeout_ms)) {
                let client = &client;
                let tx_ref = &tx;
                futures_util::stream::iter(hosts)
                    .map(|host| async move {
                        let info = client.info(ProtocolType::Https, &host, port).await.ok()?;
                        Some((
                            host,
                            PeerInfo {
                                alias: info.alias,
                                fingerprint: info.fingerprint,
                                kind: WireKind::of(info.device_type.as_ref()),
                                model: info.device_model,
                            },
                        ))
                    })
                    .buffer_unordered(PROBE_AT_ONCE)
                    .for_each(|found| async move {
                        if let Some((host, info)) = found {
                            let _ = tx_ref.send(RawEvent::ProbeHit {
                                scan_id,
                                host,
                                port,
                                info,
                            });
                        }
                    })
                    .await;
            }
            let _ = tx.send(RawEvent::ProbeDone { scan_id });
        });
        let mut t = lock(&self.table);
        if let Some(prev) = t.probes.insert(scan_id, handle) {
            prev.abort();
        }
    }

    pub fn stop_probe(&self, scan_id: u64) {
        if let Some(handle) = lock(&self.table).probes.remove(&scan_id) {
            handle.abort();
        }
    }

    pub fn check_device(&self, check_id: u64, peer: WirePeer, timeout_ms: u64) {
        let tx = self.events_tx.clone();
        runtime().spawn(async move {
            let info = async {
                let client = peer.client(Some(timeout_ms)).ok()?;
                let info = client
                    .info(peer.protocol(), &peer.host, peer.port)
                    .await
                    .ok()?;
                Some(PeerInfo {
                    alias: info.alias,
                    fingerprint: info.fingerprint,
                    kind: WireKind::of(info.device_type.as_ref()),
                    model: info.device_model,
                })
            }
            .await;
            let _ = tx.send(RawEvent::Checked { check_id, info });
        });
    }

    fn cancel_token(&self, cancel_id: u64) -> CancellationToken {
        lock(&self.table)
            .cancels
            .entry(cancel_id)
            .or_default()
            .clone()
    }

    fn client_for(&self, cancel_id: u64, peer: &WirePeer) -> Result<Arc<LsHttpClientV2>, String> {
        if let Some(client) = lock(&self.table).clients.get(&cancel_id) {
            return Ok(Arc::clone(client));
        }
        let client = Arc::new(peer.client(None)?);
        lock(&self.table)
            .clients
            .insert(cancel_id, Arc::clone(&client));
        Ok(client)
    }

    pub fn cancel_op(&self, cancel_id: u64) {
        let mut t = lock(&self.table);
        t.clients.remove(&cancel_id);
        if let Some(token) = t.cancels.remove(&cancel_id) {
            token.cancel();
        }
    }

    pub fn forget_cancel(&self, cancel_id: u64) {
        let mut t = lock(&self.table);
        t.cancels.remove(&cancel_id);
        t.clients.remove(&cancel_id);
    }

    #[expect(clippy::too_many_arguments)]
    pub fn prepare_upload(
        &self,
        op_id: u64,
        cancel_id: u64,
        me: WireSelf,
        peer: WirePeer,
        register_port: u16,
        files: Vec<WireFileDto>,
        pin: Option<String>,
        timeout_ms: u64,
    ) {
        let cancel = self.cancel_token(cancel_id);
        let client = self.client_for(cancel_id, &peer);
        let tx = self.events_tx.clone();
        runtime().spawn(async move {
            let outcome = match client {
                Err(message) => PrepareOutcome::Err {
                    error: ClientErr::Failed { message },
                },
                Ok(client) => {
                    let payload = PrepareUploadRequestDtoV2 {
                        info: RegisterDtoV2 {
                            alias: me.alias,
                            version: PROTOCOL_VERSION_V2.into(),
                            device_model: Some(me.model),
                            device_type: Some(DeviceType::Desktop),
                            fingerprint: me.fingerprint,
                            port: register_port,
                            protocol: ProtocolType::Https,
                            download: false,
                        },
                        files: files
                            .into_iter()
                            .map(|f| (f.id.clone(), FileDto::from(f)))
                            .collect(),
                    };
                    let fut = client.prepare_upload(
                        peer.protocol(),
                        &peer.host,
                        peer.port,
                        None,
                        payload,
                        pin.as_deref(),
                        cancel,
                    );
                    match tokio::time::timeout(Duration::from_millis(timeout_ms), fut).await {
                        Err(_) => PrepareOutcome::Err {
                            error: ClientErr::Timeout,
                        },
                        Ok(Err(e)) => PrepareOutcome::Err {
                            error: ClientErr::from_client(e),
                        },
                        Ok(Ok(prepared)) => match prepared.response {
                            Some(session) => PrepareOutcome::Ok {
                                status: prepared.status_code,
                                session_id: Some(session.session_id),
                                files: session.files.into_iter().collect(),
                            },
                            None => PrepareOutcome::Ok {
                                status: prepared.status_code,
                                session_id: None,
                                files: Vec::new(),
                            },
                        },
                    }
                }
            };
            let _ = tx.send(RawEvent::Prepared { op_id, outcome });
        });
    }

    #[expect(clippy::too_many_arguments)]
    pub fn upload_file(
        &self,
        op_id: u64,
        cancel_id: u64,
        peer: WirePeer,
        session_id: String,
        file_id: String,
        token: String,
        path: Option<PathBuf>,
        bytes: Vec<u8>,
    ) {
        let cancel = self.cancel_token(cancel_id);
        let client = self.client_for(cancel_id, &peer);
        let tx = self.events_tx.clone();
        runtime().spawn(async move {
            let error = match client {
                Err(message) => Some(ClientErr::Failed { message }),
                Ok(client) => {
                    let progress_tx = tx.clone();
                    let body = match path {
                        Some(path) => {
                            let mut total = 0u64;
                            localsend::reqwest::Body::wrap_stream(
                                FileContent::Path(path).into_stream().map(move |chunk| {
                                    let chunk = chunk?;
                                    total += chunk.len() as u64;
                                    let _ = progress_tx.send(RawEvent::SendProgress {
                                        op_id,
                                        bytes: total,
                                    });
                                    Ok::<_, std::io::Error>(chunk)
                                }),
                            )
                        }
                        None => {
                            let _ = progress_tx.send(RawEvent::SendProgress {
                                op_id,
                                bytes: bytes.len() as u64,
                            });
                            bytes.into()
                        }
                    };
                    client
                        .upload(
                            peer.protocol(),
                            &peer.host,
                            peer.port,
                            None,
                            &session_id,
                            &file_id,
                            &token,
                            body,
                            cancel,
                        )
                        .await
                        .err()
                        .map(ClientErr::from_client)
                }
            };
            let _ = tx.send(RawEvent::Uploaded { op_id, error });
        });
    }

    pub fn cancel_http(&self, peer: WirePeer, session_id: String, timeout_ms: Option<u64>) {
        runtime().spawn(async move {
            if let Ok(client) = peer.client(timeout_ms) {
                let _ = client
                    .cancel(peer.protocol(), &peer.host, peer.port, &session_id)
                    .await;
            }
        });
    }

    pub fn shutdown(&self) {
        let (servers, stopping) = {
            let mut t = lock(&self.table);
            for (_, token) in t.cancels.drain() {
                token.cancel();
            }
            t.clients.clear();
            for (_, stop) in t.multicasts.drain() {
                let _ = stop.send(());
            }
            for (_, handle) in t.probes.drain() {
                handle.abort();
            }
            t.decisions.clear();
            t.uploads.clear();
            let servers: Vec<RunningServer> = t.servers.drain().map(|(_, s)| s).collect();
            let stopping: Vec<tokio::task::JoinHandle<()>> = std::mem::take(&mut t.stopping);
            (servers, stopping)
        };
        let _ = self.events_tx.send(RawEvent::Woken);
        runtime().block_on(async move {
            for mut running in servers {
                for stop in running.stops.drain(..) {
                    let _ = stop.send(());
                }
                running.server.wait_stopped().await;
                if let Some(discovery) = running.discovery {
                    discovery.wait_stopped().await;
                }
            }
            for handle in stopping {
                let _ = handle.await;
            }
        });
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.shutdown();
    }
}
