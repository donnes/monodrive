//! Runs Rust's `monodrive_core::localsend` over loopback ports so Blood's
//! parity tests can send and receive between Rust and Blood in both directions,
//! with PINs, wrong PINs, declines and mid-transfer cancellations. Never opens
//! multicast or touches the network.

use monodrive_core::localsend::{
    Cancel, Device, Ended, Event, Identity, Outgoing, Progress, Receiver, SendError, send,
};
use serde::Serialize;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::Duration;

#[derive(Serialize)]
struct SentOut {
    files: usize,
    bytes: u64,
    declined: usize,
}

#[derive(Serialize)]
struct ErrOut {
    kind: &'static str,
    text: String,
}

fn err_kind(err: &SendError) -> &'static str {
    match err {
        SendError::Nothing => "nothing",
        SendError::NotFound(_) => "not_found",
        SendError::Declined => "declined",
        SendError::Pin { wrong: false } => "pin_wanted",
        SendError::Pin { wrong: true } => "pin_wrong",
        SendError::TooManyTries => "too_many_tries",
        SendError::Busy => "busy",
        SendError::Unreachable(_) => "unreachable",
        SendError::NoAnswer => "no_answer",
        SendError::Cancelled => "cancelled",
        SendError::Failed(_) => "failed",
    }
}

#[derive(Serialize)]
struct EndedOut {
    from: String,
    received: Vec<String>,
    failed: Vec<(String, String)>,
    cancelled: bool,
}

impl From<Ended> for EndedOut {
    fn from(ended: Ended) -> Self {
        Self {
            from: ended.from,
            received: ended
                .received
                .into_iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
            failed: ended.failed,
            cancelled: ended.cancelled,
        }
    }
}

fn line(value: &impl Serialize) {
    let mut out = io::stdout().lock();
    let _ = serde_json::to_writer(&mut out, value);
    let _ = out.write_all(b"\n");
    let _ = out.flush();
}

fn run_send(args: &[String], cancel_midway: bool) {
    let id_dir = PathBuf::from(&args[0]);
    let device: Device = serde_json::from_str(&args[1]).expect("device json");
    let mode = args[2].as_str();
    let arg = &args[3];
    let pin = args.get(4).map(String::as_str);

    let identity = Identity::load(&id_dir, "Rust · Monodrive".into()).expect("identity");
    let outgoing = match mode {
        "files" => {
            let paths: Vec<PathBuf> = serde_json::from_str(arg).expect("paths json");
            Outgoing::Files(paths)
        }
        "text" => Outgoing::Text(arg.clone()),
        "bytes" => {
            let (name, body) = arg.split_once(':').expect("name:body");
            Outgoing::Bytes {
                name: name.to_owned(),
                bytes: body.as_bytes().to_vec(),
            }
        }
        other => panic!("unknown send mode: {other}"),
    };

    let cancel = Cancel::new();
    let cancel_on_progress = cancel.clone();
    let result = send(
        &identity,
        &device,
        &outgoing,
        pin,
        move |progress| {
            if cancel_midway
                && let Progress::Sending { sent, .. } = progress
                && sent > 0
            {
                cancel_on_progress.cancel();
            }
        },
        &cancel,
    );
    match result {
        Ok(sent) => line(&serde_json::json!({
            "Ok": SentOut {
                files: sent.files,
                bytes: sent.bytes,
                declined: sent.declined,
            }
        })),
        Err(err) => line(&serde_json::json!({
            "Err": ErrOut {
                kind: err_kind(&err),
                text: err.says(&device.alias),
            }
        })),
    }
}

enum Signal {
    Core(Event),
    Stop,
}

fn run_receive(args: &[String]) {
    let id_dir = PathBuf::from(&args[0]);
    let save_dir = PathBuf::from(&args[1]);
    let ready_fifo = PathBuf::from(&args[2]);
    let stop_fifo = PathBuf::from(&args[3]);
    let mode = args[4].as_str();
    let pin = args.get(5).cloned();

    let identity = Arc::new(Identity::load(&id_dir, "Rust · Monodrive".into()).expect("identity"));
    let fp = identity.fingerprint.clone();
    let alias = identity.alias.clone();
    let (tx, rx) = mpsc::channel();
    let core_tx = tx.clone();
    let receiver = Receiver::start_on(identity, save_dir, pin, 0, false, move |event| {
        let _ = core_tx.send(Signal::Core(event));
    })
    .expect("receiver starts on ephemeral port");
    let port = receiver.port();

    // Signal readiness to the parent test through the named pipe.
    let ready = serde_json::json!({
        "ready": true,
        "port": port,
        "fingerprint": fp,
        "alias": alias,
    });
    let mut fifo = std::fs::OpenOptions::new()
        .write(true)
        .open(&ready_fifo)
        .expect("open ready fifo");
    writeln!(fifo, "{ready}").expect("write ready fifo");
    drop(fifo);

    // Wait on the stop pipe in a helper thread so the server stays alive until
    // the sender finishes reading its response.
    let stop_tx = tx.clone();
    std::thread::spawn(move || {
        if let Ok(mut f) = File::open(&stop_fifo) {
            let mut buf = [0u8; 16];
            let _ = f.read(&mut buf);
        }
        let _ = stop_tx.send(Signal::Stop);
    });

    let timeout = Duration::from_secs(30);
    let mut cancelled_once = false;
    while let Ok(signal) = rx.recv_timeout(timeout) {
        let event = match signal {
            Signal::Core(event) => event,
            Signal::Stop => break,
        };
        match event {
            Event::Offer(offer) => {
                line(&serde_json::json!({
                    "event": "offer",
                    "id": offer.id,
                    "from": offer.from,
                    "bytes": offer.bytes,
                    "text": offer.text,
                    "files": offer.files,
                }));
                match mode {
                    "accept" | "cancel" => {
                        receiver.answer(&offer.id, true);
                    }
                    "decline" => {
                        receiver.answer(&offer.id, false);
                        line(&serde_json::json!({"event": "declined", "id": offer.id}));
                    }
                    other => panic!("unknown receive mode: {other}"),
                }
            }
            Event::Started {
                id, files, bytes, ..
            } => {
                line(&serde_json::json!({
                    "event": "started",
                    "id": id,
                    "files": files,
                    "bytes": bytes,
                }));
                if mode == "cancel" && !cancelled_once {
                    cancelled_once = true;
                    receiver.cancel(&id);
                }
            }
            Event::Progress { id, done, .. } => {
                if mode == "cancel" && !cancelled_once && done > 0 {
                    cancelled_once = true;
                    receiver.cancel(&id);
                }
            }
            Event::Ended { id, ended } => {
                line(&serde_json::json!({
                    "event": "ended",
                    "id": id,
                    "ended": EndedOut::from(ended),
                }));
            }
            Event::Withdrawn(id) => {
                line(&serde_json::json!({"event": "withdrawn", "id": id}));
            }
            Event::Seen(_) => {}
            Event::Stopped(error) => {
                line(&serde_json::json!({"event": "stopped", "error": error}));
                break;
            }
        }
    }
    receiver.stop();
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first().map(String::as_str) else {
        eprintln!("usage: localsend_over send|send_cancel|receive ...");
        std::process::exit(2);
    };
    match cmd {
        "send" => run_send(&args[1..], false),
        "send_cancel" => run_send(&args[1..], true),
        "receive" => run_receive(&args[1..]),
        other => {
            eprintln!("unknown command: {other}");
            std::process::exit(2);
        }
    }
}
