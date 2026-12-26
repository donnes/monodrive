//! Finds newer releases on GitHub and installs one over the running app,
//! each platform from its own download: the signed disk image on macOS, the
//! tarball on Linux, the ZIP on Windows.

#[cfg_attr(target_os = "macos", path = "updates/macos.rs")]
#[cfg_attr(target_os = "linux", path = "updates/linux.rs")]
#[cfg_attr(windows, path = "updates/windows.rs")]
mod platform;

use crate::os_ext::CommandExt as _;
#[cfg(feature = "rules")]
pub use platform::install;
#[cfg(unix)]
pub use platform::install_downloaded;
#[cfg(windows)]
pub use platform::install_self;
#[cfg(all(target_os = "linux", feature = "test-support"))]
pub fn put_in_place_for_test(
    tarball: &Path,
    published: &str,
    version: &str,
    app: &Path,
) -> Result<(), String> {
    let version = Version::parse(version).map_err(|e| e.to_string())?;
    platform::put_in_place(tarball, published, &version, app)
}
pub use platform::{installed_app, restart_into};
#[cfg(feature = "rules")]
use semver::Version;
#[cfg(feature = "rules")]
use serde::{Deserialize, Serialize};
#[cfg(feature = "rules")]
use std::fs::File;
#[cfg(feature = "rules")]
use std::io::{Read, Write};
use std::path::Path;
use std::process::Command;
#[cfg(feature = "rules")]
use std::process::{Child, Stdio};

/// The curl the system ships: in /usr/bin on macOS and Linux, and in
/// Windows' System32, which is on its PATH, since Windows 10.
#[cfg(feature = "rules")]
pub(crate) const CURL: &str = if cfg!(windows) {
    "curl.exe"
} else {
    "/usr/bin/curl"
};

#[cfg(feature = "rules")]
const RELEASES: &str = "https://github.com/codemode-studio/monodrive/releases";
/// Has the notes and sizes, but answers only 60 anonymous requests an hour
/// for everything on the user's address.
#[cfg(feature = "rules")]
const API: &str = "https://api.github.com/repos/codemode-studio/monodrive/releases?per_page=100";

#[cfg(feature = "rules")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Stable,
    Nightly,
}

#[cfg(feature = "rules")]
impl Default for Channel {
    /// The channel this build came from.
    fn default() -> Self {
        if crate::VERSION.contains("-nightly") {
            Channel::Nightly
        } else {
            Channel::Stable
        }
    }
}

/// What `scripts/release-notes` wrote above the full list.
#[cfg(feature = "rules")]
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Notes {
    /// A paragraph on the new features, in releases from before the list.
    pub highlights: Option<String>,
    pub changes: Vec<Change>,
    /// Such as "Plus 4 more bug fixes and improvements."
    pub more: Option<String>,
    /// Such as "12 changes from 2 contributors".
    pub stats: Option<String>,
}

/// One bullet of a release's notes.
#[cfg(feature = "rules")]
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Change {
    /// The bold lead, such as "Disk overview."
    pub title: Option<String>,
    pub text: String,
}

#[cfg(feature = "rules")]
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Release {
    #[serde(serialize_with = "crate::wire::display")]
    pub version: Version,
    /// When it was published, as RFC 3339.
    pub published: String,
    pub notes: Notes,
    /// Its page on GitHub.
    pub page: String,
    /// This platform's download: the disk image or the tarball.
    pub download: String,
    /// The download's bytes, which its progress counts up to.
    pub size: u64,
}

/// A release as GitHub lists it.
#[cfg(feature = "rules")]
#[derive(Clone, Deserialize)]
struct Listed {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    #[serde(default)]
    body: Option<String>,
    html_url: String,
    #[serde(default)]
    published_at: Option<String>,
    assets: Vec<Asset>,
}

#[cfg(feature = "rules")]
#[derive(Clone, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// The releases on `channel` newer than this build, newest first; a Blood
/// Alpha is only offered Blood's. Blocks on the network, so call it off the UI
/// thread.
#[cfg(feature = "rules")]
pub fn pending(channel: Channel) -> Result<Vec<Release>, String> {
    let current = Version::parse(crate::VERSION).map_err(|e| e.to_string())?;
    if is_blood(&current) {
        // The feed holds the last few releases, which nightlies soon fill.
        return Ok(newer(detailed()?, channel, &current));
    }
    let page = match channel {
        // Redirects to the newest stable release, so the headers name it.
        Channel::Stable => run(fetch().args(["--head", &format!("{RELEASES}/latest")]))?,
        Channel::Nightly => run(fetch().arg(format!("{RELEASES}.atom")))?,
    };
    let page = String::from_utf8_lossy(&page);
    let announced = newer(announced(&page), channel, &current);
    if announced.is_empty() {
        return Ok(announced);
    }
    Ok(detailed().map_or(announced, |listed| newer(listed, channel, &current)))
}

