#!/usr/bin/env python3
"""abphases.py <waveN> — the result of the in-game A/B (VICTORY_AB): by phases
and by bits (files in WINE_CITY_TMP, default /tmp/wine-city)."""

import re, sys, statistics as st
from collections import defaultdict

N = sys.argv[1]
TMP = __import__("os").environ.get("WINE_CITY_TMP", "/tmp/wine-city")
ansi = re.compile(r"\x1b\[[0-9;]*m")
pat = re.compile(
    r"A/B phase (\d+) bits (\d+) on \[([^\]]*)\]: (\d+) frames, mean ([\d.]+) ms, median ([\d.]+), p90 ([\d.]+), (\d+) draws a frame"
)
rows = []
for line in open(f"{TMP}/{N}.log", errors="replace"):
    if "A/B phase" not in line:
        continue
    m = pat.search(ansi.sub("", line))
    if m:
        rows.append(
            (
                int(m[1]),
                int(m[2]),
                m[3],
                int(m[4]),
                float(m[5]),
                float(m[6]),
                float(m[7]),
                int(m[8]),
            )
        )
if not rows:
    print(N, ": no A/B lines")
    sys.exit(1)
names = (
    [x.strip() for x in sys.argv[3].split(",")]
    if len(sys.argv) > 3
    else sorted({w for r in rows for w in r[2].split()})
)
assert names, (
    "switch names not found: pass them as the third argument in the VICTORY_AB order"
)
skip = (
    int(sys.argv[2]) if len(sys.argv) > 2 else 0
)  # how many first phases not to count (warm-up)
print(
    f"== {N}: {len(rows)} phases, switches {names}"
    + (f", first {skip} phases skipped" if skip else "")
)
print(
    f"{'phase':>4} {'bits':>4} {'frames':>6} {'median':>7} {'p90':>7} {'draws':>5}  on"
)
for r in rows[skip:]:
    on = [names[i] for i in range(len(names)) if r[1] >> i & 1]
    print(
        f"{r[0]:>4} {r[1]:>4} {r[3]:>6} {r[5]:>7.1f} {r[6]:>7.1f} {r[7]:>5}  {', '.join(on) or '-'}"
    )
by = defaultdict(list)
for r in rows[skip:]:
    by[r[1]].append(r)
print("--- by bits (median of medians, ms; draws/frame):")
for bits in sorted(by):
    rs = by[bits]
    on = [names[i] for i in range(len(names)) if bits >> i & 1]
    print(
        f"  bits {bits:>2} n={len(rs):>2}: median {st.median(x[5] for x in rs):6.1f} ms, p90 {st.median(x[6] for x in rs):6.1f}, draws {st.median(x[7] for x in rs):5.0f}  {', '.join(on) or '-'}"
    )
for i, name in enumerate(names):
    off = [r[5] for r in rows[skip:] if not (r[1] >> i & 1)]
    on_ = [r[5] for r in rows[skip:] if (r[1] >> i & 1)]
    if off and on_:
        a, b = st.median(off), st.median(on_)
        print(
            f"  {name}: off {a:6.1f} ms -> on {b:6.1f} ms ({(b - a) / a * 100:+.1f} %)"
        )
