#!/usr/bin/env bash
# abwatch.sh <N> [total_seconds=840] — watches a waveN run (started as a systemd
# user service, unit victory-waveN): waits for heavy frames, takes screenshots
# (a — the first heavy frame, then b..e every 90 s, z — at the end), samples the
# game's and the card's memory every 2 s, and stops the game's service at the end.
ROOT="${WINE_CITY_ROOT:-$(cd "$(dirname "$0")/../.." && pwd)}"
TMP="${WINE_CITY_TMP:-/tmp/wine-city}"
SHOTS="${WINE_CITY_SHOTS:-$TMP/shots}"
RUNS="${WINE_CITY_RUNS:-$TMP/runs}"
mkdir -p "$TMP" "$SHOTS" "$RUNS"
cd "$TMP" || exit 2
N="$1"; TOTAL="${2:-840}"; T="wave$N"; L="$T.log"; M="$T-mem.log"; W="$T-watch.log"; G="$T-gpu.log"; : > "$M"; : > "$W"; : > "$G"
main() { for p in $(pgrep -f 'title.ex[e]'); do [ "$(ls /proc/$p/task 2>/dev/null | wc -l)" -gt 20 ] && echo $p; done | head -1; }
big() { grep -a -o -E "[0-9]+ draws/frame" "$L" 2>/dev/null | awk '$1>=2000' | wc -l; }
shot() { spectacle -b -n -f -o "$SHOTS/$T-shot-$1.png" 2>/dev/null; echo "shot $1 at $(date +%H:%M:%S)" >> "$W"; }
START=$(date +%s); HEAVY=0; NEXT=0; GONE=0; SEEN=0
echo "watch start $(date +%H:%M:%S), total $TOTAL s" >> "$W"
while [ $(( $(date +%s) - START )) -lt "$TOTAL" ]; do
  pid=$(main)
  if [ -n "$pid" ]; then
    SEEN=1; GONE=0
    rss=$(awk '/VmRSS/{print $2}' /proc/$pid/status 2>/dev/null); swp=$(awk '/VmSwap/{print $2}' /proc/$pid/status 2>/dev/null)
    av=$(awk '/MemAvailable/{print $2}' /proc/meminfo); vm=$(nvidia-smi --query-gpu=memory.used --format=csv,noheader,nounits 2>/dev/null | head -1)
    nvidia-smi --query-gpu=utilization.gpu,utilization.memory,clocks.current.graphics,clocks.current.memory,power.draw,temperature.gpu --format=csv,noheader,nounits 2>/dev/null | head -1 | sed "s/^/$(date +%H:%M:%S) /" >> "$G"
    echo "$(date +%H:%M:%S) rss_MB=$((rss/1024)) swap_MB=$((swp/1024)) avail_MB=$((av/1024)) vram_MB=$vm threads=$(ls /proc/$pid/task 2>/dev/null | wc -l)" >> "$M"
  else
    GONE=$((GONE+1))
  fi
  NOW=$(( $(date +%s) - START ))
  if [ "$HEAVY" = 0 ] && [ "$(big)" -ge 2 ]; then HEAVY=$NOW; echo "heavy frames at $(date +%H:%M:%S) (+${NOW} s)" >> "$W"; shot a; NEXT=$((HEAVY+90)); fi
  if [ "$HEAVY" != 0 ] && [ $NOW -ge $NEXT ] && [ $NEXT -le $((HEAVY+360)) ]; then
    case $NEXT in $((HEAVY+90))) shot b;; $((HEAVY+180))) shot c;; $((HEAVY+270))) shot d;; *) shot e;; esac
    NEXT=$((NEXT+90))
  fi
  if [ "$SEEN" = 1 ] && [ $GONE -gt 20 ]; then echo "game gone at $(date +%H:%M:%S) (+$NOW s)" >> "$W"; break; fi
  sleep 2
done
shot z
echo "stop at $(date +%H:%M:%S)" >> "$W"
systemctl --user stop "victory-wave$N.service" 2>/dev/null
sleep 4
echo "left: $(pgrep -f 'title.ex[e]' | wc -l) game processes" >> "$W"
cp -f "$L" "$M" "$W" "$G" "$RUNS/" 2>/dev/null
tail -4 "$W"
