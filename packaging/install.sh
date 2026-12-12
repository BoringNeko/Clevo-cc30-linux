#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# clevo-cc-linux installer.
#
# Installs, in order:
#   1. the kernel driver via DKMS (unless --no-driver),
#   2. the clevod daemon and the D-Bus policy + PolicyKit action,
#   3. the systemd unit,
#   4. the udev rule and the clevo-cc group (unless --no-udev),
#   5. optionally the desktop UI: --ui installs the Tauri 2 build, --electron
#      installs the Electron build (each needs its binary built first).
#
# Every step is reversible with packaging/uninstall.sh. Nothing is enabled or
# started unless --enable is passed, and nothing is written to hardware.
#
# Usage:
#   sudo packaging/install.sh [options]
#
# Options:
#   --prefix DIR     install prefix (default /usr)
#   --version VER    version string for DKMS (default from Cargo.toml)
#   --bin-dir DIR    install prebuilt clevod/clevo-cc from DIR instead of building
#   --no-driver      skip the kernel driver
#   --no-udev        skip the udev rule and group
#   --ui             install the Tauri 2 desktop UI (build it if missing or stale)
#   --electron       install the Electron desktop UI (build it if missing or stale)
#   --no-ui-build    with --ui/--electron, install an existing build without building
#   --enable         enable + start clevod after installing
#   --dry-run        print actions without changing anything
#   -h, --help       this help

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
readonly SCRIPT_DIR
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/.." && pwd)"
readonly REPO_ROOT

PREFIX="/usr"
VERSION=""
BIN_DIR=""
WITH_DRIVER=1
WITH_UDEV=1
WITH_UI=0
WITH_ELECTRON=0
UI_BUILD=1
ENABLE=0
DRY_RUN=0

readonly DESTDIR="${DESTDIR:-}"
readonly GROUP="clevo-cc"
readonly CONFIG_DIR="/etc/clevo-cc"
readonly UNIT_DIR="${PREFIX}/lib/systemd/system"
readonly DBUS_DIR="${PREFIX}/share/dbus-1/system.d"
readonly POLKIT_DIR="${PREFIX}/share/polkit-1/actions"
readonly UDEV_DIR="${PREFIX}/lib/udev/rules.d"
readonly MAN_DIR="${PREFIX}/share/man"
readonly APPS_DIR="${PREFIX}/share/applications"
readonly ICONS_DIR="${PREFIX}/share/icons/hicolor"

