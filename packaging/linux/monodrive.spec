# scripts/release-linux builds the .rpm from this, around the files it has
# already staged: rpmbuild packs them as they are, unstripped, as the tarball
# has them.
%global debug_package %{nil}
%global __os_install_post %{nil}
%global _build_id_links none

Name: monodrive
Version: %{rpm_version}
Release: 1
Summary: Fast file manager with whole-disk search
License: MIT
URL: https://monodrive.app
# The ELF's own libraries are found by rpmbuild; these are the ones it opens
# while it runs.
Requires: libEGL.so.1()(64bit)
Requires: libvulkan.so.1()(64bit)
Requires: libwayland-client.so.0()(64bit)
Requires: libwayland-egl.so.1()(64bit)
Requires: glib2
Requires: hicolor-icon-theme
Requires: xdg-utils
Recommends: mesa-vulkan-drivers
Recommends: ffmpegthumbnailer
Recommends: mpv-libs
Recommends: wl-clipboard
Suggests: git
Suggests: openssh-clients

%description
Monodrive finds any file on your disk by name in about a millisecond, and
runs an MCP server so coding agents search the same index.

%install
cp -a %{root}/. %{buildroot}/

%files
%license /usr/share/licenses/monodrive/LICENSE
/usr/bin/monodrive
/usr/share/applications/monodrive.desktop
/usr/share/icons/hicolor/512x512/apps/monodrive.png
/usr/share/icons/hicolor/512x512@2/apps/monodrive.png
