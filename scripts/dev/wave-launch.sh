#!/usr/bin/env bash
# usage: wave-launch.sh <N> [VAR=VALUE ...] — starts a measured run ("wave N") of
# the game as a separate systemd user service: not inside the caller's cgroup, so
# a restart of the caller does not kill the run, and when memory runs out the
# kernel picks the game (OOMScoreAdjust=400), not the desktop session.
#
# The run's log is $WINE_CITY_TMP/waveN.log; start scripts/dev/abwatch.sh N next
# to it to take screenshots, sample memory and stop the service at the end.
# Any VAR=VALUE is exported into the profile; variables the profile already sets
# keep the caller's value.
#
# Never start a run with less than 16 GB available: the process peaks at 21 GB
# while the world loads, and a starved world entry trips the title's watchdog.
set -u
N="$1"; shift
ROOT="${WINE_CITY_ROOT:-$(cd "$(dirname "$0")/../.." && pwd)}"
TMP="${WINE_CITY_TMP:-/tmp/wine-city}"
PROFILE="$ROOT/scripts/wine-city-proton.sh"
[ -x "$PROFILE" ] || { echo "wave-launch: no profile at $PROFILE"; exit 2; }
mkdir -p "$TMP"
avail=$(awk '/MemAvailable/{print int($2/1048576)}' /proc/meminfo)
if [ "${WINE_CITY_IGNORE_MEMORY:-0}" != 1 ] && [ "$avail" -lt 16 ]; then
  echo "wave-launch: only ${avail} GB available (16 needed at world entry); set WINE_CITY_IGNORE_MEMORY=1 to start anyway"
  exit 3
fi
UNIT="victory-wave$N"
systemctl --user reset-failed "$UNIT.service" 2>/dev/null
ENVS=()
for v in HOME USER LOGNAME LANG DISPLAY WAYLAND_DISPLAY XDG_RUNTIME_DIR XDG_SESSION_TYPE XAUTHORITY PATH WINE_CITY_ROOT WINE_CITY_TMP WINE_CITY_GAME_DIR WINE_CITY_PREFIX WINE_CITY_PROTON WINE_CITY_EXE WINE_CITY_HOME WINE_CITY_CACHE_DIR WINE_CITY_DATA_DIR WINE_CITY_VKD3D_CACHE; do
  [ -n "${!v:-}" ] && ENVS+=(--setenv="$v=${!v}")
done
[ -n "${WINE_CITY_ROOT:-}" ] || ENVS+=(--setenv="WINE_CITY_ROOT=$ROOT")
[ -n "${WINE_CITY_TMP:-}" ] || ENVS+=(--setenv="WINE_CITY_TMP=$TMP")
systemd-run --user --unit="$UNIT" --collect --quiet \
  -p OOMScoreAdjust=400 "${ENVS[@]}" --working-directory="$HOME" \
  bash -c "env $* '$PROFILE' run > '$TMP/wave$N.log' 2>&1"
rc=$?
sleep 2
echo "unit=$UNIT rc=$rc active=$(systemctl --user is-active "$UNIT.service" 2>/dev/null)"