log()  { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33mwarning:\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

# Locate the Rust toolchain.
#
# Portable rules, no machine-specific paths:
#   1. respect CARGO_HOME / RUSTUP_HOME if the caller set them;
#   2. else, when run through sudo, use the invoking account (SUDO_USER) so the
#      build reuses that user's toolchain and target cache;
#   3. else use the current user's defaults.
# If none has a toolchain, the build step fails with instructions (or use
# --bin-dir to install prebuilt binaries).
if [[ -n "${CARGO_HOME:-}" ]]; then
    CARGO_HOME_DIR="$CARGO_HOME"
elif [[ -n "${SUDO_USER:-}" && "$SUDO_USER" != "root" ]]; then
    CARGO_HOME_DIR="$(getent passwd "$SUDO_USER" | cut -d: -f6)/.cargo"
else
    CARGO_HOME_DIR="${HOME}/.cargo"
fi

if [[ -n "${RUSTUP_HOME:-}" ]]; then
    RUSTUP_HOME_DIR="$RUSTUP_HOME"
elif [[ -n "${SUDO_USER:-}" && "$SUDO_USER" != "root" ]]; then
    RUSTUP_HOME_DIR="$(getent passwd "$SUDO_USER" | cut -d: -f6)/.rustup"
else
    RUSTUP_HOME_DIR="${HOME}/.rustup"
fi

# Stop a running desktop UI so its files can be replaced.
#
# `cp` cannot overwrite a binary that is currently executing: the write fails
# with ETXTBSY ("text file busy"), and the install aborts partway through the
# tree. Close the app instead of leaving a half-installed UI.
#
# For Electron/Chromium, never send SIGTERM directly to `--type=` helper
# processes (zygote, gpu-process, network utility, renderer) or auxiliary
# binaries (`chrome_crashpad_handler`, `resources/clevo-cc-ui`): killing the
# zygote/GPU while the main browser process is still tearing down causes
# Chromium to retry launching the GPU process 9 times and abort with
# `FATAL: GPU process isn't usable. Goodbye.` (SIGTRAP coredump). Signal only
# the main browser process(es) via `$signal_pattern` (filtering out `--type=`)
# and then wait for the whole tree matching `$pattern` to exit cleanly.
stop_running_ui() {
    local pattern="$1" label="$2" signal_pattern="${3:-$1}"
    if ! pgrep -f "$pattern" >/dev/null 2>&1; then
        return 0
    fi
    log "stopping the running $label so it can be replaced"

    local -a main_pids=()
    local line pid cmd
    while IFS= read -r line; do
        pid="${line%% *}"
        cmd="${line#* }"
        [[ "$pid" =~ ^[0-9]+$ ]] || continue
        [[ "$pid" -eq "$$" ]] && continue
        [[ "$cmd" == *"--type="* ]] && continue
        main_pids+=("$pid")
    done < <(pgrep -fa "$signal_pattern" 2>/dev/null || true)

    if (( ${#main_pids[@]} > 0 )); then
        kill -TERM "${main_pids[@]}" 2>/dev/null || true
    else
        pkill -f "$pattern" 2>/dev/null || true
    fi

    # Give the main process time to tear down renderer, GPU, zygote and backend.
    for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25; do
        pgrep -f "$pattern" >/dev/null 2>&1 || return 0
        sleep 0.2
    done
    warn "$label is still running; the copy may fail with 'text file busy'"
}

find_cargo() {
    if command -v cargo >/dev/null 2>&1; then
        command -v cargo
        return 0
    fi
    if [[ -x "${CARGO_HOME_DIR}/bin/cargo" ]]; then
        printf '%s\n' "${CARGO_HOME_DIR}/bin/cargo"
        return 0
    fi
    return 1
}

# Put the detected toolchain dir on PATH and export the standard Rust homes so
# cargo's own subprocesses (rustc, linkers, the rustup shim) resolve too.
if [[ -z "$(command -v cargo 2>/dev/null || true)" && -d "${CARGO_HOME_DIR}/bin" ]]; then
    PATH="${CARGO_HOME_DIR}/bin:${PATH}"
    export PATH
fi
[[ -d "$RUSTUP_HOME_DIR" ]] && export RUSTUP_HOME="$RUSTUP_HOME_DIR"
[[ -d "$CARGO_HOME_DIR" ]] && export CARGO_HOME="$CARGO_HOME_DIR"

run() {
    if (( DRY_RUN )); then
        printf '  [dry-run] %s\n' "$*"
    else
        "$@"
    fi
}

write_file() {
    # write_file <dest> ; content on stdin
    local dest="$1"
    if (( DRY_RUN )); then
        printf '  [dry-run] install file %s\n' "$dest"
        cat >/dev/null
        return
    fi
    local tmp
    tmp="$(mktemp)"
    cat >"$tmp"
    install -Dm644 "$tmp" "$dest"
    rm -f "$tmp"
}

usage() { sed -n '2,40p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; }

# Remove any existing clevo-cc DKMS registrations before adding the new version.
#
# Upgrading across versions (e.g. 0.2.4 -> 0.2.5) leaves the old version's
# unversioned `clevo-cc.ko.zst` under `/lib/modules/<kver>/updates/dkms/`,
# which causes `dkms install` to abort with "already installed (unversioned
# module)" and leaves stale versions behind to fail on future kernel upgrades.
#
# DKMS_SRC_ROOT is a test seam; production always uses /usr/src.
remove_existing_dkms_versions() {
    local target_version="$1"
    local src_root="${DKMS_SRC_ROOT:-/usr/src}"
    local versions old_ver

    # Handle both DKMS v3 (`clevo-cc/0.2.4, ...`) and v2 (`clevo-cc, 0.2.4, ...`).
    versions="$(dkms status -m clevo-cc 2>/dev/null \
        | sed -n -E 's|^clevo-cc[/,][[:space:]]*([^,:[[:space:]]+).*|\1|p' \
        | sort -u || true)"

    while IFS= read -r old_ver; do
        [[ -n "$old_ver" ]] || continue
        [[ "$old_ver" =~ ^[A-Za-z0-9._+-]+$ ]] || continue
        if [[ "$old_ver" != "$target_version" ]]; then
            log "removing previous DKMS version clevo-cc/${old_ver}"
        fi
        dkms remove -m clevo-cc -v "$old_ver" --all 2>/dev/null || true
        if [[ "$old_ver" != "$target_version" && -d "${src_root}/clevo-cc-${old_ver}" ]]; then
            rm -rf "${src_root:?}/clevo-cc-${old_ver}"
        fi
    done <<< "$versions"
}

# Reload the loaded clevo-cc module when it does not match the installed one.
#
# `modprobe` is a no-op for an already-loaded module, so an upgrade used to
# leave the old code in memory while the new .ko sat on disk. The sysfs
# attributes kept their old shape - `fan_curve` stayed read-only - and the
# resulting EACCES looked like a permissions bug rather than a stale module.
# Compare srcversions and reload on a mismatch. Best effort throughout.
#
# SYS_MODULE_DIR is a test seam; production always uses /sys/module.
reload_driver_if_stale() {
    local dir="${SYS_MODULE_DIR:-/sys/module}"
    [[ -e "${dir}/clevo_cc/srcversion" ]] || {
        # Not loaded: load it now if the firmware device is present.
        modprobe clevo-cc 2>/dev/null ||
            warn "clevo-cc built but not loaded (device absent or in use); it will load on reboot"
        return 0
    }

    local loaded installed now
    loaded="$(cat "${dir}/clevo_cc/srcversion" 2>/dev/null || true)"
    installed="$(modinfo -F srcversion clevo-cc 2>/dev/null || true)"
    [[ -n "$loaded" && -n "$installed" && "$loaded" != "$installed" ]] || return 0

    warn "clevo-cc is loaded from an older build (${loaded} != ${installed}); reloading"
    if rmmod clevo_cc 2>/dev/null && modprobe clevo-cc 2>/dev/null; then
        now="$(cat "${dir}/clevo_cc/srcversion" 2>/dev/null || true)"
        if [[ "$now" == "$installed" ]]; then
            log "reloaded clevo-cc (srcversion ${now})"
        else
            warn "reloaded clevo-cc but srcversion is ${now}, expected ${installed}"
        fi
    else
        warn "could not reload clevo-cc (in use?); run: sudo rmmod clevo_cc && sudo modprobe clevo-cc"
    fi
}

while (( $# )); do
    case "$1" in
        --prefix)     PREFIX="$2"; shift 2 ;;
        --version)    VERSION="$2"; shift 2 ;;
        --bin-dir)    BIN_DIR="$2"; shift 2 ;;
        --no-driver)  WITH_DRIVER=0; shift ;;
        --no-udev)    WITH_UDEV=0; shift ;;
        --ui)         WITH_UI=1; shift ;;
        --electron)   WITH_ELECTRON=1; shift ;;
        --no-ui-build) UI_BUILD=0; shift ;;
        --enable)     ENABLE=1; shift ;;
        --dry-run)    DRY_RUN=1; shift ;;
        -h|--help)    usage; exit 0 ;;
        *)            die "unknown option: $1 (try --help)" ;;
    esac
