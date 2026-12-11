#!/usr/bin/env bash
# Exercise real fan_periods cross-check and MUX probe/write-gate helpers offline.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
awk '/^enum clevo_perf_mode/ { emit=1 } emit { print } emit && /^};/ { emit=0 }' "$ROOT/kernel/clevo-cc/clevo-cc.c" >"$tmp/enums.c"
awk '/^static int clevo_cc_decode_ec_perf_reg\(/ { emit=1 } emit { print } emit && /^}/ { emit=0 }' "$ROOT/kernel/clevo-cc/clevo-cc.c" >"$tmp/ec_perf.c"
awk '/^static bool clevo_cc_(period_close|fan_periods_match)\(/ { emit=1 } emit { print } emit && /^}/ { emit=0 }' "$ROOT/kernel/clevo-cc/clevo-cc.c" >"$tmp/fan_periods.c"
awk '/^static (bool|int) clevo_cc_mux_(mode_valid|request|read|probe)\(/ { emit=1 } emit { print } emit && /^}/ { emit=0 }' "$ROOT/kernel/clevo-cc/clevo-cc.c" >"$tmp/mux.c"
awk '/^static ssize_t mux_mode_store\(/ { emit=1 } emit { print } emit && /^}/ { emit=0 }' "$ROOT/kernel/clevo-cc/clevo-cc.c" >"$tmp/mux_store.c"
cc -std=c11 -Wall -Wextra -Werror -I"$tmp" "$ROOT/scripts/tests-kernel-probe.c" -o "$tmp/test"
"$tmp/test"
