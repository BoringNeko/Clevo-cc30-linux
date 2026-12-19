#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# tests-packaging-meta.sh - offline regression checks for deb/rpm/DKMS
# packaging metadata and Makefile KDIR forwarding.
#
# Usage: scripts/tests-packaging-meta.sh

set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_PKG="$ROOT/packaging/build-packages.sh"
DEB_CONTROL="$ROOT/packaging/debian/control"
DEB_RULES="$ROOT/packaging/debian/rules"
RPM_SPEC="$ROOT/packaging/rpm/clevo-cc-linux.spec"
ARCH_PKGBUILD="$ROOT/packaging/arch/PKGBUILD"
SYSTEMD_UNIT="$ROOT/packaging/systemd/clevod.service"
DKMS_CONF="$ROOT/kernel/clevo-cc/dkms.conf"
KMOD_MAKE="$ROOT/kernel/clevo-cc/Makefile"

fail=0
pass() { printf '  ok   %s\n' "$1"; }
bad() { printf '  FAIL %s\n' "$1" >&2; fail=1; }

echo "packaging: deb/rpm/DKMS metadata regression checks"

# 1. clevo-cc-linux-ui .deb declares WebKitGTK/GTK3/libsoup3/cairo/gdk-pixbuf deps
#    and recommends libayatana-appindicator3 for the Tauri tray icon.
ui_block="$(awk '/# --- clevo-cc-linux-ui/,/^    else/' "$BUILD_PKG")"
for dep in \
    'libwebkit2gtk-4.1-0' \
    'libgtk-3-0t64 | libgtk-3-0' \
    'libsoup-3.0-0' \
    'libgdk-pixbuf-2.0-0' \
    'libcairo2' \
    'libayatana-appindicator3-1 | libappindicator3-1'; do
    if grep -Fq "$dep" <<<"$ui_block"; then
        pass "build-packages.sh UI deb declares: $dep"
    else
        bad "build-packages.sh UI deb missing: $dep"
    fi
done

if grep -Fq 'Recommends: libayatana-appindicator3-1 | libappindicator3-1' "$DEB_CONTROL"; then
    pass "debian/control UI package recommends appindicator"
else
    bad "debian/control UI package missing appindicator Recommends"
fi

# 2. deb packages install systemd unit and udev rule under /usr/lib (usr-merge clean).
for f in "$BUILD_PKG" "$DEB_RULES"; do
    base="${f#"$ROOT/"}"
    if grep -Fq '/usr/lib/systemd/system/clevod.service' "$f" \
        && grep -Fq '/usr/lib/udev/rules.d/99-clevo-cc.rules' "$f" \
        && ! grep -Fq '"/lib/systemd/system/' "$f" \
        && ! grep -Fq '"/lib/udev/rules.d/' "$f" \
        && ! grep -Fq 'clevo-cc-linux/lib/systemd/' "$f" \
        && ! grep -Fq 'clevo-cc-linux/lib/udev/' "$f"; then
        pass "$base uses /usr/lib for systemd and udev"
    else
        bad "$base still installs systemd or udev under legacy /lib"
    fi
done

# 3. dkms.conf forwards KDIR=${kernel_source_dir} without the deprecated CLEAN directive,
#    and kernel/clevo-cc/Makefile honours explicit KDIR while falling back when empty.
# shellcheck disable=SC2016
if grep -Fq 'MAKE[0]="make KDIR=${kernel_source_dir} KERNELRELEASE=${kernelver}"' "$DKMS_CONF" \
    && ! grep -q '^CLEAN=' "$DKMS_CONF"; then
    pass "dkms.conf forwards KDIR=\${kernel_source_dir} without deprecated CLEAN"
else
    bad "dkms.conf KDIR forwarding or CLEAN check failed"
fi

if command -v make >/dev/null 2>&1; then
    out_custom="$(make -n -f "$KMOD_MAKE" KDIR=/usr/src/kernels/7.3.9-test KERNELRELEASE=7.3.9-test all 2>&1)"
    if grep -Fq -- '-C /usr/src/kernels/7.3.9-test' <<<"$out_custom"; then
        pass "kernel Makefile honours explicit KDIR"
    else
        bad "kernel Makefile ignored explicit KDIR: $out_custom"
    fi

    out_empty="$(make -n -f "$KMOD_MAKE" KDIR= KERNELRELEASE=7.3.9-test all 2>&1)"
    if grep -Fq -- '-C /lib/modules/7.3.9-test/build' <<<"$out_empty"; then
        pass "kernel Makefile falls back to /lib/modules/<KERNELRELEASE>/build when KDIR is empty"
    else
        bad "kernel Makefile failed fallback on empty KDIR: $out_empty"
    fi

    out_clean="$(make -n -f "$KMOD_MAKE" KDIR=/usr/src/kernels/7.3.9-test KERNELRELEASE=7.3.9-test clean 2>&1)"
    if grep -Fq -- '-C /usr/src/kernels/7.3.9-test' <<<"$out_clean"; then
        pass "kernel Makefile clean honours explicit KDIR"
    else
        bad "kernel Makefile clean ignored explicit KDIR: $out_clean"
    fi