done

[[ $EUID -eq 0 || $DRY_RUN -eq 1 ]] || die "must run as root (or use --dry-run)"

# Resolve the version from the workspace Cargo.toml when not given.
if [[ -z "$VERSION" ]]; then
    VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "${REPO_ROOT}/Cargo.toml" | head -n1)"
fi
[[ -n "$VERSION" ]] || die "could not determine version; pass --version"

log "clevo-cc-linux ${VERSION} -> prefix ${PREFIX}${DESTDIR:+ (DESTDIR=$DESTDIR)}"

# --- 1. kernel driver (DKMS) -------------------------------------------------
if (( WITH_DRIVER )); then
    if ! command -v dkms >/dev/null 2>&1; then
        warn "dkms not found; install it or re-run with --no-driver"
    else
        # `dkms build` without `-k` targets the *running* kernel. After a kernel
        # upgrade the old module tree (and its headers) is gone, so the build
        # fails with a bare "headers cannot be found" error that says nothing
        # about the real cause: the machine is still on the previous kernel.
        # Explain it before dkms does.
        if (( ! DRY_RUN )); then
            running_rel="$(uname -r)"
            if [[ ! -e "/lib/modules/${running_rel}/build/Makefile" &&
                  ! -e "/lib/modules/${running_rel}/source/Makefile" ]]; then
                warn "no kernel headers for the running kernel ${running_rel}"
                warn "  dkms builds for the running kernel and will fail"
                newest_rel="$(find /lib/modules -mindepth 1 -maxdepth 1 -type d -printf '%f\n' 2>/dev/null | sort -V | tail -n1)"
                if [[ -n "$newest_rel" && "$newest_rel" != "$running_rel" ]]; then
                    warn "  a newer kernel is installed (${newest_rel}); reboot into it and re-run"
                else
                    warn "  install the matching headers package (e.g. linux-headers)"
                fi
            fi
        fi

        log "installing the kernel driver via DKMS"
        src="/usr/src/clevo-cc-${VERSION}"
        run install -d "${DESTDIR}${src}"
        if (( DRY_RUN )); then
            printf '  [dry-run] copy kernel/clevo-cc -> %s and substitute @VERSION@\n' "${src}"
        else
            cp -a "${REPO_ROOT}/kernel/clevo-cc/." "${src}/"
            rm -f "${src}/clevo-cc.ko" "${src}/"*.o "${src}/"*.mod* \
                  "${src}/Module.symvers" "${src}/modules.order"
            sed -i "s/@VERSION@/${VERSION}/g" "${src}/dkms.conf"
            if [[ -z "$DESTDIR" ]]; then
                remove_existing_dkms_versions "${VERSION}"
            else
                dkms remove -m clevo-cc -v "${VERSION}" --all 2>/dev/null || true
            fi
            dkms add -m clevo-cc -v "${VERSION}"
            dkms build -m clevo-cc -v "${VERSION}"
            dkms install --force -m clevo-cc -v "${VERSION}"

            # Make the running module match the one just installed.
            if [[ -z "$DESTDIR" ]]; then
                reload_driver_if_stale
            fi
        fi
    fi
