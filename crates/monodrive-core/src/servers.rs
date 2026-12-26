//! Connect to Server: what an address may be, and mounting a share through
//! the system: macOS's NetFS, GVfs on Linux, or Windows' own SMB client,
//! each of which finds credentials itself, in the Keychain, the keyring or
//! Credential Manager. Monodrive never sees a password. Connecting only mounts; listing the share is a separate step.

#[cfg(feature = "rules")]
use crate::places::Store;
#[cfg(any(feature = "rules", not(target_os = "linux")))]
use crate::volumes::{Volume, VolumeId};
#[cfg(feature = "rules")]
use serde::Serialize;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[cfg_attr(target_os = "macos", path = "servers/macos.rs")]
#[cfg_attr(target_os = "linux", path = "servers/linux.rs")]
#[cfg_attr(windows, path = "servers/windows.rs")]
mod platform;
pub use platform::mount;

/// Whether macOS may ask for credentials on screen. An MCP server has nobody
/// to ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prompt {
    Allow,
    Never,
}

/// The address to mount for what was typed: `smb://` is assumed, a password
/// is refused and a trailing `/` goes. Refusals never repeat what was typed,
/// which may hold a password this didn't recognize as one.
#[cfg(feature = "rules")]
pub fn address(typed: &str) -> Result<String, String> {
    let typed = typed.trim();
    if typed.is_empty() {
        return Err("Type a server address, such as smb://nas.local/media.".into());
    }
    let rest = match typed.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("smb") => rest,
        Some(_) => return Err("Monodrive connects to smb:// servers.".into()),
        None => typed,
    };
    let (authority, share) = rest.split_once('/').unwrap_or((rest, ""));
    let (user, host) = authority
        .rsplit_once('@')
        .map_or((None, authority), |(user, host)| (Some(user), host));
    let hides_colon = |user: &str| user.to_ascii_lowercase().contains("%3a");
    if user.is_some_and(|user| user.contains(':') || hides_colon(user)) {
        return Err(
            "Leave the password out of the address. macOS asks for it and keeps it in the Keychain."
                .into(),
        );
    }
    if host.is_empty() {
        return Err("That address doesn't name a server.".into());
    }
    // A port is digits, so `me:pass/word@nas` isn't a host and a port.
    let bad_port = !host.starts_with('[')
        && host
            .rsplit_once(':')
            .is_some_and(|(_, port)| !port.chars().all(|c| c.is_ascii_digit()));
    if bad_port
        || ((authority.contains(':') || hides_colon(authority)) && share.contains('@'))
        || authority.chars().any(char::is_whitespace)
        || typed.contains(['?', '#'])
        || typed.chars().any(char::is_control)
    {
        return Err("That isn't a server address.".into());
    }
    let share = share.trim_end_matches('/').replace(' ', "%20");
    Ok(if share.is_empty() {
        format!("smb://{authority}")
    } else {
        format!("smb://{authority}/{share}")
    })
}

