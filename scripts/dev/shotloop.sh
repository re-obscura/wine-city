#!/usr/bin/env bash
# shotloop.sh <N> <every_seconds> — screenshots of a waveN run every N seconds
# while the game's service (unit victory-waveN) is active.
ROOT="${WINE_CITY_ROOT:-$(cd "$(dirname "$0")/../.." && pwd)}"
TMP="${WINE_CITY_TMP:-/tmp/wine-city}"
S="${WINE_CITY_SHOTS:-$TMP/shots}"
mkdir -p "$S"
N="$1"; EVERY="${2:-60}"
systemctl --user reset-failed "victory-wave$N.service" 2>/dev/null
while [ "$(systemctl --user is-active "victory-wave$N.service" 2>/dev/null)" = "active" ]; do
  spectacle -b -n -f -o "$S/wave$N-shot-$(date +%H%M%S).png" 2>/dev/null
  sleep "$EVERY"
done
