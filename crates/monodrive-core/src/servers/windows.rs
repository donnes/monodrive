//! A share is reached at its UNC path, `\\host\share`, which Windows opens
//! with the signed-in account's credentials or ones saved in Credential
//! Manager. Nothing is mounted: connecting checks the share can be listed.

use super::{CANCELLED, Cancel, Ended, Prompt};
use std::path::PathBuf;
use std::sync::{Arc, mpsc};

const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_LOGON_FAILURE: i32 = 1326;

/// The share at `address` as a UNC path, once it lists. Listing an
/// unreachable host takes the network's timeout, so it runs on a thread of
/// its own and a cancel ends the wait at once.
pub fn mount(address: &str, _prompt: Prompt, cancel: &Arc<Cancel>) -> Result<PathBuf, String> {
    let share = unc(address)?;
    let (waiting, ended) = mpsc::channel();
    {
        let mut attempt = cancel.attempt();
        if attempt.cancelled {
            return Err(CANCELLED.into());
        }
        attempt.waiting = Some(waiting);
    }
    let reporter = cancel.clone();
    std::thread::spawn(move || {
        let ended = match std::fs::read_dir(&share) {
            Ok(_) => Ended::Reported {
                status: 0,
                at: Some(share),
            },
            Err(e) => Ended::Reported {
                status: e.raw_os_error().unwrap_or(i32::MAX),
                at: None,
            },
        };
        reporter.attempt().end(ended);
    });
    match ended.recv() {
        Ok(Ended::Reported { at: Some(at), .. }) => Ok(at),
        Ok(Ended::Reported { status, .. }) => Err(failure(address, status)),
        Ok(Ended::Cancelled) | Err(_) => Err(CANCELLED.into()),
    }
}

fn failure(address: &str, status: i32) -> String {
    match status {
        ERROR_ACCESS_DENIED | ERROR_LOGON_FAILURE => format!(
            "{address} refused your Windows account. Save credentials for it in Credential Manager, or open it once in File Explorer, then connect again."
        ),
        status => format!("{address}: {}", std::io::Error::from_raw_os_error(status)),
    }
}

/// `smb://[user@]host[:445]/share[/folder]` as `\\host\share[\folder]`.
/// Windows signs in with its own account, so the address's account goes.
fn unc(address: &str) -> Result<PathBuf, String> {
    let rest = match address.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("smb") => rest,
        Some((scheme, _)) => {
            return Err(format!(
                "Monodrive can't connect to {scheme}:// servers on Windows, only smb:// ones."
            ));
        }
        None => address,
    };
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = match host.rsplit_once(':') {
        Some((host, "445")) => host,
        Some(_) => {
            return Err(format!(
                "{address}: Windows reaches SMB servers on port 445 only."
            ));
        }
        None => host,
    };
    let mut unc = format!(r"\\{host}");
    let folders = path.split('/').filter(|folder| !folder.is_empty());
    for folder in folders {
        unc.push('\\');
        unc.push_str(&folder.replace("%20", " "));
    }
    if unc.len() == host.len() + 2 {
        return Err(format!(
            "{address} names no share. Add one, such as smb://{host}/share."
        ));
    }
    Ok(unc.into())
}

pub(super) fn stop(_request: usize) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_becomes_its_shares_unc_path() {
        let path = |address: &str| unc(address).map(|path| path.display().to_string());
        assert_eq!(
            path("smb://nas.local/My%20Share/photos/"),
            Ok(r"\\nas.local\My Share\photos".into())
        );
        assert_eq!(path("smb://me@nas:445/media"), Ok(r"\\nas\media".into()));
        assert!(
            path("smb://nas:139/media")
                .unwrap_err()
                .contains("port 445")
        );
        assert!(path("smb://nas").unwrap_err().contains("names no share"));
        assert!(path("afp://nas/media").unwrap_err().contains("afp://"));
    }
}
