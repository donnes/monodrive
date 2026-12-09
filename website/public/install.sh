#!/bin/sh
# Installs Monodrive on Linux for this user, from a release on GitHub:
#
#   curl -fsSL https://monodrive.app/install.sh | sh
#
# Running it again updates Monodrive. Options go after `sh -s --`:
#
#   --nightly          the newest release, nightlies included
#   --version <ver>    one release, like 0.1.0 or 0.1.0-nightly.20261209.217
#   --uninstall        removes Monodrive
#
# It checks the tarball against the release's checksum, then runs the tarball's
# own install, which puts Monodrive in ~/.local without root. PREFIX and
# XDG_DATA_HOME move it.
#
# Everything runs from main, at the end, so a download cut short runs nothing.

set -eu

repo=donnes/monodrive
command="curl -fsSL https://monodrive.app/install.sh | sh"

fail() {
  echo "install.sh: $*" >&2
  exit 1
}

# The lookups skip GitHub's API, which allows 60 an hour per address.
newest_release() {
  curl -fsSL "https://github.com/$repo/releases.atom" 2>/dev/null |
    grep -o '/releases/tag/v[^"<]*' | head -n 1 | sed 's|.*/tag/v||'
}

sha256() {
  if command -v sha256sum >/dev/null; then
    sha256sum "$1" | cut -d " " -f 1
  elif command -v shasum >/dev/null; then
    shasum -a 256 "$1" | cut -d " " -f 1
  else
    fail "needs sha256sum or shasum to check the download."
  fi
}

main() {
  channel=stable
  version=
  pinned=false
  uninstall=false
  while [ $# -gt 0 ]; do
    case $1 in
      --nightly) channel=nightly ;;
      --version)
        [ $# -ge 2 ] || fail "--version needs a version, like 0.1.0."
        version=${2#v}
        pinned=true
        shift
        ;;
      --uninstall) uninstall=true ;;
      *) fail "unknown option $1. Use --nightly, --version <version> or --uninstall." ;;
    esac
    shift
  done

  case $(uname -s) in
    Linux) ;;
    Darwin) fail "this installs Monodrive on Linux. For macOS, download the .dmg from https://monodrive.app/download." ;;
    *) fail "Monodrive runs on Linux and macOS, not $(uname -s)." ;;
  esac
  case $(uname -m) in
    x86_64 | amd64) arch=x86_64 ;;
    aarch64 | arm64) arch=aarch64 ;;
    *) fail "Monodrive is built for x86_64 and ARM64 Linux, not $(uname -m)." ;;
  esac
  command -v curl >/dev/null || fail "needs curl."
  command -v bash >/dev/null || fail "needs bash to run Monodrive's installer."

  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  trap 'exit 130' INT TERM

  if [ "$uninstall" = true ]; then
    curl -fsSL -o "$tmp/install" "https://raw.githubusercontent.com/$repo/main/packaging/linux/install" ||
      fail "couldn't download Monodrive's uninstaller."
    bash "$tmp/install" --uninstall
    return
  fi

  if [ -z "$version" ]; then
    if [ "$channel" = stable ]; then
      latest=$(curl -fsSI "https://github.com/$repo/releases/latest") ||
        fail "couldn't reach GitHub. Check your connection, or pass --version."
      version=$(printf '%s\n' "$latest" | sed -n 's|^[Ll]ocation: .*/releases/tag/v\([^[:space:]]*\).*|\1|p')
      # GitHub sends this to the list of releases until there's a stable one.
      [ -n "$version" ] || channel=nightly
    fi
    if [ "$channel" = nightly ]; then
      version=$(newest_release)
    fi
    [ -n "$version" ] || fail "couldn't find Monodrive's newest release on GitHub. Check your connection, or pass --version."
  fi

  bin=${PREFIX:-$HOME/.local}/bin/monodrive
  installed=$("$bin" --version 2>/dev/null || true)
  if [ "$installed" = "Monodrive $version" ]; then
    echo "Monodrive $version is already installed at $bin."
    return
  fi

  name=Monodrive-$version-$arch-linux
  url=https://github.com/$repo/releases/download/v$version/$name.tar.gz
  echo "Downloading Monodrive $version for $arch..."
  curl -fL --progress-bar -o "$tmp/$name.tar.gz" "$url" || fail "couldn't download $url."
  curl -fsSL -o "$tmp/$name.tar.gz.sha256" "$url.sha256" || fail "couldn't download $url.sha256."
  expected=$(cut -d " " -f 1 "$tmp/$name.tar.gz.sha256")
  actual=$(sha256 "$tmp/$name.tar.gz")
  [ "$actual" = "$expected" ] || fail "the download's checksum is $actual, but the release says $expected. Nothing was installed."
  echo "Checksum verified."

  tar -xzf "$tmp/$name.tar.gz" -C "$tmp"
  bash "$tmp/$name/install" || fail "Monodrive's installer failed."
  "$bin" --version >/dev/null 2>&1 ||
    fail "Monodrive is installed at $bin but can't start: install the library named above with your package manager."

  if [ -n "$installed" ]; then
    echo "Replaced $installed. Quit and reopen Monodrive if it's running."
  fi
  echo
  echo "Open Monodrive from your apps, or run monodrive in a terminal."
  dir=$(dirname "$bin")
  case :$PATH: in
    *":$dir:"*) ;;
    *)
      case $dir in "$HOME"/*) dir=\~/"${dir#"$HOME"/}" ;; esac
      echo "$dir isn't on your PATH yet; log out and back in, or add it to your shell's profile."
      ;;
  esac
  if [ "$pinned" = true ]; then
    echo "To update to the newest release: $command"
  else
    echo "To update, run the same command again."
  fi
  echo "To uninstall: $command -s -- --uninstall"
}

main "$@"
