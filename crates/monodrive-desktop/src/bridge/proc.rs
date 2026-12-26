//! A table of running child processes by id: start, poll next output/exit/wake
//! event with a deadline, wake, signal, reap and close. Everything about
//! timeouts, output limits, grace periods, environments and wording belongs to
//! Blood.

use super::{Answer, json, lock};
use monodrive_core::disk;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    io,
    os::fd::{AsRawFd, OwnedFd, RawFd},
    os::unix::process::{CommandExt as _, ExitStatusExt as _},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

const MAX_READ: usize = 256 << 10;

const TAG_STDOUT: u8 = 0;
const TAG_STDOUT_CLOSED: u8 = 1;
const TAG_STDERR: u8 = 2;
const TAG_STDERR_CLOSED: u8 = 3;
const TAG_EXITED: u8 = 4;
const TAG_WOKEN: u8 = 5;
const TAG_TIMED_OUT: u8 = 6;

#[derive(Deserialize)]
pub(super) struct Spec {
    program: PathBuf,
    args: Vec<String>,
    cwd: Option<PathBuf>,
    env: BTreeMap<String, String>,
    clear_env: bool,
    group: bool,
    merge_stderr: bool,
}

#[derive(Deserialize)]
pub(super) enum Ask {
    Env {
        keys: Vec<String>,
    },
    Start(Spec),
    /// Polls stdout, stderr, exit and wake under one deadline.
    /// Binary reply: `[tag: u8, elapsed_ms: u64_le, payload...]`.
    Next {
        id: u64,
        timeout_ms: Option<u64>,
        max: u64,
    },
    Wake {
        id: u64,
    },
    Signal {
        id: u64,
        force: bool,
    },
    Reap {
        id: u64,
    },
    Close {
        id: u64,
    },
}

impl Ask {
    pub(super) fn releases(&self) -> bool {
        matches!(
            self,
            Self::Signal { .. } | Self::Reap { .. } | Self::Close { .. }
        )
    }
}

#[derive(Serialize)]
enum Reaped {
    Exited { code: i32 },
    Signaled { signal: i32 },
    Failed { error: String },
}

struct Pipes {
    stdout: Option<OwnedFd>,
    stderr: Option<OwnedFd>,
    exit_rx: Option<OwnedFd>,
    wake_rx: OwnedFd,
}

struct Entry {
    pid: u32,
    group: bool,
    started: Instant,
    child: Mutex<Option<Child>>,
    pipes: Mutex<Pipes>,
    wake_tx: Mutex<OwnedFd>,
}