fi

# --- 2. daemon + CLI ---------------------------------------------------------
if [[ -n "$BIN_DIR" ]]; then
    log "using prebuilt binaries from ${BIN_DIR}"
    daemon_bin="${BIN_DIR}/clevod"
    cli_bin="${BIN_DIR}/clevo-cc"
    if (( ! DRY_RUN )); then
        [[ -f "$daemon_bin" && -f "$cli_bin" ]] || die "no clevod/clevo-cc in --bin-dir ${BIN_DIR}"
    fi
else
    log "building the daemon and CLI"
    if (( DRY_RUN )); then
        printf '  [dry-run] cargo build --release -p clevod -p clevo-cc-cli\n'
    else
        cargo_bin="$(find_cargo)" || die \
            "cargo not found. Install Rust, build first (cargo build --release -p clevod -p clevo-cc-cli), or pass --bin-dir DIR"
        build_cmd=("$cargo_bin" build --release --manifest-path "${REPO_ROOT}/Cargo.toml"
                   -p clevod -p clevo-cc-cli)
        # Under sudo, build as the invoking account so the toolchain, target
        # cache and file ownership are the user's, then install as root.
        if [[ -n "${SUDO_USER:-}" && "$SUDO_USER" != "root" ]]; then
            sudo -u "$SUDO_USER" \
                env CARGO_HOME="$CARGO_HOME_DIR" RUSTUP_HOME="$RUSTUP_HOME_DIR" \
                    PATH="${CARGO_HOME_DIR}/bin:${PATH}" \
                "${build_cmd[@]}" \
                || die "build failed"
        else
            "${build_cmd[@]}" || die "build failed"
        fi
    fi
    daemon_bin="${REPO_ROOT}/target/release/clevod"
    cli_bin="${REPO_ROOT}/target/release/clevo-cc"
    if (( ! DRY_RUN )); then
        [[ -x "$daemon_bin" ]] || die "clevod was not built"
        [[ -x "$cli_bin" ]] || die "clevo-cc was not built"
    fi
