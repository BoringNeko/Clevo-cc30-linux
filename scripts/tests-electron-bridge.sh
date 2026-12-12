#!/usr/bin/env bash
#
# tests-electron-bridge.sh - guard the Electron <-> backend contract.
#
# The Electron main process (ui/electron/main.cjs) and the headless backend
# (ui/src-tauri/src/serve.rs) agree on two things that live in different
# languages and cannot be type-checked across the boundary:
#
#   1. the handshake line the backend prints on startup:
#        CLEVO_CC_BACKEND <port> <token>
#   2. the endpoint and header the bridge listens on:
#        POST /invoke  with  x-clevo-token
#
# If either side renames something, the packaged app fails at runtime with no
# compile error. This script extracts the literals from both sources and fails
# when they drift. It runs without Electron and without the daemon.
#
# Usage: scripts/tests-electron-bridge.sh

set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MAIN_JS="$ROOT/ui/electron/main.cjs"
PRELOAD_JS="$ROOT/ui/electron/preload.cjs"
SERVE_RS="$ROOT/ui/src-tauri/src/serve.rs"

fail=0
pass() { printf '  ok   %s\n' "$1"; }
warn() { printf '  warn %s\n' "$1"; }
skip() { printf '  skip %s\n' "$1"; }
bad()  { printf '  FAIL %s\n' "$1" >&2; fail=1; }

for f in "$MAIN_JS" "$PRELOAD_JS" "$SERVE_RS"; do
    [[ -f "$f" ]] || { bad "missing $f"; exit 1; }
done

