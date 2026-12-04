#!/usr/bin/env bash
# Tests of a package's lib target for windows-msvc — under Proton, without the game.
# usage: wtest.sh <worktree> <package> [filter substring] [release|debug]
# Output: the cargo test result (the final test result line and the failures).
# Shared target directory: CARGO_TARGET_DIR (the repository's target by default).
set -u
WT="$1"; PKG="$2"; FILT="${3:-}"; PROF="${4:-release}"
ROOT="${WINE_CITY_ROOT:-$(cd "$(dirname "$0")/../.." && pwd)}"
TMP="${WINE_CITY_TMP:-/tmp/wine-city}"
mkdir -p "$TMP"
. "$ROOT/scripts/dev/build-env.sh"
cd "$WT" || exit 2
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
LOG="$TMP/wtest-build.$$.log"
JSON="$TMP/wtest-json.$$.txt"
cargo test -p "$PKG" --lib "--$PROF" --target x86_64-pc-windows-msvc --no-run --message-format=json > "$JSON" 2> "$LOG"
rc=$?
if [ $rc -ne 0 ]; then
  echo "BUILD FAILED (cargo rc=$rc):"
  grep -E "^(error|warning: unused)" -A12 "$LOG" | head -80
  rm -f "$JSON" "$LOG"; exit 3
fi
EXE=$(python3 - "$JSON" <<'PY'
import json, sys
for line in open(sys.argv[1]):
    try:
        m = json.loads(line)
    except Exception:
        continue
    if m.get('reason') == 'compiler-artifact' and m.get('executable') and m.get('profile', {}).get('test'):
        print(m['executable'])
PY
)
rm -f "$JSON" "$LOG"
[ -n "$EXE" ] || { echo "test executable not found"; exit 4; }
PREFIX="${WINE_CITY_PREFIX:-$HOME/.local/share/victory/prefix}"
PROTON="${WINE_CITY_PROTON:-$HOME/.steam/steam/compatibilitytools.d/GE-Proton11-14-viewtree/proton}"
[ -x "$PROTON" ] || PROTON="${WINE_CITY_PROTON:-$HOME/.steam/steam/compatibilitytools.d/GE-Proton11-14-x86_64/proton}"
TESTCWD="${WINE_CITY_HOME:-$HOME/.local/share/victory}/test-cwd"
mkdir -p "$TESTCWD"
cd "$TESTCWD" || exit 2
WINEZ="Z:$(echo "$EXE" | sed 's|/|\\|g')"
OUT="$TMP/wtest-run.$$.txt"
STEAM_COMPAT_DATA_PATH="$PREFIX" STEAM_COMPAT_CLIENT_INSTALL_PATH="$HOME/.steam/steam" PROTON_USE_XALIA=0 \
WINEDEBUG=-all WINEDLLOVERRIDES="d3d12=n;d3d12core=n;dxgi=n;d3dcompiler_47=n" \
  timeout "${WTEST_TIMEOUT:-1200}" "$PROTON" runinprefix "$WINEZ" $FILT --test-threads=4 > "$OUT" 2>&1
rc=$?
grep -E -A4 "panicked at" "$OUT" | head -40; grep -E "^test result|FAILED|failed|panicked|^error" "$OUT" | head -40
grep -E "^test .* \.\.\. FAILED" "$OUT" | head -40
[ $rc -eq 0 ] || echo "test run: rc=$rc (124 = timeout); full output: $OUT"
rm -f "$OUT"
exit $rc