fi
log "installing ${PREFIX}/bin/clevod and ${PREFIX}/bin/clevo-cc"
run install -Dm755 "$daemon_bin" "${DESTDIR}${PREFIX}/bin/clevod"
run install -Dm755 "$cli_bin" "${DESTDIR}${PREFIX}/bin/clevo-cc"

# --- 3. D-Bus policy + PolicyKit action -------------------------------------
log "installing D-Bus policy and PolicyKit actions"
write_file "${DESTDIR}${DBUS_DIR}/org.clevo.CC.conf"   < "${SCRIPT_DIR}/dbus/org.clevo.CC.conf"
write_file "${DESTDIR}${POLKIT_DIR}/org.clevo.CC.policy" < "${SCRIPT_DIR}/polkit/org.clevo.CC.policy"

# --- 4. config directory -----------------------------------------------------
log "preparing ${CONFIG_DIR}"
run install -d "${DESTDIR}${CONFIG_DIR}"
if [[ ! -e "${DESTDIR}${CONFIG_DIR}/clevod.toml" ]]; then
    if (( DRY_RUN )); then
        printf '  [dry-run] create default %s/clevod.toml\n' "${CONFIG_DIR}"
    else
        # The daemon rewrites this with schema metadata on first save.
        printf '# clevo-cc daemon configuration. Managed by clevod.\n' \
            > "${DESTDIR}${CONFIG_DIR}/clevod.toml"
    fi
fi

# --- 5. systemd unit ---------------------------------------------------------
log "installing the systemd unit"
write_file "${DESTDIR}${UNIT_DIR}/clevod.service" < "${SCRIPT_DIR}/systemd/clevod.service"
if (( DRY_RUN )); then
    printf '  [dry-run] systemctl daemon-reload\n'
elif command -v systemctl >/dev/null 2>&1; then
    systemctl daemon-reload || true
fi

# --- 5.5 man pages -----------------------------------------------------------
log "installing man pages"
if (( DRY_RUN )); then
    printf '  [dry-run] install man pages into %s\n' "${MAN_DIR}"
else
    install -Dm644 "${SCRIPT_DIR}/man/clevod.8"   "${DESTDIR}${MAN_DIR}/man8/clevod.8"
    install -Dm644 "${SCRIPT_DIR}/man/clevo-cc.1" "${DESTDIR}${MAN_DIR}/man1/clevo-cc.1"
    if command -v mandb >/dev/null 2>&1; then
        mandb -q "${DESTDIR}${MAN_DIR}" 2>/dev/null || true
    fi
fi

# --- 6. udev rule + group ----------------------------------------------------
if (( WITH_UDEV )); then
    log "installing the udev rule and the ${GROUP} group"
    if (( DRY_RUN )); then
        printf '  [dry-run] groupadd -r %s (if missing)\n' "$GROUP"
        printf '  [dry-run] install udev rule\n'
    else
        getent group "$GROUP" >/dev/null || groupadd -r "$GROUP"
        install -Dm644 "${SCRIPT_DIR}/udev/99-clevo-cc.rules" \
            "${DESTDIR}${UDEV_DIR}/99-clevo-cc.rules"
        if command -v udevadm >/dev/null 2>&1; then
            udevadm control --reload-rules || true
            udevadm trigger --subsystem-match=platform || true
        fi
        printf '  to allow direct sysfs access, add your user to the group:\n'
        # shellcheck disable=SC2016  # $USER is shown literally for the user to run
        printf '    sudo usermod -aG %s "$USER"   (then log in again)\n' "$GROUP"
    fi
fi

# --- 7. optional UI ----------------------------------------------------------
#
# Two independent shells can be installed: the Tauri 2 build (`--ui`) and the
# Electron build (`--electron`). They install to different binary names and
# desktop files so both can coexist; each reuses the same daemon over D-Bus.