fn frame(tag: u8, elapsed_ms: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + payload.len());
    out.push(tag);
    out.extend_from_slice(&elapsed_ms.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

impl Entry {
    fn elapsed_ms(&self) -> u64 {
        self.started.elapsed().as_millis().min(u64::MAX as u128) as u64
    }

    fn signal(&self, force: bool) {
        let guard = lock(&self.child);
        if guard.is_none() {
            return;
        }
        disk::signal_process(self.pid, self.group, force);
    }

    fn wake(&self) {
        let fd = lock(&self.wake_tx).as_raw_fd();
        let _ = disk::write_fd(fd, &[1]);
    }

    fn next_event(&self, timeout_ms: Option<u64>, max: usize) -> Vec<u8> {
        let mut pipes = lock(&self.pipes);
        let mut fds = [0 as RawFd; 4];
        let mut roles = [0u8; 4];
        let mut count = 0usize;

        // 0 = wake, 1 = stdout, 2 = stderr, 3 = exit
        fds[count] = pipes.wake_rx.as_raw_fd();
        roles[count] = 0;
        count += 1;
        if let Some(fd) = &pipes.stdout {
            fds[count] = fd.as_raw_fd();
            roles[count] = 1;
            count += 1;
        }
        if let Some(fd) = &pipes.stderr {
            fds[count] = fd.as_raw_fd();
            roles[count] = 2;
            count += 1;
        }
        if let Some(fd) = &pipes.exit_rx {
            fds[count] = fd.as_raw_fd();
            roles[count] = 3;
            count += 1;
        }
        if count == 1 {
            return frame(TAG_EXITED, self.elapsed_ms(), &[]);
        }
        let wait = match timeout_ms {
            None => -1,
            Some(ms) => ms.min(i32::MAX as u64) as i32,
        };
        let ready = disk::poll_fds(&fds[..count], wait).unwrap_or(0);
        let elapsed = self.elapsed_ms();
        if ready == 0 {
            return frame(TAG_TIMED_OUT, elapsed, &[]);
        }
        for i in 0..count {
            if (ready & (1u8 << i)) == 0 {
                continue;
            }
            match roles[i] {
                0 => {
                    let mut drain = [0u8; 64];
                    while disk::read_fd(fds[i], &mut drain).is_ok_and(|n| n > 0) {}
                    return frame(TAG_WOKEN, elapsed, &[]);
                }
                1 => {
                    let mut buf = vec![0u8; max.clamp(1, MAX_READ)];
                    return match disk::read_fd(fds[i], &mut buf) {
                        Ok(0) | Err(_) => {
                            pipes.stdout = None;
                            frame(TAG_STDOUT_CLOSED, elapsed, &[])
                        }
                        Ok(n) => frame(TAG_STDOUT, elapsed, &buf[..n]),
                    };
                }
                2 => {
                    let mut buf = vec![0u8; max.clamp(1, MAX_READ)];
                    return match disk::read_fd(fds[i], &mut buf) {
                        Ok(0) | Err(_) => {
                            pipes.stderr = None;
                            frame(TAG_STDERR_CLOSED, elapsed, &[])
                        }
                        Ok(n) => frame(TAG_STDERR, elapsed, &buf[..n]),
                    };
                }
                _ => {
                    pipes.exit_rx = None;
                    return frame(TAG_EXITED, elapsed, &[]);
                }
            }
        }
        frame(TAG_TIMED_OUT, elapsed, &[])
    }

    fn reap(&self) -> Reaped {
        let Some(mut child) = lock(&self.child).take() else {
            return Reaped::Failed {
                error: "Process already reaped.".into(),
            };
        };
        match child.wait() {
            Ok(status) => match status.code() {
                Some(code) => Reaped::Exited { code },
                None => Reaped::Signaled {
                    signal: status.signal().unwrap_or(0),
                },
            },
            Err(e) => Reaped::Failed {
                error: e.to_string(),
            },
        }
    }

    fn cleanup(&self) {
        self.signal(true);
        self.wake();
        if let Some(mut child) = lock(&self.child).take() {
            let _ = child.wait();
        }
    }
}

#[derive(Default)]
pub(super) struct Table {
    next: AtomicU64,
    entries: Mutex<HashMap<u64, Arc<Entry>>>,
}

impl Drop for Table {
    fn drop(&mut self) {
        let leftover: Vec<Arc<Entry>> = lock(&self.entries).drain().map(|(_, e)| e).collect();
        for entry in leftover {
            entry.cleanup();
        }
    }
}

impl Table {
    fn get(&self, id: u64) -> Option<Arc<Entry>> {
        lock(&self.entries).get(&id).cloned()
    }

    fn start(&self, spec: Spec) -> Result<u64, String> {
        let (wake_rx, wake_tx) = io::pipe().map_err(|e| e.to_string())?;
        let wake_rx = OwnedFd::from(wake_rx);
        let wake_tx = OwnedFd::from(wake_tx);
        disk::set_nonblocking(wake_rx.as_raw_fd()).map_err(|e| e.to_string())?;
        disk::set_nonblocking(wake_tx.as_raw_fd()).map_err(|e| e.to_string())?;

        let (exit_rx, exit_tx) = io::pipe().map_err(|e| e.to_string())?;
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args).stdin(Stdio::null());
        if let Some(dir) = &spec.cwd {
            cmd.current_dir(dir);
        }
        if spec.clear_env {
            cmd.env_clear();
        }
        cmd.envs(&spec.env);
        if spec.group {
            cmd.process_group(0);
        }
        let merged_reader = if spec.merge_stderr {
            let (reader, writer) = io::pipe().map_err(|e| e.to_string())?;
            let errors = writer.try_clone().map_err(|e| e.to_string())?;
            cmd.stdout(writer).stderr(errors);
            Some(reader)
        } else {
            cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
            None
        };
        let started = Instant::now();
        let spawned = cmd.spawn();
        // Close our copy of the merged pipe's write end immediately so EOF arrives when the child exits.
        drop(cmd);
        let mut child = spawned.map_err(|e| e.to_string())?;
        let pid = child.id();
        let (stdout, stderr) = match merged_reader {
            Some(reader) => (Some(OwnedFd::from(reader)), None),
            None => (
                child.stdout.take().map(OwnedFd::from),
                child.stderr.take().map(OwnedFd::from),
            ),
        };
        std::thread::spawn(move || {
            disk::exited(pid);
            drop(exit_tx);
        });
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let entry = Arc::new(Entry {
            pid,
            group: spec.group,
            started,
            child: Mutex::new(Some(child)),
            pipes: Mutex::new(Pipes {
                stdout,
                stderr,
                exit_rx: Some(OwnedFd::from(exit_rx)),
                wake_rx,
            }),
            wake_tx: Mutex::new(wake_tx),
        });
        lock(&self.entries).insert(id, entry);
        Ok(id)
    }

    pub(super) fn answer(&self, ask: Ask) -> Answer {
        match ask {
            Ask::Env { keys } => {
                let values: Vec<Option<String>> = keys
                    .iter()
                    .map(|k| std::env::var_os(k).map(|v| v.to_string_lossy().into_owned()))
                    .collect();
                json(&values)
            }
            Ask::Start(spec) => json(&self.start(spec)?),
            Ask::Next {
                id,
                timeout_ms,
                max,
            } => {
                let Some(entry) = self.get(id) else {
                    return Ok(frame(TAG_EXITED, 0, &[]));
                };
                Ok(entry.next_event(timeout_ms, max as usize))
            }
            Ask::Wake { id } => {
                if let Some(entry) = self.get(id) {
                    entry.wake();
                }
                json(&true)
            }
            Ask::Signal { id, force } => {
                if let Some(entry) = self.get(id) {
                    entry.signal(force);
                }
                json(&true)
            }
            Ask::Reap { id } => {
                let Some(entry) = self.get(id) else {
                    return json(&Reaped::Failed {
                        error: "Unknown process.".into(),
                    });
                };
                json(&entry.reap())
            }
            Ask::Close { id } => {
                if let Some(entry) = lock(&self.entries).remove(&id) {
                    entry.cleanup();
                }
                json(&true)
            }
        }
    }
}
