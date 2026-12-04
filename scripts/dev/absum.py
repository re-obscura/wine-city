#!/usr/bin/env python3
"""absum.py <waveN> [skip_seconds_after_heavy=90] — a table of the waveN run
from its log and memory samples (files in WINE_CITY_TMP, default /tmp/wine-city)."""

import re, sys, statistics as st

N = sys.argv[1]
SKIP = int(sys.argv[2]) if len(sys.argv) > 2 else 90
TMP = __import__("os").environ.get("WINE_CITY_TMP", "/tmp/wine-city")
ansi = re.compile(r"\x1b\[[0-9;]*m")
rows = []
for line in open(f"{TMP}/{N}.log", errors="replace"):
    if "draws/frame" not in line:
        continue
    line = ansi.sub("", line)
    m = re.search(
        r"(\d+):(\d+):(\d+)\.\d+Z\s+\w+\s+\S+:\s+(\d+\.\d+) fps, (\d+\.\d+) ms/frame \((\d+\.\d+) preparing:.*?; (\d+\.\d+) on the GPU; (\d+\.\d+) copying back.*?\), (\d+) draws/frame, dropped (\d+) without",
        line,
    )
    if not m:
        continue
    h, mi, s = int(m[1]), int(m[2]), int(m[3])
    rows.append(
        (
            h * 3600 + mi * 60 + s,
            float(m[4]),
            float(m[5]),
            float(m[6]),
            float(m[7]),
            float(m[8]),
            int(m[9]),
            int(m[10]),
        )
    )
if not rows:
    print(N, ": no frame lines")
    sys.exit(1)
import os

w = (
    open(f"{TMP}/{N}-watch.log").read()
    if os.path.exists(f"{TMP}/{N}-watch.log")
    else ""
)
hm = re.search(r"heavy frames at (\d+):(\d+):(\d+)", w)
if hm:
    heavy = int(hm[1]) * 3600 + int(hm[2]) * 60 + int(hm[3])
    t0 = rows[0][
        0
    ]  # the log is UTC, the watcher's hours are local: align by the offset
    off = (heavy - rows[0][0]) % 86400
else:
    off = 0


def use(r, lo, hi=None):
    t = (r[0] + off) % 86400
    return t >= lo and (hi is None or t < hi)


win = [r for r in rows if use(r, (rows[0][0] + off + SKIP) % 86400)]
allg = [r for r in rows if off == 0 or use(r, (rows[0][0] + off + 10) % 86400)]


def med(i, rs):
    return st.median(r[i] for r in rs) if rs else float("nan")


def show(name, rs):
    if not rs:
        print(f"{name:26} empty")
        return
    n = len(rs)
    print(
        f"{name:26} n={n:3} fps {med(1, rs):5.2f}  ms/frame {med(2, rs):6.1} = prepare {med(3, rs):5.1f} + GPU {med(4, rs):6.1f} + back {med(5, rs):5.1f}  draws {med(6, rs):5.0f}  dropped {med(7, rs):3.0f}"
    )


print(f"== {N}: {len(rows)} lines, heavy frames: {'yes' if hm else 'no'}")
show("whole run", allg)
show(f"after +{SKIP} s", win)
lo = [r for r in win if r[6] < 3900]
hi = [r for r in win if r[6] >= 3900]
show("  frames < 3900 draws", lo)
show("  frames >= 3900 draws", hi)
try:
    mem = [l.split() for l in open(f"{TMP}/{N}-mem.log") if "rss_MB" in l]
    g = lambda k: [int(x.split("=")[1]) for x in mem for x in [x] if k in x]
    vr = [
        int(l.split("vram_MB=")[1].split()[0])
        for l in open(f"{TMP}/{N}-mem.log")
        if "vram_MB=" in l
    ]
    av = [
        int(l.split("avail_MB=")[1].split()[0])
        for l in open(f"{TMP}/{N}-mem.log")
        if "avail_MB=" in l
    ]
    rs = [
        int(l.split("rss_MB=")[1].split()[0])
        for l in open(f"{TMP}/{N}-mem.log")
        if "rss_MB=" in l
    ]
    print(
        f"memory: game RSS max {max(rs)} MB, available min {min(av)} MB; VRAM: median {st.median(vr)} MB, max {max(vr)} MB (card 6144)"
    )
except Exception as e:
    print("memory: no data", e)
