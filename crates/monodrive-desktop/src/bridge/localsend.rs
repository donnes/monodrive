//! Thin Rust asks for Blood's LocalSend implementation (`app/core_localsend.blood`
//! and `app/localsend_service.blood`): system calls, certificate generation,
//! filename sanitization, clipboard picture reads, and the `localsend` crate's
//! HTTP server, client, discovery and multicast handles.

use super::{Answer, Run, json};
use monodrive_core::{
    disk,
    localsend::{self, wire},
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Default)]
pub(super) struct State {
    hub: wire::Hub,
}

impl State {
    pub(super) fn shutdown(&self) {
        self.hub.shutdown();
    }
}

#[derive(Deserialize)]
pub(super) enum Ask {
    SupportPaths,
    ComputerName,
    GenerateCert,
    PublishPrivate {
        path: PathBuf,
        text: String,
    },
    ReplacePrivate {
        path: PathBuf,
        text: String,
    },
    SanitizeNames {
        names: Vec<String>,
    },
    LocalInterfaces,
    StatPaths {
        paths: Vec<PathBuf>,
    },
    ReadDir {
        path: PathBuf,
    },
    MakeDirs {
        path: PathBuf,
    },
    Quarantine {
        path: PathBuf,
    },
    RenameNew {
        from: PathBuf,
        to: PathBuf,
    },
    TrashTemp {
        path: PathBuf,
    },
    ReadClipboardPicture,
    StartServer {
        server_id: u64,
        me: wire::WireSelf,
        port: u16,
        pin: Option<String>,
        discover: bool,
    },
    StopServer {
        server_id: u64,
    },
    ServerAnnounce {
        server_id: u64,
    },
    ServerCancel {
        server_id: u64,
        session_id: String,
    },
    AnswerPrepare {
        decision_id: u64,
        accept_ids: Option<Vec<String>>,
    },
    AnswerUpload {
        upload_id: u64,
        temp_path: Option<PathBuf>,
    },
    StartMulticast {
        listener_id: u64,
        me: wire::WireSelf,
        port: u16,
    },
    StopMulticast {
        listener_id: u64,
    },
    ProbeHosts {
        scan_id: u64,
        cert_pem: String,
        key_pem: String,
        hosts: Vec<String>,
        port: u16,
        timeout_ms: u64,
    },
    StopProbe {
        scan_id: u64,
    },
    CheckDevice {
        check_id: u64,
        peer: wire::WirePeer,
        timeout_ms: u64,
    },
    PrepareUpload {
        op_id: u64,
        cancel_id: u64,
        me: wire::WireSelf,
        peer: wire::WirePeer,
        register_port: u16,
        files: Vec<wire::WireFileDto>,
        pin: Option<String>,
        timeout_ms: u64,
    },
    UploadFile {
        op_id: u64,
        cancel_id: u64,
        peer: wire::WirePeer,
        session_id: String,
        file_id: String,
        token: String,
        path: Option<PathBuf>,
    },
    CancelHttp {
        peer: wire::WirePeer,
        session_id: String,
        timeout_ms: Option<u64>,
    },
    CancelOp {
        cancel_id: u64,
    },
    ForgetCancel {
        cancel_id: u64,
    },
    NextEvent {
        timeout_ms: Option<u64>,
    },
    Wake,
    Shutdown,
}

#[derive(Serialize)]
struct SupportPaths {
    support: Option<String>,
    installed: Option<String>,
    dev: bool,
}

#[derive(Serialize)]
enum ExclusiveWrite {
    Ok,
    Exists,
    Err { message: String },
}

fn exclusive(result: std::io::Result<()>) -> ExclusiveWrite {
    match result {
        Ok(()) => ExclusiveWrite::Ok,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => ExclusiveWrite::Exists,
        Err(e) => ExclusiveWrite::Err {
            message: e.to_string(),
        },
    }
}

