#!/usr/bin/env bash
# The ladder: warm --used --limit N; stop when the card has given back more
# than STOP MiB over its base.
ROOT="${WINE_CITY_ROOT:-$(cd "$(dirname "$0")/../.." && pwd)}"
TMP="${WINE_CITY_TMP:-/tmp/wine-city}"
mkdir -p "$TMP"
HERE="$(cd "$(dirname "$0")" && pwd)"
STOP="${STOP:-4700}"
: > "$TMP/warm-ladder.txt"
for N in "$@"; do
  "$HERE/warm-launch.sh" "$N" >> "$TMP/warm-ladder.txt" 2>&1
  sleep 3
  while [ "$(systemctl --user is-active "victory-warm$N.service" 2>/dev/null)" = "active" ]; do sleep 2; done
  sleep 1
  cat "$TMP/warm-$N.summary" >> "$TMP/warm-ladder.txt" 2>&1
  DELTA=$(grep -o 'delta=[0-9-]*' "$TMP/warm-$N.summary" 2>/dev/null | cut -d= -f2 | head -1)
  if [ "${DELTA:-0}" -gt "$STOP" ]; then echo "STOP: delta=$DELTA > $STOP MiB" >> "$TMP/warm-ladder.txt"; break; fi
done
echo "Ladder finished" >> "$TMP/warm-ladder.txt"
