//! The Rust operation owner over a made-up folder, on stdin and stdout. The
//! Blood desktop's tests send it the same requests as Blood's owner and compare
//! what the two say, write and change (`app/owner_parity_tests.blood`).
//!
//! `owner_over <folder>` reads a client's lines and prints each reply. The line
//! `wait` prints the jobs once none is going.

use monodrive_core::disk;
use monodrive_core::ops::{Client, Owner, Paths};
use std::io::{BufRead, Write};
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let folder = PathBuf::from(
        std::env::args()
            .nth(1)
            .ok_or("usage: owner_over <folder>")?,
    );
    let trash = disk::test_trash_in(&folder);
    std::fs::create_dir_all(&trash)?;
    let paths = Paths {
        state: folder.join("state"),
        settings: folder.join("settings.json"),
        trash,
    };
    let owner = Owner::bind(paths.clone())?;
    let serving = std::thread::spawn(move || owner.serve());
    let mut client = Client::new(paths, None);
    let mut out = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let reply = if line == "wait" {
            settled(&mut client)?;
            client.relay("\"jobs\"".into())?
        } else {
            client.relay(line)?
        };
        write!(out, "{reply}")?;
        out.flush()?;
    }
    drop(client);
    serving.join().map_err(|_| "the owner stopped")??;
    Ok(())
}

fn settled(client: &mut Client) -> Result<(), Box<dyn std::error::Error>> {
    let (tell, told) = std::sync::mpsc::channel();
    let _watch = client.watch(move || {
        let _ = tell.send(());
    })?;
    while client.jobs()?.iter().any(|job| job.state.active()) {
        told.recv()?;
    }
    Ok(())
}