# Install one of the Tauri-shipped PNGs as an app icon at the right pixel size.
install_hicolor_icons() {
    local icon_name="$1"
    for size in 32x32 128x128 128x128@2x; do
        local src_icon="${REPO_ROOT}/ui/src-tauri/icons/${size}.png"
        [[ -f "$src_icon" ]] || continue
        local px
        case "$size" in
            32x32)      px=32 ;;
            128x128)    px=128 ;;
            128x128@2x) px=256 ;;
        esac
        run install -Dm644 "$src_icon" \
            "${DESTDIR}${ICONS_DIR}/${px}x${px}/apps/${icon_name}.png"
    done
}

refresh_desktop_caches() {
    if (( ! DRY_RUN )) && command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database "${DESTDIR}${APPS_DIR}" 2>/dev/null || true
    fi
    if (( ! DRY_RUN )) && command -v gtk-update-icon-cache >/dev/null 2>&1; then
        gtk-update-icon-cache -qtf "${DESTDIR}${ICONS_DIR}" 2>/dev/null || true
    fi
}

# Run pnpm in ui/ as the invoking account under sudo (so the pnpm store and
# node_modules stay the user's), like the Rust build above.
ui_pnpm() {
    local pnpm_bin
    pnpm_bin="$(command -v pnpm || true)"
    [[ -n "$pnpm_bin" ]] || die "pnpm not found; install it or build the UI yourself (cd ui && pnpm tauri build)"
    local pnpm_dir
    pnpm_dir="$(dirname "$pnpm_bin")"
    if [[ -n "${SUDO_USER:-}" && "$SUDO_USER" != "root" ]]; then
        sudo -u "$SUDO_USER" \
            env CARGO_HOME="${CARGO_HOME_DIR:-}" RUSTUP_HOME="${RUSTUP_HOME_DIR:-}" \
                PATH="${CARGO_HOME_DIR}/bin:${pnpm_dir}:${PATH}" \
            sh -c "cd '${REPO_ROOT}/ui' && $*"
    else
        ( cd "${REPO_ROOT}/ui" && PATH="${pnpm_dir}:${PATH}" bash -c "$*" )
    fi
}

install_tauri_ui() {
    local ui_bin="${REPO_ROOT}/ui/src-tauri/target/release/clevo-cc-ui"
    if [[ "$UI_BUILD" != "1" ]]; then
        :
    elif (( DRY_RUN )); then
        printf '  [dry-run] pnpm install && pnpm tauri build (in ui/)\n'
    else
        # Rebuild when the binary is absent or older than its sources, so a
        # backend/frontend change is not silently skipped (the old `! -x` guard
        # reused a stale binary forever).
        local ui_stale=0
        if [[ ! -x "$ui_bin" ]]; then
            ui_stale=1
        elif [[ -n "$(find "${REPO_ROOT}/ui/src" "${REPO_ROOT}/ui/src-tauri/src" \
                         "${REPO_ROOT}/ui/src-tauri/Cargo.toml" \
                         -newer "$ui_bin" -print -quit 2>/dev/null)" ]]; then
            ui_stale=1
        fi
        if (( ui_stale )); then
            log "building the Tauri desktop UI (pnpm tauri build)"
            ui_pnpm "pnpm install --frozen-lockfile && pnpm tauri build --no-bundle" \
                || die "Tauri UI build failed"
        fi
    fi
    if [[ ! -x "$ui_bin" && "$DRY_RUN" -eq 0 ]]; then
        warn "Tauri UI binary not found at $ui_bin; build it with: cd ui && pnpm tauri build"
        return
    fi
    log "installing the Tauri desktop UI"
    if (( ! DRY_RUN )); then
        # Anchored so it does not also match `clevo-cc-ui-electron`.
        stop_running_ui "${PREFIX}/bin/clevo-cc-ui( |$)" "Tauri UI"
    fi
    run install -Dm755 "$ui_bin" "${DESTDIR}${PREFIX}/bin/clevo-cc-ui"
    run install -Dm644 "${SCRIPT_DIR}/desktop/org.clevo.cc.ui.desktop" \
        "${DESTDIR}${APPS_DIR}/org.clevo.cc.ui.desktop"
    install_hicolor_icons "org.clevo.cc.ui"
    refresh_desktop_caches
}