/// The last releases, with their notes and sizes.
#[cfg(feature = "rules")]
fn detailed() -> Result<Vec<Listed>, String> {
    let listed = run(fetch().args(["--header", "Accept: application/vnd.github+json", API]))?;
    serde_json::from_slice(&listed).map_err(|e| e.to_string())
}

#[cfg(feature = "rules")]
fn fetch() -> Command {
    let mut curl = Command::new(CURL);
    curl.args(["--fail", "--silent", "--show-error", "--location"]);
    curl.args(["--proto", "=https", "--max-time", "30"]);
    curl
}

/// The releases whose pages `text` links to, without their notes and sizes.
/// The links name the repository's current owner, which a transfer changes.
#[cfg(feature = "rules")]
fn announced(text: &str) -> Vec<Listed> {
    let mut found: Vec<Listed> = Vec::new();
    for link in text.split("/monodrive/releases/tag/").skip(1) {
        let tag = link
            .split(|c: char| c.is_whitespace() || matches!(c, '"' | '&' | '<'))
            .next()
            .unwrap_or_default();
        let Some(version) = tag.strip_prefix('v').and_then(|v| Version::parse(v).ok()) else {
            continue;
        };
        if found.iter().any(|release| release.tag_name == tag) {
            continue;
        }
        let name = platform::asset(&version);
        found.push(Listed {
            tag_name: tag.into(),
            draft: false,
            prerelease: !version.pre.is_empty(),
            body: None,
            html_url: format!("{RELEASES}/tag/{tag}"),
            published_at: None,
            assets: vec![Asset {
                browser_download_url: format!("{RELEASES}/download/{tag}/{name}"),
                name,
                size: 0,
            }],
        });
    }
    found
}

#[cfg(feature = "rules")]
fn is_blood(version: &Version) -> bool {
    version.pre.as_str().starts_with("blood")
}

#[cfg(feature = "rules")]
fn newer_blood(listed: Vec<Listed>, current: &Version) -> Vec<Release> {
    let mut releases: Vec<Release> = listed
        .into_iter()
        .filter(|release| !release.draft)
        .filter_map(|release| {
            let version = Version::parse(release.tag_name.strip_prefix('v')?).ok()?;
            if !is_blood(&version) || version <= *current {
                return None;
            }
            let wanted = platform::asset(&version);
            let asset = release
                .assets
                .into_iter()
                .find(|asset| asset.name == wanted)?;
            Some(Release {
                version,
                published: release.published_at.unwrap_or_default(),
                notes: notes(release.body.as_deref().unwrap_or_default()),
                page: release.html_url,
                download: asset.browser_download_url,
                size: asset.size,
            })
        })
        .collect();
    releases.sort_by(|a, b| b.version.cmp(&a.version));
    releases
}

#[cfg(feature = "rules")]
fn newer(listed: Vec<Listed>, channel: Channel, current: &Version) -> Vec<Release> {
    if is_blood(current) {
        return newer_blood(listed, current);
    }
    let mut releases: Vec<Release> = listed
        .into_iter()
        .filter(|release| !release.draft && (channel == Channel::Nightly || !release.prerelease))
        .filter_map(|release| {
            let version = Version::parse(release.tag_name.strip_prefix('v')?).ok()?;
            // Blood Alpha is a separate desktop build, never an in-place
            // Stable or Nightly update.
            if is_blood(&version) {
                return None;
            }
            if version <= *current {
                return None;
            }
            let wanted = platform::asset(&version);
            let asset = release
                .assets
                .into_iter()
                .find(|asset| asset.name == wanted)?;
            Some(Release {
                version,
                published: release.published_at.unwrap_or_default(),
                notes: notes(release.body.as_deref().unwrap_or_default()),
                page: release.html_url,
                download: asset.browser_download_url,
                size: asset.size,
            })
        })
        .collect();
    releases.sort_by(|a, b| b.version.cmp(&a.version));
    releases
}

