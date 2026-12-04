#!/usr/bin/env bash
# usage: warm-launch.sh <N> [VAR=VALUE ...] — warm-one.sh as a separate user
# service (the way a waveN run is started).
set -u
N="$1"; shift
ROOT="${WINE_CITY_ROOT:-$(cd "$(dirname "$0")/../.." && pwd)}"
TMP="${WINE_CITY_TMP:-/tmp/wine-city}"
mkdir -p "$TMP"
HERE="$(cd "$(dirname "$0")" && pwd)"
UNIT="victory-warm$N"
systemctl --user reset-failed "$UNIT.service" 2>/dev/null
ENVS=()
for v in HOME USER LOGNAME LANG DISPLAY WAYLAND_DISPLAY XDG_RUNTIME_DIR XDG_SESSION_TYPE XAUTHORITY PATH WINE_CITY_ROOT WINE_CITY_TMP; do
  [ -n "${!v:-}" ] && ENVS+=(--setenv="$v=${!v}")
done
[ -n "${WINE_CITY_ROOT:-}" ] || ENVS+=(--setenv="WINE_CITY_ROOT=$ROOT")
[ -n "${WINE_CITY_TMP:-}" ] || ENVS+=(--setenv="WINE_CITY_TMP=$TMP")
systemd-run --user --unit="$UNIT" --collect --quiet -p OOMScoreAdjust=400 "${ENVS[@]}" --working-directory="$HOME" \
  bash -c "env $* '$HERE/warm-one.sh' $N > '$TMP/warm-$N.summary' 2>&1"
rc=$?
echo "unit=$UNIT rc=$rc"
