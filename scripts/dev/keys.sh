#!/usr/bin/env bash
# keys.sh <seconds> [key=Return] [period=15] — real key presses into the game's
# window ("Americas | Victory", XWayland) once every period seconds: for builds
# without the scripted keys (VICTORY_KEYS presses Enter at given seconds inside
# victory.exe). XTEST into the focused window.
ROOT="${WINE_CITY_ROOT:-$(cd "$(dirname "$0")/../.." && pwd)}"
TMP="${WINE_CITY_TMP:-/tmp/wine-city}"
mkdir -p "$TMP"
DUR="$1"; KEY="${2:-Return}"; PERIOD="${3:-15}"
END=$((SECONDS + DUR)); N=0
while [ $SECONDS -lt $END ]; do
  WID=$(xdotool search --name 'Victory [0-9]' 2>/dev/null | tail -1)
  if [ -n "$WID" ]; then
    xdotool windowactivate --sync "$WID" 2>/dev/null || xdotool windowfocus --sync "$WID" 2>/dev/null
    sleep 0.4
    xdotool key --clearmodifiers "$KEY" 2>/dev/null && N=$((N+1))
  fi
  sleep "$PERIOD"
done
echo "presses: $N" >> "$TMP/keys-last.txt"
