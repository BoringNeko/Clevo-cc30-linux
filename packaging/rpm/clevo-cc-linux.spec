# SPDX-License-Identifier: MIT OR Apache-2.0
#
# RPM spec for clevo-cc-linux. Builds the daemon, CLI and (if present) the UI,
# and ships the kernel driver as DKMS sources that are compiled per-kernel on
# install.
#
#   rpmbuild -bb packaging/rpm/clevo-cc-linux.spec
# or via packaging/build-packages.sh rpm

%define _build_id_links none
# No debuginfo subpackage: it is noise for an end-user package and rpmbuild
# would otherwise emit one by default.
%global debug_package %{nil}

# Whether to package the UI. build-packages.sh sets this based on whether the
# binary was built; default on for a plain rpmbuild.
%{!?with_ui:%global with_ui 1}

Name:           clevo-cc-linux
Version:        %{version}
Release:        1%{?dist}
Summary:        Clevo control center (fan and performance mode)

License:        MIT AND Apache-2.0 AND GPL-2.0-only
URL:            https://github.com/BoringNeko/Clevo-cc30-linux
Source0:        %{name}-%{version}.tar.gz

# Rust/cargo are expected to be present on the build host (rpmbuild cannot
# resolve a toolchain dependency across distributions). Runtime deps below.
Requires:       dbus
Requires:       polkit
Requires:       dkms
Requires:       kmod
%if %{with_ui}
# Tauri's tray-icon dlopens libappindicator at runtime, so rpmbuild's automatic
# ELF dependency scan cannot see it. Recommends keeps non-Fedora RPM distros
# installable while giving Fedora/Nobara a working system tray out of the box.
Recommends:     libayatana-appindicator-gtk3
%endif

%description
Privileged daemon and CLI for reading fan speed and controlling the fan and
performance modes of Clevo DCHU ACPI laptops, using the reverse-engineered _DSM
protocol. Reads are open to local users; writes are authorized through
PolicyKit. The kernel driver is built per-kernel through DKMS on install; the
graphical UI is included when built.

%prep
%autosetup -n %{name}-%{version}

%build
cargo build --release --locked -p clevod -p clevo-cc-cli

%install
install -Dm755 target/release/clevod   %{buildroot}%{_bindir}/clevod
install -Dm755 target/release/clevo-cc %{buildroot}%{_bindir}/clevo-cc
install -d %{buildroot}%{_sysconfdir}/clevo-cc
install -Dm644 packaging/dbus/org.clevo.CC.conf     %{buildroot}%{_sysconfdir}/dbus-1/system.d/org.clevo.CC.conf
install -Dm644 packaging/polkit/org.clevo.CC.policy %{buildroot}%{_datadir}/polkit-1/actions/org.clevo.CC.policy
install -Dm644 packaging/systemd/clevod.service     %{buildroot}/usr/lib/systemd/system/clevod.service
install -Dm644 packaging/udev/99-clevo-cc.rules     %{buildroot}/usr/lib/udev/rules.d/99-clevo-cc.rules
install -Dm644 packaging/man/clevod.8   %{buildroot}%{_mandir}/man8/clevod.8
install -Dm644 packaging/man/clevo-cc.1 %{buildroot}%{_mandir}/man1/clevo-cc.1

# Kernel driver sources for DKMS.
install -d %{buildroot}/usr/src/clevo-cc-%{version}
cp -a kernel/clevo-cc/. %{buildroot}/usr/src/clevo-cc-%{version}/
rm -f %{buildroot}/usr/src/clevo-cc-%{version}/*.ko \
      %{buildroot}/usr/src/clevo-cc-%{version}/*.o \
      %{buildroot}/usr/src/clevo-cc-%{version}/*.mod* \
      %{buildroot}/usr/src/clevo-cc-%{version}/Module.symvers \
      %{buildroot}/usr/src/clevo-cc-%{version}/modules.order
sed -i 's/@VERSION@/%{version}/g' %{buildroot}/usr/src/clevo-cc-%{version}/dkms.conf

# UI, when a prebuilt binary is present (build-packages.sh passes --with ui).
if [ -x ui/src-tauri/target/release/clevo-cc-ui ]; then
  install -Dm755 ui/src-tauri/target/release/clevo-cc-ui %{buildroot}%{_bindir}/clevo-cc-ui
  install -Dm644 packaging/desktop/org.clevo.cc.ui.desktop \
      %{buildroot}%{_datadir}/applications/org.clevo.cc.ui.desktop
  for s in 32x32 128x128 128x128@2x; do
    case "$s" in 32x32) px=32;; 128x128) px=128;; 128x128@2x) px=256;; esac
    if [ -f ui/src-tauri/icons/$s.png ]; then
      install -Dm644 ui/src-tauri/icons/$s.png \
          %{buildroot}%{_datadir}/icons/hicolor/${px}x${px}/apps/org.clevo.cc.ui.png
    fi
  done
fi

%post
getent group clevo-cc >/dev/null 2>&1 || groupadd -r clevo-cc >/dev/null 2>&1 || :
# Remove any older clevo-cc DKMS versions left behind by a previous release.
for d in /var/lib/dkms/clevo-cc/*; do
  [ -d "$d" ] && [ ! -L "$d" ] || continue
  old_ver="$(basename "$d")"
  [ "$old_ver" = "%{version}" ] && continue
  dkms remove -m clevo-cc -v "$old_ver" --all >/dev/null 2>&1 || :
done
# Build and install the module for the running kernel, if DKMS is present.
dkms add -m clevo-cc -v %{version} >/dev/null 2>&1 || :
if [ -d "/lib/modules/$(uname -r)/build" ]; then
  dkms build -m clevo-cc -v %{version} >/dev/null 2>&1 || :
  dkms install -m clevo-cc -v %{version} >/dev/null 2>&1 || :
  modprobe clevo-cc >/dev/null 2>&1 || :
fi
systemctl daemon-reload >/dev/null 2>&1 || :
busctl call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus ReloadConfig >/dev/null 2>&1 || :
/usr/bin/udevadm control --reload-rules >/dev/null 2>&1 || :
/usr/bin/udevadm trigger --subsystem-match=platform >/dev/null 2>&1 || :
systemctl try-restart clevod.service >/dev/null 2>&1 || :

%preun
if [ $1 -eq 0 ]; then
  systemctl disable --now clevod.service >/dev/null 2>&1 || :
  modprobe -r clevo-cc >/dev/null 2>&1 || :
  dkms remove -m clevo-cc -v %{version} --all >/dev/null 2>&1 || :
fi

%postun
systemctl daemon-reload >/dev/null 2>&1 || :
/usr/bin/udevadm control --reload-rules >/dev/null 2>&1 || :

%triggerin -- kernel
dkms add -m clevo-cc -v %{version} >/dev/null 2>&1 || :
dkms build -m clevo-cc -v %{version} >/dev/null 2>&1 || :
dkms install -m clevo-cc -v %{version} >/dev/null 2>&1 || :

%files
%license LICENSES/MIT.txt LICENSES/Apache-2.0.txt LICENSES/GPL-2.0.txt
%{_bindir}/clevod
%{_bindir}/clevo-cc
%if %{with_ui}
%{_bindir}/clevo-cc-ui
%endif
%dir %{_sysconfdir}/clevo-cc
%config(noreplace) %{_sysconfdir}/dbus-1/system.d/org.clevo.CC.conf
%{_datadir}/polkit-1/actions/org.clevo.CC.policy
/usr/lib/systemd/system/clevod.service
/usr/lib/udev/rules.d/99-clevo-cc.rules
%{_mandir}/man8/clevod.8*
%{_mandir}/man1/clevo-cc.1*
%if %{with_ui}
%{_datadir}/applications/org.clevo.cc.ui.desktop
%{_datadir}/icons/hicolor/*/apps/org.clevo.cc.ui.png
%endif
/usr/src/clevo-cc-%{version}