impl Ask {
    pub(super) fn answer(self, run: &Run) -> Answer {
        let hub = &run.desk.localsend.hub;
        match self {
            Self::SupportPaths => json(&SupportPaths {
                support: monodrive_core::support_dir().map(|p| p.to_string_lossy().into_owned()),
                installed: monodrive_core::installed_support_dir()
                    .map(|p| p.to_string_lossy().into_owned()),
                dev: monodrive_core::DEV,
            }),
            Self::ComputerName => json(&localsend::computer_name()),
            Self::GenerateCert => json(&wire::generate_cert()?),
            Self::PublishPrivate { path, text } => json(&exclusive(localsend::publish_private(
                &path,
                text.as_bytes(),
            ))),
            Self::ReplacePrivate { path, text } => {
                localsend::replace_private(&path, text.as_bytes())
                    .map_err(|e| format!("Couldn't save {}: {e}", path.display()))?;
                json(&true)
            }
            Self::SanitizeNames { names } => json(&wire::sanitize_names(&names)),
            Self::LocalInterfaces => json(&wire::local_ipv4_interfaces()),
            Self::StatPaths { paths } => json(&wire::stat_paths(&paths)),
            Self::ReadDir { path } => json(&wire::read_dir(&path)?),
            Self::MakeDirs { path } => {
                std::fs::create_dir_all(&path).map_err(|e| e.to_string())?;
                json(&true)
            }
            Self::Quarantine { path } => {
                localsend::quarantine(&path);
                json(&true)
            }
            Self::RenameNew { from, to } => json(&exclusive(disk::rename_new(&from, &to))),
            Self::TrashTemp { path } => {
                if path.symlink_metadata().is_ok() {
                    let _ = disk::trash(&path);
                }
                json(&true)
            }
            Self::ReadClipboardPicture => match crate::clipboard_picture::read() {
                None => Ok(Vec::new()),
                Some((ext, bytes)) => {
                    let ext_bytes = ext.as_bytes();
                    let mut out = Vec::with_capacity(1 + ext_bytes.len() + bytes.len());
                    out.push(ext_bytes.len() as u8);
                    out.extend_from_slice(ext_bytes);
                    out.extend_from_slice(&bytes);
                    Ok(out)
                }
            },
            Self::StartServer {
                server_id,
                me,
                port,
                pin,
                discover,
            } => json(&hub.start_server(server_id, me, port, pin, discover)),
            Self::StopServer { server_id } => {
                hub.stop_server(server_id);
                json(&true)
            }
            Self::ServerAnnounce { server_id } => {
                hub.announce(server_id);
                json(&true)
            }
            Self::ServerCancel {
                server_id,
                session_id,
            } => {
                hub.cancel_server_session(server_id, session_id);
                json(&true)
            }
            Self::AnswerPrepare {
                decision_id,
                accept_ids,
            } => json(&hub.answer_prepare(decision_id, accept_ids)),
            Self::AnswerUpload {
                upload_id,
                temp_path,
            } => {
                hub.answer_upload(upload_id, temp_path);
                json(&true)
            }
            Self::StartMulticast {
                listener_id,
                me,
                port,
            } => {
                hub.start_multicast(listener_id, me, port);
                json(&true)
            }
            Self::StopMulticast { listener_id } => {
                hub.stop_multicast(listener_id);
                json(&true)
            }
            Self::ProbeHosts {
                scan_id,
                cert_pem,
                key_pem,
                hosts,
                port,
                timeout_ms,
            } => {
                hub.probe_hosts(scan_id, cert_pem, key_pem, hosts, port, timeout_ms);
                json(&true)
            }
            Self::StopProbe { scan_id } => {
                hub.stop_probe(scan_id);
                json(&true)
            }
            Self::CheckDevice {
                check_id,
                peer,
                timeout_ms,
            } => {
                hub.check_device(check_id, peer, timeout_ms);
                json(&true)
            }
            Self::PrepareUpload {
                op_id,
                cancel_id,
                me,
                peer,
                register_port,
                files,
                pin,
                timeout_ms,
            } => {
                hub.prepare_upload(
                    op_id,
                    cancel_id,
                    me,
                    peer,
                    register_port,
                    files,
                    pin,
                    timeout_ms,
                );
                json(&true)
            }
            Self::UploadFile {
                op_id,
                cancel_id,
                peer,
                session_id,
                file_id,
                token,
                path,
            } => {
                hub.upload_file(
                    op_id,
                    cancel_id,
                    peer,
                    session_id,
                    file_id,
                    token,
                    path,
                    run.bytes.to_vec(),
                );
                json(&true)
            }
            Self::CancelHttp {
                peer,
                session_id,
                timeout_ms,
            } => {
                hub.cancel_http(peer, session_id, timeout_ms);
                json(&true)
            }
            Self::CancelOp { cancel_id } => {
                hub.cancel_op(cancel_id);
                json(&true)
            }
            Self::ForgetCancel { cancel_id } => {
                hub.forget_cancel(cancel_id);
                json(&true)
            }
            Self::NextEvent { timeout_ms } => json(&hub.next_event(timeout_ms)),
            Self::Wake => {
                hub.wake();
                json(&true)
            }
            Self::Shutdown => {
                hub.shutdown();
                json(&true)
            }
        }
    }
}
