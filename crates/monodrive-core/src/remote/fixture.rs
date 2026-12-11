//! A disposable SFTP server for tests: OpenSSH's `sftp-server` over pipes,
//! with no ssh, network or keys, reaching only the paths a test names under its
//! temp folder.

use super::Transport;
use std::io::{self, PipeReader, PipeWriter, Read, Write};
#[cfg(unix)]
use std::process::{Child, Command, Stdio};
#[cfg(unix)]
use std::sync::{Arc, Mutex};

/// One end of the connection to a hand-written server: a pipe each way, as
/// ssh's are. Not a socket pair, whose reader Windows now and then never
/// tells that the other end closed.
pub(crate) struct Pipes {
    reader: PipeReader,
    writer: PipeWriter,
}

impl Pipes {
    /// The client's end and the server's.
    pub(crate) fn pair() -> io::Result<(Self, Self)> {
        let (from_server, to_client) = io::pipe()?;
        let (from_client, to_server) = io::pipe()?;
        let pipes = |reader, writer| Self { reader, writer };
        Ok((pipes(from_server, to_server), pipes(from_client, to_client)))
    }

    pub(crate) fn transport(self) -> Transport {
        Transport::new(self.reader, self.writer)
    }
}

impl Read for Pipes {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.reader.read(buf)
    }
}

impl Write for Pipes {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.writer.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

#[cfg(unix)]
/// Where macOS, Arch and Debian keep OpenSSH's server.
const SERVERS: [&str; 3] = [
    "/usr/libexec/sftp-server",
    "/usr/lib/ssh/sftp-server",
    "/usr/lib/openssh/sftp-server",
];

#[cfg(unix)]
/// Calls `then` once, as soon as this many bytes have come from the server.
pub(crate) struct Trip {
    pub(crate) after: usize,
    pub(crate) then: Box<dyn FnOnce() + Send>,
}

#[cfg(unix)]
/// The server's stdout. It stops the server by its handle when dropped, which
/// the connection's reader does at the end of the stream.
struct Stream {
    out: std::process::ChildStdout,
    child: Arc<Mutex<Child>>,
    read: usize,
    trip: Option<Trip>,
}

#[cfg(unix)]
impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.out.read(buf)?;
        self.read += n;
        if self
            .trip
            .as_ref()
            .is_some_and(|trip| self.read >= trip.after)
            && let Some(trip) = self.trip.take()
        {
            (trip.then)();
        }
        Ok(n)
    }
}

#[cfg(unix)]
impl Drop for Stream {
    fn drop(&mut self) {
        let mut child = self.child.lock().unwrap();
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[cfg(unix)]
pub(crate) struct Server {
    pub(crate) transport: Transport,
    pub(crate) child: Arc<Mutex<Child>>,
}

#[cfg(unix)]
pub(crate) fn start(trip: Option<Trip>) -> Server {
    let server = SERVERS
        .into_iter()
        .find(|server| std::path::Path::new(server).exists())
        .expect("OpenSSH's sftp-server");
    let mut child = Command::new(server)
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("sftp-server runs");
    let (stdin, out) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    let child = Arc::new(Mutex::new(child));
    let stream = Stream {
        out,
        child: child.clone(),
        read: 0,
        trip,
    };
    Server {
        transport: Transport::new(stream, stdin),
        child,
    }
}

#[cfg(unix)]
/// A connection to a new server for each caller.
pub(crate) fn transport() -> Transport {
    start(None).transport
}

#[cfg(unix)]
/// A trip that kills the server by the handle it was spawned with.
pub(crate) fn killed_after(after: usize) -> Server {
    let slot: Arc<Mutex<Option<Arc<Mutex<Child>>>>> = Arc::default();
    let inside = slot.clone();
    let server = start(Some(Trip {
        after,
        then: Box::new(move || {
            if let Some(child) = inside.lock().unwrap().as_ref() {
                let _ = child.lock().unwrap().kill();
            }
        }),
    }));
    *slot.lock().unwrap() = Some(server.child.clone());
    server
}

/// One frame from a hand-written server.
pub(crate) fn frame(kind: u8, id: Option<u32>, body: &[u8]) -> Vec<u8> {
    let length = 1 + if id.is_some() { 4 } else { 0 } + body.len();
    let mut out = (length as u32).to_be_bytes().to_vec();
    out.push(kind);
    if let Some(id) = id {
        out.extend_from_slice(&id.to_be_bytes());
    }
    out.extend_from_slice(body);
    out
}

pub(crate) fn string(text: &[u8]) -> Vec<u8> {
    let mut out = (text.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(text);
    out
}

pub(crate) fn status(code: u32) -> Vec<u8> {
    let mut out = code.to_be_bytes().to_vec();
    out.extend_from_slice(&string(b""));
    out.extend_from_slice(&string(b""));
    out
}

pub(crate) fn version() -> Vec<u8> {
    frame(2, None, &3u32.to_be_bytes())
}

/// Reads one request: its kind, id, and the rest of its body.
pub(crate) fn packet(stream: &mut impl Read) -> Option<(u8, u32, Vec<u8>)> {
    let mut length = [0; 4];
    stream.read_exact(&mut length).ok()?;
    let mut body = vec![0; u32::from_be_bytes(length) as usize];
    stream.read_exact(&mut body).ok()?;
    let id = body
        .get(1..5)
        .map_or(0, |id| u32::from_be_bytes([id[0], id[1], id[2], id[3]]));
    let rest = body.get(5..).unwrap_or_default().to_vec();
    Some((body[0], id, rest))
}

/// Reads one request: its kind and id.
pub(crate) fn request(stream: &mut impl Read) -> Option<(u8, u32)> {
    packet(stream).map(|(kind, id, _)| (kind, id))
}