/// Reads a release's body: `scripts/release-notes`' header and list, or the
/// highlights and fixes it wrote before, or GitHub's generated list on an
/// older release.
#[cfg(feature = "rules")]
fn notes(body: &str) -> Notes {
    let summary = body.split("<details>").next().unwrap_or(body);
    let mut notes = Notes::default();
    let mut highlights = Vec::new();
    for line in summary.lines().map(str::trim) {
        if line.starts_with("## New Contributors") {
            break;
        }
        if line.starts_with("**v") {
            notes.stats = line.split_once(" · ").map(|(_, stats)| stats.to_string());
        } else if let Some(more) = line
            .strip_prefix("**Plus ")
            .and_then(|more| more.strip_suffix("**"))
        {
            notes.more = Some(format!("Plus {more}"));
        } else if let Some(change) = line.strip_prefix("- ").or(line.strip_prefix("* ")) {
            let change = change.split(" by @").next().unwrap_or(change);
            notes
                .changes
                .push(self::change(without_pull_request(change)));
        } else if !line.is_empty() && !line.starts_with('#') && !line.starts_with("**") {
            highlights.push(line);
        }
    }
    notes.highlights = (!highlights.is_empty()).then(|| highlights.join(" "));
    notes
}

/// A bullet, with its bold lead apart when it has one.
#[cfg(feature = "rules")]
fn change(line: &str) -> Change {
    let titled = line
        .strip_prefix("**")
        .and_then(|line| line.split_once("**"))
        .map(|(title, text)| Change {
            title: Some(title.to_string()),
            text: text.trim_start().to_string(),
        });
    titled.unwrap_or_else(|| Change {
        title: None,
        text: line.to_string(),
    })
}

/// A line without its ending " (#123)", which only means something on GitHub.
#[cfg(feature = "rules")]
fn without_pull_request(line: &str) -> &str {
    line.rsplit_once(" (#")
        .filter(|(_, end)| {
            end.strip_suffix(')')
                .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
        })
        .map_or(line, |(line, _)| line)
}

/// The channel Settings saved. A missing or unreadable file means the default.
#[cfg(feature = "rules")]
pub fn saved_channel() -> Channel {
    #[derive(Deserialize)]
    struct Settings {
        #[serde(default)]
        update_channel: Channel,
    }
    crate::support_dir()
        .and_then(|dir| std::fs::read(dir.join("settings.json")).ok())
        .and_then(|bytes| serde_json::from_slice::<Settings>(&bytes).ok())
        .map(|settings| settings.update_channel)
        .unwrap_or_default()
}

/// Saves the download to `to`. curl writes it to a pipe, so the bytes can be
/// counted as they arrive.
#[cfg(feature = "rules")]
fn download(release: &Release, to: &Path, mut progress: impl FnMut(f32)) -> Result<(), String> {
    let mut curl = Command::new(CURL)
        .args(["--fail", "--silent", "--show-error", "--location"])
        .args(["--proto", "=https"])
        .arg(&release.download)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .windowless()
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut percent = 0;
    let copied = save(&mut curl, to, |bytes| {
        if release.size == 0 {
            return;
        }
        let now = (bytes.saturating_mul(100) / release.size).min(100);
        if now > percent {
            percent = now;
            progress(now as f32 / 100.);
        }
    });
    if copied.is_err() {
        let _ = curl.kill();
    }
    let output = curl.wait_with_output().map_err(|e| e.to_string())?;
    // A failed write killed curl, so its own error says nothing.
    copied?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    Ok(())
}

/// Writes what `child` prints to `to`, telling `arrived` the bytes so far
/// after each read.
#[cfg(feature = "rules")]
fn save(child: &mut Child, to: &Path, mut arrived: impl FnMut(u64)) -> Result<(), String> {
    let mut output = child.stdout.take().ok_or("curl printed nothing.")?;
    let mut file = File::create(to).map_err(|e| format!("{}: {e}", to.display()))?;
    let mut buffer = vec![0; 1 << 16];
    let mut total = 0u64;
    loop {
        let read = match output.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(read) => read,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.to_string()),
        };
        file.write_all(&buffer[..read])
            .map_err(|e| format!("{}: {e}", to.display()))?;
        total += read as u64;
        arrived(total);
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "Only the updater's own downloads and the app it just replaced come here, none of them the user's files."
)]
fn clear(path: &Path) -> Result<(), String> {
    match std::fs::remove_dir_all(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("{}: {e}", path.display()))
        }
        _ => Ok(()),
    }
}