install_electron_ui() {
    # The Electron build needs (a) the headless backend, (b) the frontend dist,
    # (c) the Electron app itself. `pnpm electron:build` produces an AppImage,
    # deb and rpm under ui/release/; here we only need a runnable app tree, so we
    # build the backend + dist and install the `--no-bundle` unpacked app.
    local backend="${REPO_ROOT}/ui/src-tauri/target/electron/release/clevo-cc-ui"
    local unpacked="${REPO_ROOT}/ui/release/linux-unpacked"

    if [[ "$UI_BUILD" == "1" && "$DRY_RUN" -eq 0 ]]; then
        # Rebuild when the binary is absent or older than its sources. The old
        # `! -x` guard meant a stale binary was reused forever, so a change to
        # the backend never reached the installed app.
        local backend_stale=0
        if [[ ! -x "$backend" ]]; then
            backend_stale=1
        elif [[ -n "$(find "${REPO_ROOT}/ui/src-tauri/src" "${REPO_ROOT}/ui/src-tauri/Cargo.toml" \
                         -newer "$backend" -print -quit 2>/dev/null)" ]]; then
            backend_stale=1
        fi
        if (( backend_stale )); then
            log "building the headless Electron backend"
            local cargo_bin
            cargo_bin="$(find_cargo)" || die "cargo not found; build ui/src-tauri first"
            if [[ -n "${SUDO_USER:-}" && "$SUDO_USER" != "root" ]]; then
                sudo -u "$SUDO_USER" \
                    env CARGO_HOME="${CARGO_HOME_DIR:-}" RUSTUP_HOME="${RUSTUP_HOME_DIR:-}" \
                        PATH="${CARGO_HOME_DIR}/bin:${PATH}" \
                    sh -c "cd '${REPO_ROOT}/ui/src-tauri' && CARGO_TARGET_DIR=target/electron '${cargo_bin}' build --release --locked --no-default-features" \
                    || die "Electron backend build failed"
            else
                ( cd "${REPO_ROOT}/ui/src-tauri" \
                    && CARGO_TARGET_DIR=target/electron "$cargo_bin" build --release --locked --no-default-features ) \
                    || die "Electron backend build failed"
            fi
        fi
    fi

    # Decide whether the unpacked app must be (re)built.
    #
    # The old guard only built when the directory was missing, so once a tree
    # existed a UI change never reached the installation - it silently shipped a
    # stale frontend. What matters is whether the packed app is older than its
    # inputs, not whether the directory exists.
    local unpacked_stale=0 stale_reason=""
    local packed="$unpacked/resources/app.asar"
    if [[ ! -d "$unpacked" ]]; then
        unpacked_stale=1
        stale_reason="missing"
    elif [[ ! -f "$packed" ]]; then
        unpacked_stale=1
        stale_reason="no packed app.asar"
    else
        stale_reason="$(find "${REPO_ROOT}/ui/src" "${REPO_ROOT}/ui/electron" \
                              "${REPO_ROOT}/ui/index.html" "${REPO_ROOT}/ui/package.json" \
                              "$backend" \
                              -newer "$packed" -print -quit 2>/dev/null || true)"
        if [[ -n "$stale_reason" ]]; then
            unpacked_stale=1
        fi
    fi

    if [[ "$UI_BUILD" == "1" ]]; then
        if (( DRY_RUN )); then
            printf '  [dry-run] pnpm install && pnpm build && electron-builder --dir (in ui/)\n'
        elif (( unpacked_stale )); then
            log "building the Electron app (${stale_reason})"
            # electron-builder takes the headless backend from
            # src-tauri/target/electron/release/ (see ui/package.json
            # extraResources). That path is exclusive to the no-Tauri build, so
            # it cannot collide with the Tauri binary in target/release/.
            ui_pnpm "pnpm install --frozen-lockfile && pnpm build && pnpm exec electron-builder --linux dir" \
                || die "Electron build failed"
        else
            log "reusing the existing Electron build (up to date)"
        fi
    fi

    if [[ ! -d "$unpacked" && "$DRY_RUN" -eq 0 ]]; then
        warn "Electron app not found at $unpacked; build it with: cd ui && pnpm electron:build"
        return
    fi
    log "installing the Electron desktop UI"
    if (( ! DRY_RUN )); then
        # A running Electron app holds its own executable open; signal only the
        # main browser process (never --type= zygote/GPU children) and wait for
        # the whole installed tree (including crashpad and backend) to exit.
        stop_running_ui \
            "${PREFIX}/lib/clevo-cc-ui-electron/" \
            "Electron UI" \
            "${PREFIX}/lib/clevo-cc-ui-electron/clevo-cc-ui-electron( |$)"
    fi
    # The unpacked app tree goes under lib/; a tiny launcher in bin/ starts it.
    run install -d "${DESTDIR}${PREFIX}/lib/clevo-cc-ui-electron"
    if (( DRY_RUN )); then
        printf '  [dry-run] copy %s -> %s\n' "$unpacked" "${PREFIX}/lib/clevo-cc-ui-electron"
    else
        # `--remove-destination` unlinks each target before writing, so a binary
        # that is somehow still mapped does not fail the whole tree (plain `cp`
        # would); it also guarantees the copy replaces rather than overwrites in
        # place.
        cp -a --remove-destination "$unpacked/." "${DESTDIR}${PREFIX}/lib/clevo-cc-ui-electron/"
    fi
    write_file "${DESTDIR}${PREFIX}/bin/clevo-cc-ui-electron" <<EOF
#!/bin/sh
# Launcher for the Electron build of the Clevo control center.
exec "${PREFIX}/lib/clevo-cc-ui-electron/clevo-cc-ui-electron" "\$@"
EOF
    run chmod 0755 "${DESTDIR}${PREFIX}/bin/clevo-cc-ui-electron"
    run install -Dm644 "${SCRIPT_DIR}/desktop/org.clevo.cc.ui.electron.desktop" \
        "${DESTDIR}${APPS_DIR}/org.clevo.cc.ui.electron.desktop"
    install_hicolor_icons "org.clevo.cc.ui.electron"
    refresh_desktop_caches
}