/// What Connect to Server was given: a share to mount, or an SSH server to
/// browse over SFTP.
#[cfg(feature = "rules")]
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum Server {
    Smb(#[serde(serialize_with = "crate::wire::unnamed")] String),
    Sftp { host: String, start: Option<String> },
}

/// The server for what was typed. `sftp://` or `ssh://` names an SSH host,
/// `user@host` or alias, with an optional folder to start in; anything else
/// is an smb:// address. Refusals never repeat what was typed.
#[cfg(feature = "rules")]
pub fn server(typed: &str) -> Result<Server, String> {
    let typed = typed.trim();
    let ssh = typed.split_once("://").and_then(|(scheme, rest)| {
        (scheme.eq_ignore_ascii_case("sftp") || scheme.eq_ignore_ascii_case("ssh")).then_some(rest)
    });
    let Some(rest) = ssh else {
        return address(typed).map(Server::Smb);
    };
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (user, host) = authority
        .rsplit_once('@')
        .map_or((None, authority), |(user, host)| (Some(user), host));
    if user.is_some_and(|user| user.contains(':')) {
        return Err(
            "Leave the password out of the address. Monodrive uses your ssh keys and ssh-agent."
                .into(),
        );
    }
    if host.is_empty() {
        return Err("That address doesn't name a server.".into());
    }
    if host.contains(':') {
        return Err(
            "ssh takes no port in an address. Give the host a Port in ~/.ssh/config.".into(),
        );
    }
    let path = path.trim_end_matches('/').replace("%20", " ");
    Ok(Server::Sftp {
        host: authority.into(),
        start: (!path.is_empty()).then_some(path),
    })
}

/// The mounted volume that's the share at `address`. macOS's remount address
/// may add the account, and shares and hosts ignore case.
#[cfg(any(feature = "rules", not(target_os = "linux")))]
pub fn mounted<'a>(address: &str, volumes: &'a [Volume]) -> Option<&'a Volume> {
    let plain = |address: &str| {
        let rest = address.strip_prefix("smb://").unwrap_or(address);
        let (authority, share) = rest.split_once('/').unwrap_or((rest, ""));
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        format!("{host}/{}", share.trim_end_matches('/')).to_lowercase()
    };
    let wanted = plain(address);
    volumes
        .iter()
        .find(|volume| matches!(&volume.id, Some(VolumeId::Url(url)) if plain(url) == wanted))
}

/// Mounts with `mount`, then saves the address: only an address that
/// connected, and whose attempt nobody cancelled, is kept. Returns it and
/// where it's mounted.
#[cfg(feature = "rules")]
pub fn connect(
    store: &Store,
    typed: &str,
    cancel: &Cancel,
    mount: impl FnOnce(&str) -> Result<PathBuf, String>,
) -> Result<(String, PathBuf), String> {
    let address = address(typed)?;
    let at = mount(&address)?;
    if cancel.is_cancelled() {
        return Err(CANCELLED.into());
    }
    store.save_server(&address)?;
    Ok((address, at))
}

const CANCELLED: &str = "Cancelled.";

/// Stops a mount in flight, along with any prompt it has up.
#[derive(Default)]
pub struct Cancel(Mutex<Attempt>);

#[derive(Default)]
struct Attempt {
    cancelled: bool,
    /// The system's handle on the mount while it's in flight: NetFS's
    /// request on macOS, `gio`'s process on Linux; none on Windows.
    request: Option<usize>,
    /// Whoever waits for the mount, until it has ended.
    waiting: Option<Sender<Ended>>,
}

/// How a mount ended. NetFS never reports a cancelled one, so whichever of
/// its report and a cancel comes first ends it, and the other does nothing.
#[derive(Debug, PartialEq, Eq)]
enum Ended {
    Cancelled,
    #[cfg_attr(
        target_os = "linux",
        expect(dead_code, reason = "GVfs's process is waited on, not reported")
    )]
    Reported {
        status: i32,
        at: Option<PathBuf>,
    },
}

impl Attempt {
    fn end(&mut self, ended: Ended) {
        if let Some(waiting) = self.waiting.take() {
            let _ = waiting.send(ended);
        }
    }
}

impl Cancel {
    fn attempt(&self) -> MutexGuard<'_, Attempt> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ends the attempt at once, then asks NetFS to drop it on another
    /// thread, so this never waits on macOS and is safe on the UI thread.
    pub fn cancel(self: &Arc<Self>) {
        let mut attempt = self.attempt();
        attempt.cancelled = true;
        attempt.end(Ended::Cancelled);
        if attempt.request.is_none() {
            return;
        }
        drop(attempt);
        let this = self.clone();
        std::thread::spawn(move || {
            let mut attempt = this.attempt();
            if let Some(request) = attempt.request.take() {
                platform::stop(request);
            }
        });
    }

    pub fn is_cancelled(&self) -> bool {
        self.attempt().cancelled
    }
}

#[cfg(all(test, feature = "rules"))]
mod tests {
    #[cfg(target_os = "macos")]
    use super::platform::{USER_CANCELLED, failure};
    use super::*;
    #[cfg(target_os = "macos")]
    use std::sync::mpsc;