/// Runs a system tool to its end and returns what it printed, or what it said
/// went wrong.
fn run(command: &mut Command) -> Result<Vec<u8>, String> {
    let output = command.windowless().output().map_err(|e| e.to_string())?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let error = String::from_utf8_lossy(&output.stderr);
    Err(error.trim().to_string())
}

#[cfg(all(test, feature = "rules"))]
mod tests {
    use super::*;

    fn listed(tag: &str, prerelease: bool) -> Listed {
        let version = tag.trim_start_matches('v');
        Listed {
            tag_name: tag.into(),
            draft: false,
            prerelease,
            body: None,
            html_url: String::new(),
            published_at: None,
            assets: vec![Asset {
                name: platform::asset(&Version::parse(version).unwrap_or(Version::new(0, 0, 0))),
                browser_download_url: format!("https://example.com/{version}"),
                size: 0,
            }],
        }
    }

    fn versions(channel: Channel, current: &str) -> Vec<String> {
        let list = vec![
            listed("v0.1.0-nightly.20261031.9", true),
            listed("v0.1.0", false),
            listed("v0.1.1-nightly.20261101.10", true),
            listed("v0.1.1-nightly.20261102.11", true),
            listed("not-a-version", false),
        ];
        newer(list, channel, &Version::parse(current).unwrap())
            .into_iter()
            .map(|release| release.version.to_string())
            .collect()
    }

    #[test]
    fn stable_sees_only_newer_stables() {
        assert_eq!(versions(Channel::Stable, "0.1.0"), Vec::<String>::new());
        assert_eq!(
            versions(Channel::Stable, "0.1.0-nightly.20261031.9"),
            ["0.1.0"]
        );
    }

    #[test]
    fn nightly_sees_everything_newer_with_the_newest_first() {
        assert_eq!(
            versions(Channel::Nightly, "0.1.0"),
            ["0.1.1-nightly.20261102.11", "0.1.1-nightly.20261101.10"]
        );
    }

    #[test]
    fn blood_prereleases_are_never_offered_to_stable_or_nightly() {
        let list = vec![
            listed("v0.2.1-blood.1", true),
            listed("v0.2.1-nightly.20261224.1", true),
        ];
        let current = Version::parse("0.2.0").unwrap();
        assert!(newer(list.clone(), Channel::Stable, &current).is_empty());
        let nightly: Vec<String> = newer(list, Channel::Nightly, &current)
            .into_iter()
            .map(|r| r.version.to_string())
            .collect();
        assert_eq!(nightly, ["0.2.1-nightly.20261224.1"]);
    }

    #[test]
    fn blood_alpha_only_offers_newer_blood_releases_and_never_stable_or_nightly() {
        let list = vec![
            listed("v0.2.1-blood.2", true),
            listed("v0.2.1-blood.10", true),
            listed("v0.2.1-blood.9", true),
            listed("v0.2.1", false),
            listed("v0.3.0", false),
            listed("v0.3.0-nightly.20261225.1", true),
        ];
        let current = Version::parse("0.2.1-blood.2").unwrap();
        for channel in [Channel::Stable, Channel::Nightly] {
            let offered: Vec<String> = newer(list.clone(), channel, &current)
                .into_iter()
                .map(|r| r.version.to_string())
                .collect();
            assert_eq!(offered, ["0.2.1-blood.10", "0.2.1-blood.9"]);
        }
    }

    #[test]
    fn the_feed_and_the_latest_redirect_offer_what_each_channel_should() {
        let feed = r#"
            <link rel="alternate" href="https://github.com/codemode-studio/monodrive/releases/tag/v0.2.1-blood.2"/>
            <link rel="alternate" href="https://github.com/codemode-studio/monodrive/releases/tag/v0.2.1-nightly.20261224.330"/>
            <content>&lt;a href=&quot;https://github.com/codemode-studio/monodrive/releases/tag/v0.2.1-nightly.20261224.330&quot;&gt;</content>
            <link rel="alternate" href="https://github.com/codemode-studio/monodrive/releases/tag/v0.2.0"/>"#;
        let current = Version::parse("0.1.0").unwrap();
        let nightly = newer(announced(feed), Channel::Nightly, &current);
        let tags: Vec<_> = nightly.iter().map(|r| r.version.to_string()).collect();
        assert_eq!(tags, ["0.2.1-nightly.20261224.330", "0.2.0"]);

        let headers = "HTTP/2 302\r\nlocation: https://github.com/codemode-studio/monodrive/releases/tag/v0.2.0\r\nserver: github.com\r\n";
        let stable = newer(announced(headers), Channel::Stable, &current);
        assert_eq!(stable.len(), 1);
        assert_eq!(
            stable[0].download,
            format!(
                "https://github.com/codemode-studio/monodrive/releases/download/v0.2.0/{}",
                platform::asset(&Version::new(0, 2, 0))
            )
        );
    }