# --- handshake prefix -------------------------------------------------------
# serve.rs prints: println!("CLEVO_CC_BACKEND {port} {token}")
# main.cjs looks for a line starting with: CLEVO_CC_BACKEND
HANDSHAKE_RS="$(grep -oE '"CLEVO_CC_BACKEND[^"]*"' "$SERVE_RS" | head -n1 | tr -d '"')"
if [[ "$HANDSHAKE_RS" == "CLEVO_CC_BACKEND "* ]]; then
    pass "backend prints the handshake line"
else
    bad "backend handshake literal not found in serve.rs (got: ${HANDSHAKE_RS:-none})"
fi

if grep -q 'startsWith("CLEVO_CC_BACKEND")' "$MAIN_JS"; then
    pass "main.cjs recognises the handshake prefix"
else
    bad "main.cjs does not match the handshake prefix"
fi

# --- endpoint and token header ---------------------------------------------
# serve.rs: path "/invoke", header "x-clevo-token"
if grep -q '"/invoke"' "$SERVE_RS" && grep -q 'x-clevo-token' "$SERVE_RS"; then
    pass "backend serves /invoke with x-clevo-token"
else
    bad "backend is missing the /invoke path or x-clevo-token header"
fi

if grep -q 'path: "/invoke"' "$MAIN_JS"; then
    pass "main.cjs posts to /invoke"
else
    bad "main.cjs does not post to /invoke"
fi

if grep -q '"x-clevo-token"' "$MAIN_JS"; then
    pass "main.cjs sends x-clevo-token"
else
    bad "main.cjs does not send x-clevo-token"
fi

# --- preload shape ----------------------------------------------------------
# The renderer detects Electron by this global (src/api/bridge.ts).
if grep -q '__CLEVO_ELECTRON__' "$PRELOAD_JS"; then
    pass "preload exposes __CLEVO_ELECTRON__"
else
    bad "preload does not expose __CLEVO_ELECTRON__"
fi

if grep -q '__CLEVO_ELECTRON__' "$ROOT/ui/src/api/bridge.ts"; then
    pass "bridge.ts reads __CLEVO_ELECTRON__"
else
    bad "bridge.ts does not read __CLEVO_ELECTRON__"
fi

# --- backend resource in electron-builder config ---------------------------
# package.json must ship the headless binary as an extra resource or the
# packaged app cannot start.
if grep -q '"clevo-cc-ui"' "$ROOT/ui/package.json" && grep -q 'extraResources' "$ROOT/ui/package.json"; then
    pass "electron-builder ships the backend binary"
else
    bad "ui/package.json does not ship the clevo-cc-ui backend"
fi

rd="$ROOT/ui/dist/index.html"
if [[ -f "$rd" ]]; then
    # The bundle is loaded by Electron over `file://`, where an absolute
    # `/assets/...` URL resolves to the filesystem root and 404s. Vite must emit
    # relative paths (`base: "./"`). This bit the Electron build once: the window
    # stayed open but rendered a blank page.
    if grep -qE '(src|href)="/assets/' "$rd"; then
        bad "ui/dist/index.html uses absolute /assets paths; set base: './' in vite.config.ts"
    else
        pass "ui/dist uses relative asset paths (file:// safe)"
    fi
fi

# The backend binary must be discoverable where main.cjs looks for it.
if grep -q 'target/electron/release' "$ROOT/ui/electron/main.cjs"; then
    pass "main.cjs looks for the headless build under target/electron/release"
else
    bad "main.cjs does not look for the headless backend build"
fi

# electron-builder must package the *headless* backend from the exclusive
# target/electron path. Pointing extraResources at target/release/ shipped the
# Tauri binary instead, which ignores --serve: the app then died after the
# backend handshake timed out (a 15 s "flash and quit").
if grep -q '"src-tauri/target/electron/release/clevo-cc-ui"' "$ROOT/ui/package.json"; then
    pass "electron-builder packages the headless backend"
else
    bad "ui/package.json extraResources does not use target/electron/release/clevo-cc-ui"
fi

if grep -q 'target/release' "$ROOT/ui/package.json"; then
    bad "ui/package.json still references target/release (collides with the Tauri binary)"
else
    pass "electron-builder config does not touch target/release"
fi

# The desktop entry must carry the full category list and the human-facing
# Comment/GenericName. electron-builder overwrites `Categories` with
# `linux.category` and `Comment` with the package `description` *after* merging
# `linux.desktop`, so those two must be set at their real source; setting them
# under `linux.desktop` silently does nothing (the AppImage shipped with
# `Categories=System;` and a technical comment until this was fixed).
if grep -q '"category": "System;HardwareSettings;Settings;"' "$ROOT/ui/package.json"; then
    pass "AppImage carries the full desktop category list"
else
    bad "linux.category must be the full 'System;HardwareSettings;Settings;' string"
fi

if grep -q '"description": "Monitor fans and switch fan/performance modes"' "$ROOT/ui/package.json"; then
    pass "desktop Comment comes from the package description"
else
    bad "package description should be the user-facing desktop Comment"
fi

if grep -q '"GenericName": "Fan and Performance Control"' "$ROOT/ui/package.json"; then
    pass "desktop entry sets GenericName"
else
    bad "desktop entry is missing GenericName"
fi

# Only AppImage is built: deb/rpm need the `fpm` tool, which is an extra network
# and system dependency we do not want to require.
if grep -q '"target": \["AppImage"\]' "$ROOT/ui/package.json"; then
    pass "electron-builder targets AppImage only"
else
    bad "electron-builder target list should be AppImage only"
fi

if grep -q '"deb"\|"rpm"' "$ROOT/ui/package.json"; then
    bad "ui/package.json still has deb/rpm config but those targets are not built"
else
    pass "no stale deb/rpm config"
fi

# If an Electron app tree has been built, its bundled backend must answer
# --serve. This is the check that would have caught the flash-and-quit.
BUNDLED="$ROOT/ui/release/linux-unpacked/resources/clevo-cc-ui"
if [[ -x "$BUNDLED" ]]; then
    # The backend binds a random port and exits when its stdout closes, so a
    # short timeout is enough to capture the handshake line.
    handshake="$(timeout 5 "$BUNDLED" --serve 2>/dev/null | head -n1 || true)"
    if [[ "$handshake" == CLEVO_CC_BACKEND* ]]; then
        pass "bundled backend speaks --serve (headless build)"
    else
        bad "bundled backend is not the headless build (no handshake; got: ${handshake:-none})"
    fi
else
    skip "no Electron app tree built; skipping bundled-backend check"
fi

# --- stale headless backend -------------------------------------------------
# The Electron shell reuses a *prebuilt* backend binary; unlike Tauri (which
# compiles from source on every `tauri dev`), it does not notice when a new
# command is added to serve.rs. A backend built before the change then answers
# `unknown command: <new>` at runtime, and the UI shows "unavailable" for a
# feature that is actually implemented. This happened for the keyboard RGB
# commands. Fail loudly here so the fix is "rebuild", not a debugging session.
#
# The invariant is an mtime one: the binary must be at least as new as the
# backend sources. A string-presence check is not usable — the compiler merges
# and drops string literals, so `load_wallpaper` is absent even from a current
# binary alongside `save_wallpaper`.
#
# Only the backend crate's own sources count. The workspace crates (`clevod`,
# `clevo-transport`) are *dev*-dependencies used by the e2e tests; they are not
# compiled into the release binary, so editing them must not flag it stale.
backend_newest_src=0
while IFS= read -r f; do
    t="$(stat -c %Y "$f" 2>/dev/null || echo 0)"
    [[ "$t" -gt "$backend_newest_src" ]] && backend_newest_src="$t"
done < <(find "$ROOT/ui/src-tauri/src" -type f -name '*.rs' 2>/dev/null)
for f in "$ROOT/ui/src-tauri/Cargo.toml" "$ROOT/ui/src-tauri/build.rs"; do
    [[ -f "$f" ]] || continue
    t="$(stat -c %Y "$f" 2>/dev/null || echo 0)"
    [[ "$t" -gt "$backend_newest_src" ]] && backend_newest_src="$t"
done

backends=(
    "$ROOT/ui/src-tauri/target/electron/release/clevo-cc-ui"
    "$ROOT/ui/release/linux-unpacked/resources/clevo-cc-ui"
)
built_any=0
for bin in "${backends[@]}"; do
    [[ -x "$bin" ]] || continue
    built_any=1
    bin_mtime="$(stat -c %Y "$bin" 2>/dev/null || echo 0)"
    if [[ "$bin_mtime" -ge "$backend_newest_src" ]]; then
        pass "headless backend is current (${bin#$ROOT/})"
    elif [[ "$bin" == "$ROOT/ui/release/linux-unpacked/resources/clevo-cc-ui" ]]; then
        # The packaged tree is an artifact, not the run target for `pnpm electron`
        # (which uses target/electron). A stale one means "rebuild before
        # packaging", not "the dev launch is broken" — warn without failing CI.
        warn "packaged Electron tree has an older backend (${bin#$ROOT/}); rebuild before re-packaging"
    else
        bad "stale headless backend at ${bin#$ROOT/}: older than a backend source (rebuild: cd ui/src-tauri && CARGO_TARGET_DIR=target/electron cargo build --release --locked --no-default-features)"
    fi
done
if [[ "$built_any" -eq 0 ]]; then
    skip "no headless backend built yet; skipping staleness check"
fi

# If an AppImage exists, its generated desktop entry must match.
APPIMAGE="$(find "$ROOT/ui/release" -maxdepth 1 -name '*.AppImage' -type f 2>/dev/null | head -n1)"
if [[ -n "$APPIMAGE" ]]; then
    rm -rf "$ROOT/ui/squashfs-root"
    ( cd "$ROOT/ui" && "$APPIMAGE" --appimage-extract '*.desktop' >/dev/null 2>&1 || true )
    entry_file="$(find "$ROOT/ui/squashfs-root" -maxdepth 1 -name '*.desktop' 2>/dev/null | head -n1)"
    entry=""
    [[ -n "$entry_file" ]] && entry="$(cat "$entry_file")"
    rm -rf "$ROOT/ui/squashfs-root"

    if [[ "$entry" == *"Categories=System;HardwareSettings;Settings;"* ]]; then
        pass "AppImage desktop entry has the full Categories"
    else
        bad "AppImage desktop entry is missing Categories (got: $(echo "$entry" | grep -i '^Categories' || echo none))"
    fi
    if [[ "$entry" == *"GenericName=Fan and Performance Control"* ]]; then
        pass "AppImage desktop entry has GenericName"
    else
        bad "AppImage desktop entry is missing GenericName"
    fi
else
    skip "no AppImage built; skipping desktop-entry check"
fi

exit "$fail"
