#!/usr/bin/env bash
# usage: warm-one.sh <N> [warm arguments...] — `victory warm --used --limit N` in
# the game's tuned environment (no game itself), with a graph of the card's
# memory.used every 0.5 s. The result is one line.
set -u
N="$1"; shift
ROOT="${WINE_CITY_ROOT:-$(cd "$(dirname "$0")/../.." && pwd)}"
TMP="${WINE_CITY_TMP:-/tmp/wine-city}"
mkdir -p "$TMP"
# The run profile in `env` mode: every VICTORY_* default plus PROTON/EXE, nothing executed.
. "$ROOT/scripts/wine-city-proton.sh" env
mkdir -p "$VICTORY_HOME/vkd3d-cwd"
cd "$VICTORY_HOME/vkd3d-cwd" || exit 1
JOBS="${WARM_JOBS:-4}"
BASE=$(nvidia-smi --query-gpu=memory.used --format=csv,noheader,nounits | head -1)
( while true; do nvidia-smi --query-gpu=memory.used --format=csv,noheader,nounits | head -1; sleep 0.5; done ) > "$TMP/warm-$N.vram" 2>/dev/null &
SAMP=$!
START=$(date +%s.%N)
timeout 2400 "$PROTON" runinprefix "Z:$(echo "$EXE" | sed 's|/|\\|g')" warm --used --jobs "$JOBS" --limit "$N" "$@" > "$TMP/warm-$N.txt" 2>&1
RC=$?
END=$(date +%s.%N)
kill "$SAMP" 2>/dev/null
PEAK=$(sort -n "$TMP/warm-$N.vram" | tail -1)
SAMPLES=$(wc -l < "$TMP/warm-$N.vram")
echo "N=$N rc=$RC jobs=$JOBS base=${BASE}MiB peak=${PEAK}MiB delta=$((PEAK-BASE))MiB samples=$SAMPLES seconds=$(echo "$END - $START" | bc)"
grep -E "pipelines known|made in" "$TMP/warm-$N.txt" | sed 's/\x1b\[[0-9;]*m//g' | cut -c1-220
