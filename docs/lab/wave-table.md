<div align="center">

# Wave table (queue results)

### Every measured wave, its frame split and its stop reason

*Open numbers. Open lab notebook. No hype.*

<br>

[**Best**](#-10-best-by-fps) &ensp;·&ensp;
[**Worst**](#-5-worst-by-fps) &ensp;·&ensp;
[**Reading it**](#-reading-it)

</div>

<br>

> [!NOTE]
> Source: `coldstart/tmp/queue-results.txt`, parsed by `wave-table.csv`.

- **119 unique waves**, 90 (12-01 01:33) → 420 (12-03 11:53).
- Status: **TIMEUP 87, HANG 24, ended by hand 8**; no CRASH or "heavy scene stable" lines.
- Metrics are the `last 5 minutes, all` block, falling back to `PROVAL` when it is
  absent. Eleven waves have no metrics at all — the run ended before a stats line:
  **100, 327, 334, 352, 370, 381, 382, 395, 410, 411, 420** (352 and 395 also have
  no VRAM/power line).

---

## ▍ 10 best by fps

| wave | label | fps | frame ms | prep+GPU+back | draws | dropped | status |
|---:|---|---:|---:|---|---:|---:|---|
| 326 | thin | 16.20 | 61.7 | 44.7+5.7+14.6 | 1440 | 160 | TIMEUP |
| 303 | dstorage-workers-6 | 13.85 | 73.6 | 45.5+3.5+12.8 | 1506 | 163 | ended by hand |
| 340 | vert-same | 12.10 | 82.8 | 50.8+3.0+13.5 | 1503 | 189 | HANG |
| 208 | ask-skip | 11.60 | 86.3 | 55.8+3.8+13.1 | 1851 | 178 | HANG |
| 325 | async-submit | 11.35 | 88.1 | 47.9+6.5+15.8 | 2628 | 146 | HANG |
| 123 | submit-frames-2 | 11.30 | 88.3 | 44.9+4.8+15.9 | 2649 | 149 | HANG |
| 310 | control-fix | 11.20 | 89.8 | 56.2+2.2+13.4 | 1848 | 161 | HANG |
| 344 | vkd3d-no-staggered | 11.20 | 89.4 | 47.7+4.5+14.8 | 2563 | 157 | HANG |
| 105 | range-memo | 11.10 | 89.9 | 48.5+3.8+13.9 | 1754 | 160 | HANG |
| 120 | port-guard | 11.10 | 90.0 | 45.7+5.5+17.8 | 2682 | 152 | HANG |

---

## ▍ 5 worst by fps

| wave | label | fps | frame ms | prep+GPU+back | draws | dropped | status |
|---:|---|---:|---:|---|---:|---:|---|
| 376 | dirty-scan | 1.60 | 625.7 | 603.8+8.0+65.7 | 3454 | 143 | TIMEUP |
| 319 | fill-title | 2.50 | 399.2 | 258.6+0.0+53.5 | 3280 | 143 | TIMEUP |
| 415 | up-warm2 | 4.50 | 224.1 | 43.0+165.0+15.8 | 3567 | 109 | TIMEUP |
| 351 | mesh-launch-0-warm | 6.95 | 144.2 | 38.8+53.2+13.6 | 3516 | 122 | TIMEUP |
| 324 | card-batch | 7.30 | 136.7 | 48.2+30.0+4.7 | 3537 | 118 | TIMEUP |

---

## ▍ Reading it

- Scenes, binaries and days differ, so the fps ranking is only a pointer; compare
  by draw-count range, as `measurements.md` says. A HANG row can look fast because
  its last five minutes are a light scene before the stop.
- `xid` is the driver's count over the **last 45 minutes**, not necessarily this
  wave: wave 420 shows 1 from wave 402's Xid 109, while 420 itself crashed on
  `Failed to allocate upload buffer`.
- `dropped` is the title's dropped draws, not lost frames of the pacer.

---

<div align="center">

*wine-city · measured, not promised*

</div>
