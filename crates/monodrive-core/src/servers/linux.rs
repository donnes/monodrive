//! Mounting a share through GVfs's `gio mount`, which finds saved
//! credentials in the keyring. GVfs puts each share in a folder of its FUSE
//! mount in the runtime folder, which `volumes` lists.

#[cfg(feature = "rules")]
use super::mounted;
use super::{CANCELLED, Cancel, Prompt};
#[cfg(feature = "rules")]
use crate::volumes;
use std::io::Read as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;

/// The share at `address` where it's mounted, mounting it if it isn't yet.
/// GVfs can't ask for credentials without a terminal, so a share that needs
/// some it hasn't saved fails, whatever `prompt` allows. Waits for GVfs, so
/// call it off the UI thread.
pub fn mount(address: &str, prompt: Prompt, cancel: &Arc<Cancel>) -> Result<PathBuf, String> {
    #[cfg(feature = "rules")]
    if let Some(volume) = mounted(address, &volumes::list()) {
        return Ok(volume.mount.clone());
    }
    let mut child = Command::new("gio")
        .arg("mount")
        .arg(address)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{address}: couldn't run gio: {e}"))?;
    let pid = child.id();
    {
        let mut attempt = cancel.attempt();
        if attempt.cancelled {
            let _ = child.kill();
            let _ = child.wait();
            return Err(CANCELLED.into());
        }
        attempt.request = Some(pid as usize);
    }
    let mut said = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.read_to_string(&mut said);
    }
    crate::disk::exited(pid);
    // Cleared under the lock before the process is reaped, so a cancel never
    // signals a reused pid.
    cancel.attempt().request = None;
    let status = child.wait().map_err(|e| format!("{address}: {e}"))?;
    if cancel.is_cancelled() {
        return Err(CANCELLED.into());
    }
    if !status.success() {
        let why = said.trim().trim_start_matches("gio: ").to_owned();
        let needs_someone = why.contains("assword") || why.contains("denied");
        return Err(if prompt == Prompt::Never && needs_someone {
            format!(
                "{address} needs credentials. Save them in your keyring by connecting once from your desktop's file manager."
            )
        } else {
            format!("{address}: {why}")
        });
    }
    #[cfg(feature = "rules")]
    {
        mounted(address, &volumes::list())
            .map(|volume| volume.mount.clone())
            .ok_or_else(|| format!("{address}: GVfs didn't say where it mounted."))
    }
    #[cfg(not(feature = "rules"))]
    {
        Ok(PathBuf::new())
    }
}

/// Stops `gio mount`, the process `request` names, which the caller's lock
/// keeps from being reaped meanwhile.
pub(super) fn stop(request: usize) {
    if let Ok(pid) = libc::pid_t::try_from(request) {
        // SAFETY: a signal to our own child, not yet reaped.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
}
