%define debug_package %{nil}

Name:           phlox
Version:        %{_phlox_version}
Release:        1%{?dist}
Summary:        Native local PHP development environment without Docker or containers
License:        MIT
URL:            https://github.com/phlox-dev/phlox

Requires:       gtk3
Requires:       libxcb
Requires:       libxkbcommon
Requires:       libxkbcommon-x11
Requires:       libwayland-client
Requires:       vulkan-loader
Requires:       fontconfig

%description
Phlox is a pure-Rust desktop application and CLI shim suite for running PHP
projects locally on Linux and macOS using native OS processes (Caddy, Apache
httpd, PHP-FPM, MySQL, MariaDB, and PostgreSQL) with zero container overhead.

%install
rm -rf %{buildroot}
install -Dm0755 "%{_phlox_bin_dir}/phlox" "%{buildroot}/usr/bin/phlox"
install -Dm0755 "%{_phlox_bin_dir}/phloxd" "%{buildroot}/usr/bin/phloxd"
install -Dm0755 "%{_phlox_bin_dir}/phlox-shim" "%{buildroot}/usr/bin/phlox-shim"
install -Dm0644 "%{_phlox_repo_root}/packaging/linux/phlox.desktop" "%{buildroot}/usr/share/applications/phlox.desktop"
install -Dm0644 "%{_phlox_repo_root}/packaging/linux/dev.phlox.Phlox.metainfo.xml" "%{buildroot}/usr/share/metainfo/dev.phlox.Phlox.metainfo.xml"
install -Dm0644 "%{_phlox_repo_root}/packaging/icons/phlox.png" "%{buildroot}/usr/share/icons/hicolor/512x512/apps/phlox.png"
install -Dm0644 "%{_phlox_repo_root}/packaging/icons/phlox.svg" "%{buildroot}/usr/share/icons/hicolor/scalable/apps/phlox.svg"

%files
/usr/bin/phlox
/usr/bin/phloxd
/usr/bin/phlox-shim
/usr/share/applications/phlox.desktop
/usr/share/metainfo/dev.phlox.Phlox.metainfo.xml
/usr/share/icons/hicolor/512x512/apps/phlox.png
/usr/share/icons/hicolor/scalable/apps/phlox.svg