    #[test]
    fn an_address_assumes_smb_keeps_the_account_and_refuses_a_password() {
        let ok = |typed: &str| address(typed).unwrap();
        assert_eq!(ok(" nas.local/media/ "), "smb://nas.local/media");
        assert_eq!(ok("SMB://nas.local"), "smb://nas.local");
        assert_eq!(
            ok("smb://donald@nas:445/My Share"),
            "smb://donald@nas:445/My%20Share"
        );
        let refused = |typed: &str| address(typed).unwrap_err();
        assert!(refused("").starts_with("Type a server address"));
        assert!(refused("smb://donald:hunter2@nas/media").starts_with("Leave the password out"));
        assert!(refused("afp://nas/media").starts_with("Monodrive connects to smb://"));
        assert!(refused("smb:///media").contains("doesn't name a server"));
        assert!(refused("smb://nas local/media").contains("isn't a server address"));
        assert!(refused("smb://nas/media?x=1").contains("isn't a server address"));
        // However a password is written, no refusal repeats it.
        for hidden in [
            "smb://me:secret@nas/media",
            "me:secret@nas/media",
            "smb://me%3Asecret@nas/media",
            "smb://me:secret/word@nas/media",
            "smb://me:123/secret@nas/media",
            "afp://me:secret@nas/media",
            "me:secret://nas/media",
            "smb://me:secret@/media",
            "smb://me:secret@nas local/media",
        ] {
            let why = refused(hidden);
            assert!(!why.contains("secret"), "{hidden}: {why}");
        }
    }

    proptest::proptest! {
        /// However a password is typed into an address, neither the address
        /// kept nor the refusal holds it.
        #[test]
        fn an_address_never_keeps_a_typed_password(
            scheme in proptest::sample::select(vec!["smb://", "SMB://", ""]),
            user in "[a-z]{1,5}",
            colon in proptest::sample::select(vec![":", "%3A", "%3a"]),
            password in "[a-zA-Z0-9:@%/]{0,4}[XZ0-9][a-zA-Z0-9:@%/]{0,4}",
            host in "[a-z0-9]{1,6}(\\.local)?(:445)?",
            share in "(/[a-z ]{0,6}){0,2}/?",
        ) {
            proptest::prop_assume!(!format!("{user}@{host}{share}").contains(&password));
            let typed = format!("{scheme}{user}{colon}{password}@{host}{share}");
            let kept = match address(&typed) {
                Ok(kept) | Err(kept) => kept,
            };
            proptest::prop_assert!(!kept.contains(&password), "{} became {}", typed, kept);
        }
    }

    #[test]
    fn an_sftp_or_ssh_address_names_a_host_and_a_start() {
        let sftp = |host: &str, start: Option<&str>| Server::Sftp {
            host: host.into(),
            start: start.map(Into::into),
        };
        assert_eq!(server("sftp://box"), Ok(sftp("box", None)));
        assert_eq!(
            server(" SSH://me@box.lan/srv/My%20Site/ "),
            Ok(sftp("me@box.lan", Some("/srv/My Site")))
        );
        assert_eq!(
            server("nas.local/media"),
            Ok(Server::Smb("smb://nas.local/media".into()))
        );
        let refused = |typed: &str| server(typed).unwrap_err();
        assert!(refused("sftp://me:secret@box").starts_with("Leave the password out"));
        assert!(!refused("sftp://me:secret@box").contains("secret"));
        assert!(refused("sftp://box:2222/srv").contains("Port"));
        assert!(refused("sftp:///srv").contains("doesn't name a server"));
    }