%changelog
* Sat Dec 19 2026 BoringNeko <noreply@github.com> - 0.2.7-1
- Fix deb/rpm UI runtime dependencies, tray Recommends, usr-merge paths, and DKMS KDIR/cleanup
- Fix clevod.service /etc/clevo-cc namespace setup and add kernel.lockdown MOK diagnostics

* Sun Dec 13 2026 BoringNeko <noreply@github.com> - 0.2.6-1
- Add global hotkeys with KDE native OSD and new-model DSDT porting guide
- Reorder tray submenu, add window-close selector, and show app version
- Fix UI animations, settings scrollbar, and Electron SIGTRAP on shutdown

* Sat Dec 12 2026 BoringNeko <noreply@github.com> - 0.2.5-1
- Add EC Mode 4 (Boost) performance mode, H2RAM readback, and resume replay
- Generalize fan_periods and graphics MUX probing across BIOS versions
- Fix DKMS KERNELRELEASE handling and cold-boot platform_profile reads

* Thu Nov 26 2026 BoringNeko <noreply@github.com> - 0.2.4-1
- Add GPU mode switching between discrete and hybrid modes on the overview page

* Wed Nov 25 2026 BoringNeko <noreply@github.com> - 0.2.3-1
- Fix the gpe6E ACPI interrupt storm caused by fan RPM polling

* Sun Oct 11 2026 BoringNeko <noreply@github.com> - 0.2.2-1
- Restore capabilities and profile listing through GCMD
- Add battery status, charge thresholds and desktop power modes
- Add tray-only UI login autostart and read-only doctor diagnostics

* Sun Oct 04 2026 BoringNeko <noreply@github.com> - 0.2.1-1
- Keep keyboard lighting to off/static and remove audio-driven animations
- Replace the keyboard drawing with a static color preview

* Sun Sep 27 2026 BoringNeko <noreply@github.com> - 0.2.0-1
- Persist fan mode, performance mode and custom fan curve across reboots
- Capture the real factory fan curve on a cold boot (restore-default source)
- Fix the installer: reload a stale module, rebuild an out-of-date UI, stop a
  running UI before replacing it

* Thu Sep 24 2026 BoringNeko <noreply@github.com> - 0.1.5-1
- Add hardware overview cards for CPU/GPU, memory, swap and disk usage
- Organize the UI into overview and fan pages with configurable transitions

* Wed Sep 23 2026 BoringNeko <noreply@github.com> - 0.1.4-1
- Add an optional Electron shell alongside Tauri 2
- Make the UI backend shell-agnostic (headless `--serve` HTTP bridge)
- Release the Electron renderer when the window is closed

* Wed Sep 23 2026 BoringNeko <noreply@github.com> - 0.1.3-1
- Add a `customize` fan mode
- Add a custom fan curve editor (command 14)
- Add temperature readings and the verified command-12 offsets

* Tue Sep 22 2026 BoringNeko <noreply@github.com> - 0.1.2-1
- Fix NVIDIA exit crash (core dump on every close) by moving Skia to CPU
- Close the window to the tray instead of quitting
- Refresh the tray performance-mode menu after a switch
- Fill a 16:10 window without black bands; raise the scale ceiling so 4K fills too

* Sun Sep 14 2025 BoringNeko <noreply@github.com> - 0.1.1-1
- Initial package.
