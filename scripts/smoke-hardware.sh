#!/usr/bin/env bash
#
# smoke-hardware.sh - non-destructive real-machine regression smoke check.
#
# Chains the read-only live checks across daemon, CLI, kernel sysfs and
# optional UI teardown into one repeatable command. Never writes hardware
# settings unless `--allow-writes` is passed explicitly.
#
# Usage:
#   scripts/smoke-hardware.sh                     # read-only smoke checks
#   scripts/smoke-hardware.sh --bin target/release/clevo-cc
#   scripts/smoke-hardware.sh --with-ui           # also run WebKit teardown check
#   scripts/smoke-hardware.sh --allow-writes      # also run reversible curve-test.sh (needs sudo)

set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CLI=""
WITH_UI=0
ALLOW_WRITES=0

while [ $# -gt 0 ]; do
    case "$1" in
        --bin)          CLI="${2:?missing path for --bin}"; shift 2 ;;
        --with-ui)      WITH_UI=1; shift ;;
        --allow-writes) ALLOW_WRITES=1; shift ;;
        -h|--help)      sed -n '2,16p' "$0"; exit 0 ;;
        *)              echo "unknown option: $1" >&2; exit 2 ;;
    esac
done

if [ -z "$CLI" ]; then
    if [ -x "$ROOT/target/release/clevo-cc" ]; then
        CLI="$ROOT/target/release/clevo-cc"
    elif command -v clevo-cc >/dev/null 2>&1; then
        CLI="$(command -v clevo-cc)"
    else
        echo "error: clevo-cc binary not found; build with 'cargo build --release -p clevo-cc-cli' or pass --bin" >&2
        exit 1
    fi
fi

PLATFORM="${CLEVO_PLATFORM:-/sys/devices/platform/CLV0001:00}"
FAILED=0

step() {
    echo
    echo "=============================================================="
    echo "== $*"
    echo "=============================================================="
}

try() {
    if "$@"; then
        echo "-- OK: $*"
    else
        echo "!! FAILED: $*" >&2
        FAILED=1
    fi
}

step "CLI: doctor (read-only over D-Bus)"
try "$CLI" --transport dbus doctor

step "CLI: fan status, capabilities and profile list"
try "$CLI" --transport dbus fan status
try "$CLI" --transport dbus profile list

step "CLI: power status (batteries, FlexiCharger, platform_profile)"
try "$CLI" --transport dbus power status

step "CLI: graphics MUX status"
if "$CLI" --transport dbus mux status; then
    echo "-- OK: mux status"
else
    echo "-- note: graphics MUX unavailable or unsupported on this machine"
fi

step "Kernel sysfs optional read-only interfaces"
for attr in fan_periods ec_perf_reg mux_status flexicharger platform_profile_available; do
    if [ -r "$PLATFORM/$attr" ]; then
        printf '%-28s ' "$attr:"
        tr '\n' ' ' < "$PLATFORM/$attr"
        echo
    else
        printf '%-28s <not exposed or unreadable>\n' "$attr:"
    fi
done

if [ "$WITH_UI" = 1 ]; then
    step "UI: WebKitGTK teardown check"
    try bash "$ROOT/scripts/check-webview-teardown.sh"
fi

if [ "$ALLOW_WRITES" = 1 ]; then
    step "Hardware writes: reversible fan curve stress test (curve-test.sh)"
    if [ "$(id -u)" -ne 0 ]; then
        echo "!! FAILED: --allow-writes requires root (sudo)" >&2
        FAILED=1
    else
        try bash "$ROOT/scripts/curve-test.sh"
    fi
fi

echo
echo "=============================================================="
if [ "$FAILED" = 0 ]; then
    echo "== HARDWARE SMOKE CHECKS PASSED"
else
    echo "== SOME HARDWARE SMOKE CHECKS FAILED"
fi
echo "=============================================================="
exit "$FAILED"