fi

# 4. RPM spec recommends libayatana-appindicator-gtk3 for UI and cleans DKMS on uninstall/upgrade.
if grep -Fq 'Recommends:     libayatana-appindicator-gtk3' "$RPM_SPEC"; then
    pass "RPM spec recommends libayatana-appindicator-gtk3 for UI tray"
else
    bad "RPM spec missing libayatana-appindicator-gtk3 Recommends"
fi

preun_block="$(awk '/^%preun/,/^%postun/' "$RPM_SPEC")"
if grep -Fq 'modprobe -r clevo-cc' <<<"$preun_block" \
    && grep -Fq 'dkms remove -m clevo-cc -v %{version} --all' <<<"$preun_block"; then
    pass "RPM spec %preun unloads module and removes DKMS registration on uninstall"
else
    bad "RPM spec %preun missing modprobe -r or dkms remove"
fi

post_block="$(awk '/^%post$/,/^%preun/' "$RPM_SPEC")"
# shellcheck disable=SC2016
if grep -Fq '/var/lib/dkms/clevo-cc/*' <<<"$post_block" \
    && grep -Fq 'dkms remove -m clevo-cc -v "$old_ver" --all' <<<"$post_block"; then
    pass "RPM spec %post cleans previous DKMS versions on upgrade"
else
    bad "RPM spec %post missing stale DKMS version cleanup"
fi

# 5. clevod.service auto-creates /etc/clevo-cc via ConfigurationDirectory (avoiding
#    226/NAMESPACE on fresh package installs) and waits for modprobe@clevo-cc.service.
if grep -q '^ConfigurationDirectory=clevo-cc$' "$SYSTEMD_UNIT" \
    && ! grep -q '^ReadWritePaths=/etc/clevo-cc$' "$SYSTEMD_UNIT"; then
    pass "clevod.service uses ConfigurationDirectory=clevo-cc"
else
    bad "clevod.service must use ConfigurationDirectory=clevo-cc instead of ReadWritePaths=/etc/clevo-cc"
fi

if grep -Eq '^After=.*modprobe@clevo-cc\.service' "$SYSTEMD_UNIT"; then
    pass "clevod.service orders After=modprobe@clevo-cc.service"
else
    bad "clevod.service missing After=modprobe@clevo-cc.service"
fi

# 6. All package formats create /etc/clevo-cc and deb/rpm post-install hooks
#    ensure the clevo-cc group exists and try-restart an active daemon.
# shellcheck disable=SC2016
if grep -Fq 'install -d "$root/etc/clevo-cc"' "$BUILD_PKG" \
    && grep -Fq 'install -d debian/clevo-cc-linux/etc/clevo-cc' "$DEB_RULES" \
    && grep -Fq 'install -d %{buildroot}%{_sysconfdir}/clevo-cc' "$RPM_SPEC" \
    && grep -Fq '%dir %{_sysconfdir}/clevo-cc' "$RPM_SPEC" \
    && grep -Fq 'install -d "${pkgdir}/etc/clevo-cc"' "$ARCH_PKGBUILD"; then
    pass "deb, rpm and Arch PKGBUILD all package /etc/clevo-cc"
else
    bad "one or more package definitions omit /etc/clevo-cc"
fi

deb_postinst="$(awk '/cat > "\$main\/DEBIAN\/postinst"/,/^EOF$/' "$BUILD_PKG")"
if grep -Fq 'groupadd -r clevo-cc' <<<"$deb_postinst" \
    && grep -Fq 'systemctl try-restart clevod.service' <<<"$deb_postinst" \
    && grep -Fq 'groupadd -r clevo-cc' <<<"$post_block" \
    && grep -Fq 'systemctl try-restart clevod.service' <<<"$post_block"; then
    pass "deb and rpm post-install create clevo-cc group and try-restart clevod"
else
    bad "deb or rpm post-install missing clevo-cc group creation or try-restart"
fi

if [[ "$fail" -eq 0 ]]; then
    echo "== packaging metadata checks PASSED"
else
    echo "== packaging metadata checks FAILED" >&2
fi
exit "$fail"
