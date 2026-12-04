#!/usr/bin/env bash
# usage: warm-these.sh <label> <file with pipeline numbers> — `victory warm
# --these ...` in the game's tuned environment (no game itself), one process,
# with a graph of memory.used every 0.5 s. The result is one line.
set -u
LABEL="$1"; FILE="$2"
ROOT="${WINE_CITY_ROOT:-$(cd "$(dirname "$0")/../.." && pwd)}"
TMP="${WINE_CITY_TMP:-/tmp/wine-city}"
mkdir -p "$TMP"
# The run profile in `env` mode: every VICTORY_* default plus PROTON/EXE, nothing executed.
. "$ROOT/scripts/wine-city-proton.sh" env
mkdir -p "$VICTORY_HOME/vkd3d-cwd"
cd "$VICTORY_HOME/vkd3d-cwd" || exit 1
THESE=$(paste -sd, "$FILE")
COUNT=$(wc -l < "$FILE")
BASE=$(nvidia-smi --query-gpu=memory.used --format=csv,noheader,nounits | head -1)
( while true; do nvidia-smi --query-gpu=memory.used --format=csv,noheader,nounits | head -1; sleep 0.5; done ) > "$TMP/warm-$LABEL.vram" 2>/dev/null &
SAMP=$!
START=$(date +%s.%N)
env ${WARM_ENV:-} timeout 2400 "$PROTON" runinprefix "Z:$(echo "$EXE" | sed 's|/|\\|g')" warm --these "$THESE" > "$TMP/warm-$LABEL.txt" 2>&1
RC=$?
END=$(date +%s.%N)
kill "$SAMP" 2>/dev/null
PEAK=$(sort -n "$TMP/warm-$LABEL.vram" | tail -1)
echo "label=$LABEL pipelines=$COUNT env='${WARM_ENV:-}' rc=$RC base=${BASE}MiB peak=${PEAK}MiB delta=$((PEAK-BASE))MiB seconds=$(echo "$END - $START" | bc)"
sed 's/\x1b\[[0-9;]*m//g' "$TMP/warm-$LABEL.txt" | grep -v -E "ProtonFixes|ntsync|VR Path|^\s*$" | tail -4 | cut -c1-240