if (( WITH_UI )); then
    install_tauri_ui
fi

if (( WITH_ELECTRON )); then
    install_electron_ui
fi

# --- 8. activate / restart -----------------------------------------------
#
# Two separate concerns, deliberately not sharing a flag:
#
#   --enable      whether the unit should start at boot
#   restart       whether a *running* daemon is switched to the new binary
#
# The second is not optional. `systemctl enable --now` starts a stopped unit but
# leaves a running one untouched, so installing over a live daemon would keep the
# old process serving until the next boot - and the symptom is an error that
# points at the source rather than at the stale process (a new D-Bus property
# reading as "Unknown property", a newly supported mode rejected as
# unsupported). It has cost real time twice; it must not depend on --enable.
if command -v systemctl >/dev/null 2>&1; then
    running=0
    if systemctl is-active --quiet clevod.service; then
        running=1
    fi

    if (( DRY_RUN )); then
        if (( running )); then
            printf '  [dry-run] systemctl restart clevod.service\n'
        elif (( ENABLE )); then
            printf '  [dry-run] systemctl enable --now clevod.service\n'
        fi
    else
        if (( running )); then
            log "restarting clevod to pick up the new binary"
            systemctl restart clevod.service
        elif (( ENABLE )); then
            systemctl enable --now clevod.service
        fi
    fi
elif (( ENABLE )); then
    warn "systemctl not found; start the daemon manually"
fi

echo
log "done."
cat <<EOF

Next steps:
  - start now:            sudo systemctl enable --now clevod
  - check:                systemctl status clevod
  - CLI through the bus:  clevo-cc --transport dbus fan status
  - graphical UI:         run the clevo-cc-ui binary
  - uninstall everything: sudo packaging/uninstall.sh
EOF
