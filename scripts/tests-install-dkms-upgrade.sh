#!/usr/bin/env bash
#
# tests-install-dkms-upgrade.sh - the installer must clean up older clevo-cc
# DKMS versions before installing a new one.
#
# Upgrading across versions (e.g. 0.2.4 -> 0.2.5) used to leave the previous
# unversioned `clevo-cc.ko.zst` registered in DKMS, causing `dkms install` to
# abort with "already installed (unversioned module)" and leaving stale source
# trees to fail on later kernel upgrades.
#
# Extracts `remove_existing_dkms_versions` from packaging/install.sh and drives
# it against a stubbed `dkms` binary and temporary DKMS_SRC_ROOT directory.
#
# Usage: scripts/tests-install-dkms-upgrade.sh

set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
INSTALL="$ROOT/packaging/install.sh"

fail=0
pass() { printf '  ok   %s\n' "$1"; }
bad() { printf '  FAIL %s\n' "$1" >&2; fail=1; }

BODY="$(awk '/^remove_existing_dkms_versions\(\)/,/^}/' "$INSTALL")"
if [[ -z "$BODY" ]]; then
    echo "could not extract remove_existing_dkms_versions from $INSTALL" >&2
    exit 1
fi

run_case() {
    STUB_STATUS="$1"
    TARGET_VER="$2"
    shift 2
    local srcdir ops
    srcdir="$(mktemp -d)"
    ops="$(mktemp)"

    for d in "$@"; do
        mkdir -p "${srcdir}/${d}"
    done

    (
        DKMS_SRC_ROOT="$srcdir"
        log() { printf 'log: %s\n' "$*"; }
        warn() { printf 'warn: %s\n' "$*"; }

        dkms() {
            if [[ "$1" == "status" ]]; then
                printf '%s\n' "$STUB_STATUS"
                return 0
            fi
            printf 'dkms %s\n' "$*" >>"$ops"
            return 0
        }
        export -f dkms 2>/dev/null || true

        eval "$BODY"
        remove_existing_dkms_versions "$TARGET_VER"
        echo "--- ops ---"
        cat "$ops"
        echo "--- dirs ---"
        ls -1 "$srcdir" | sort
    )
    rm -rf "$srcdir" "$ops"
}

echo "install.sh: cleaning up existing clevo-cc DKMS versions on upgrade"

# 1. Fresh install: empty status performs no removals and keeps target tree.
out="$(run_case "" "0.2.5" "clevo-cc-0.2.5" "other-1.0")"
if ! grep -q 'dkms remove' <<<"$out" && grep -qx 'clevo-cc-0.2.5' <<<"$out" && grep -qx 'other-1.0' <<<"$out"; then
    pass "fresh install runs no dkms remove and keeps target source"
else
    bad "fresh install behaved unexpectedly: $out"
fi

# 2. Reinstalling the same version: removes DKMS entry but preserves target source.
out="$(run_case "clevo-cc/0.2.5, 7.3.8-arch1-1, x86_64: installed" "0.2.5" "clevo-cc-0.2.5")"
if grep -q 'dkms remove -m clevo-cc -v 0.2.5 --all' <<<"$out" \
    && grep -qx 'clevo-cc-0.2.5' <<<"$out" \
    && ! grep -q 'removing previous DKMS version' <<<"$out"; then
    pass "same-version reinstall unregisters DKMS entry while keeping target source"
else
    bad "same-version reinstall failed: $out"
fi

# 3. Cross-version upgrade (DKMS v3 format, multi-kernel + partial new build).
v3_status="$(cat <<'EOF'
clevo-cc/0.2.4, 7.3.7-arch1-1, x86_64: installed
clevo-cc/0.2.4, 7.3.8-arch1-1, x86_64: installed
clevo-cc/0.2.5, 7.3.8-arch1-1, x86_64: built
nvidia/620.85.02, 7.3.8-arch1-1, x86_64: installed
EOF
)"
out="$(run_case "$v3_status" "0.2.5" "clevo-cc-0.2.4" "clevo-cc-0.2.5" "other-1.0")"
count_024="$(grep -c 'dkms remove -m clevo-cc -v 0.2.4 --all' <<<"$out" || true)"
if [[ "$count_024" == "1" ]] \
    && grep -q 'dkms remove -m clevo-cc -v 0.2.5 --all' <<<"$out" \
    && ! grep -q 'nvidia' <<<"$out" \
    && ! grep -qx 'clevo-cc-0.2.4' <<<"$out" \
    && grep -qx 'clevo-cc-0.2.5' <<<"$out" \
    && grep -qx 'other-1.0' <<<"$out"; then
    pass "DKMS v3 upgrade deduplicates and removes old version + source tree"
else
    bad "DKMS v3 upgrade failed: $out"
fi

# 4. Cross-version upgrade (DKMS v2 comma format + added-only entry).
v2_status="$(cat <<'EOF'
clevo-cc, 0.2.3, 6.8.0-generic, x86_64: installed
clevo-cc, 0.2.2: added
EOF
)"
out="$(run_case "$v2_status" "0.2.5" "clevo-cc-0.2.2" "clevo-cc-0.2.3" "clevo-cc-0.2.5")"
if grep -q 'dkms remove -m clevo-cc -v 0.2.2 --all' <<<"$out" \
    && grep -q 'dkms remove -m clevo-cc -v 0.2.3 --all' <<<"$out" \
    && ! grep -qx 'clevo-cc-0.2.2' <<<"$out" \
    && ! grep -qx 'clevo-cc-0.2.3' <<<"$out" \
    && grep -qx 'clevo-cc-0.2.5' <<<"$out"; then
    pass "DKMS v2 format removes older installed and added-only versions"
else
    bad "DKMS v2 upgrade failed: $out"
fi

# 5. Unsafe version strings are ignored rather than passed to dkms/rm.
out="$(run_case "clevo-cc/../../evil, 7.3.8, x86_64: added" "0.2.5" "clevo-cc-0.2.5")"
if ! grep -q 'dkms remove' <<<"$out" && grep -qx 'clevo-cc-0.2.5' <<<"$out"; then
    pass "malformed version strings are rejected"
else
    bad "malformed version string was not rejected: $out"
fi

# 6. install.sh uses `dkms install --force` so leftover unversioned .ko files cannot abort upgrades.
if grep -q 'dkms install --force -m clevo-cc -v "${VERSION}"' "$INSTALL"; then
    pass "install.sh invokes dkms install --force"
else
    bad "install.sh does not pass --force to dkms install"
fi

if [[ "$fail" -eq 0 ]]; then
    echo "== install.sh DKMS upgrade checks PASSED"
else
    echo "== install.sh DKMS upgrade checks FAILED" >&2
fi
exit "$fail"