    #[test]
    fn a_transferred_repository_still_offers_its_releases() {
        let current = Version::parse("0.1.0").unwrap();
        let feed = r#"
            <link rel="alternate" href="https://github.com/new-owner/monodrive/releases/tag/v0.2.0"/>
            <content>&lt;a href=&quot;https://github.com/other/tool/releases/tag/v9.0.0&quot;&gt;</content>"#;
        let headers = "HTTP/2 301\r\nlocation: https://github.com/new-owner/monodrive/releases/latest\r\n\r\nHTTP/2 302\r\nlocation: https://github.com/new-owner/monodrive/releases/tag/v0.2.0\r\n\r\nHTTP/2 200\r\n";
        for (page, channel) in [(feed, Channel::Nightly), (headers, Channel::Stable)] {
            let found = newer(announced(page), channel, &current);
            let tags: Vec<_> = found.iter().map(|r| r.version.to_string()).collect();
            assert_eq!(tags, ["0.2.0"]);
        }
    }

    #[test]
    fn nightlies_order_by_their_numbers_not_their_text() {
        let list = vec![
            listed("v0.1.1-nightly.20261102.9", true),
            listed("v0.1.1-nightly.20261102.10", true),
        ];
        let current = Version::parse("0.1.1-nightly.20261102.9").unwrap();
        let found = newer(list, Channel::Nightly, &current);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].version.to_string(), "0.1.1-nightly.20261102.10");
    }

    #[test]
    fn a_release_without_this_platforms_download_or_still_a_draft_is_not_offered() {
        let mut bare = listed("v9.0.0", false);
        bare.assets.clear();
        let mut draft = listed("v9.0.1", false);
        draft.draft = true;
        assert!(newer(vec![bare, draft], Channel::Stable, &Version::new(0, 1, 0)).is_empty());
    }

    fn plain(text: &str) -> Change {
        Change {
            title: None,
            text: text.into(),
        }
    }

    #[test]
    fn notes_read_the_summary_and_stop_before_the_full_list() {
        let body = "**v0.2.0** · 12 changes from 2 contributors\n\n- **Tabs.** Open folders side by side.\n- **Eject.** Works again (#12)\n- Sizes add up\n\n**Plus 3 more bug fixes and improvements.**\n\n<details>\n<summary>Full changelog</summary>\n\n- feat: everything (abc)\n</details>\n";
        let titled = |title: &str, text: &str| Change {
            title: Some(title.into()),
            text: text.into(),
        };
        assert_eq!(
            notes(body),
            Notes {
                highlights: None,
                changes: vec![
                    titled("Tabs.", "Open folders side by side."),
                    titled("Eject.", "Works again"),
                    plain("Sizes add up"),
                ],
                more: Some("Plus 3 more bug fixes and improvements.".into()),
                stats: Some("12 changes from 2 contributors".into()),
            }
        );
    }

    #[test]
    fn older_notes_keep_their_highlights_and_generated_changes() {
        let body = "## What's Changed\n* feat: a thing by @me in https://x/1\n* fix: another\n\n## New Contributors\n* @me made their first contribution\n\n**Full Changelog**: https://x";
        assert_eq!(
            notes(body),
            Notes {
                highlights: None,
                changes: vec![plain("feat: a thing"), plain("fix: another")],
                more: None,
                stats: None,
            }
        );
        assert_eq!(notes("**Full Changelog**: https://x"), Notes::default());
        let before_the_list =
            "## Highlights\nSearch got faster.\nTabs arrived.\n\n## Fixes\n- Eject works again\n";
        assert_eq!(
            notes(before_the_list),
            Notes {
                highlights: Some("Search got faster. Tabs arrived.".into()),
                changes: vec![plain("Eject works again")],
                more: None,
                stats: None,
            }
        );
    }
}