    #[cfg(target_os = "macos")]
    /// An attempt in flight, as `start` leaves it, and its waiter.
    fn in_flight() -> (Arc<Cancel>, mpsc::Receiver<Ended>) {
        let cancel = Arc::new(Cancel::default());
        let (waiting, done) = mpsc::channel();
        cancel.attempt().waiting = Some(waiting);
        (cancel, done)
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_cancel_ends_the_wait_since_netfs_never_reports_a_cancelled_mount() {
        let (cancel, done) = in_flight();
        cancel.cancel();
        assert_eq!(done.try_recv(), Ok(Ended::Cancelled));
        assert!(cancel.is_cancelled());
        // A report arriving anyway finds it over, and a second cancel too.
        cancel.attempt().end(Ended::Reported {
            status: 0,
            at: None,
        });
        cancel.cancel();
        assert!(done.try_recv().is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_report_ends_the_wait_and_a_later_cancel_changes_nothing() {
        let (cancel, done) = in_flight();
        let report = || Ended::Reported {
            status: 0,
            at: Some("/Volumes/media".into()),
        };
        cancel.attempt().end(report());
        cancel.cancel();
        assert_eq!(done.try_recv(), Ok(report()));
        assert!(done.try_recv().is_err());
    }

    fn share(url: &str) -> Volume {
        Volume {
            name: "media".into(),
            mount: "/Volumes/media".into(),
            disk: None,
            id: Some(VolumeId::Url(url.into())),
            total: 0,
            free: 0,
            read_only: false,
            network: true,
            ejectable: false,
            removable: false,
            startup: false,
            system: None,
        }
    }

    #[test]
    fn a_share_is_found_whatever_account_or_case_macos_reports_it_under() {
        let volumes = [share("smb://Donald@NAS.local/Media/")];
        assert!(mounted("smb://nas.local/media", &volumes).is_some());
        assert!(mounted("smb://nas.local/photos", &volumes).is_none());
        assert!(mounted("smb://other.local/media", &volumes).is_none());
    }

    #[test]
    fn only_an_address_that_connected_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store {
            places: dir.path().join("places.json"),
            recents: dir.path().join("recents.json"),
        };
        let refused = connect(&store, "nas.local/media", &Cancel::default(), |address| {
            assert_eq!(address, "smb://nas.local/media");
            Err("smb://nas.local/media: no.".into())
        });
        assert_eq!(refused, Err("smb://nas.local/media: no.".into()));
        assert_eq!(store.servers(), Ok(Vec::new()));
        // A password in the address never reaches the mount or the file.
        let refused = connect(
            &store,
            "smb://me:secret@nas/media",
            &Cancel::default(),
            |_| unreachable!("refused before mounting"),
        );
        assert!(refused.is_err());
        assert!(!store.places.exists());
        // Cancelled while it mounted: the mount may have won, the save doesn't.
        let cancel = Arc::new(Cancel::default());
        let cancelled = connect(&store, "nas.local/media", &cancel, |_| {
            cancel.cancel();
            Ok("/Volumes/media".into())
        });
        assert_eq!(cancelled, Err("Cancelled.".into()));
        assert_eq!(store.servers(), Ok(Vec::new()));
        let connected = connect(&store, "nas.local/media", &Cancel::default(), |_| {
            Ok("/Volumes/media".into())
        });
        assert_eq!(
            connected,
            Ok(("smb://nas.local/media".into(), "/Volumes/media".into()))
        );
        connect(&store, "smb://nas.local/media/", &Cancel::default(), |_| {
            Ok("/Volumes/media".into())
        })
        .unwrap();
        assert_eq!(store.servers(), Ok(vec!["smb://nas.local/media".into()]));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_failure_says_why_and_an_agent_is_told_a_prompt_is_needed() {
        let address = "smb://nas/media";
        let said = |status| failure(address, status, Prompt::Allow);
        assert!(said(libc::EAUTH).contains("refused these credentials"));
        assert!(said(libc::ETIMEDOUT).contains("didn't answer"));
        assert_eq!(said(USER_CANCELLED), "Cancelled.");
        let agent = |status| failure(address, status, Prompt::Never);
        for needs_someone in [libc::EAUTH, USER_CANCELLED] {
            assert!(agent(needs_someone).contains("only ask for them on screen"));
        }
        assert!(agent(libc::ETIMEDOUT).contains("didn't answer"));
    }
}
