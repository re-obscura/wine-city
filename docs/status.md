<div align="center">

# Status

### Where the tree stands now — the honest frame, the walls, and the gates ahead

*Open numbers. Open lab notebook. No hype.*

<br>

[**Honest frame**](#-the-honest-frame) &ensp;·&ensp;
[**Walls**](#-the-walls) &ensp;·&ensp;
[**Frame generation**](#-frame-generation-experimental-parked) &ensp;·&ensp;
[**What is open**](#-what-is-open-in-order)

</div>

<br>

Updated 4 December 2026, late. One machine: Ryzen 7 5700G, RTX 2060 6 GB, 30 GB RAM, Fedora, GE-Proton
11-14, output 1280×720 at render scale 0.75 (960×540 internal), Series S. Every run is 480 seconds.

Late 4 December: 445 stays the honest reference — **10.80 / 92.4 ms at 3,367 draws**
(prep 47.7, GPU 13.9, back 12.5). FG on the 445 profile (471) reads 10.30 / 96.8
honest with 12.8–14.0/s presented. The descriptor shakedown is not a verdict yet:
472c (warm) ran 480 s without a hang but its 8.95 / 112 are invalid (`making 232`);
473b is a cold start (2,626 translations, `making 458`) that stopped at 263 s at 10 W.

---

## ▍ The honest frame

### ◆ Wave by wave

| wave | build / flags | fps | frame | prep | GPU | back | draws |
|---|---|---:|---:|---:|---:|---:|---:|
| 421 | stack control | 10.20 | 98.2 | 43.9 | 14.4 | 17.1 | 3667 |
| 423 | `+WC_NO_BACK=1` | 10.30 | 97.3 | 44.1 | 11.1 | 9.6 | 3421 |
| 424 | `+profile env` | 10.00 | 100.4 | 51.0 | 22.8 | 6.9 | 3469 |
| 430 | `real-ports` control | 9.80 | 102.4 | 46.8 | 13.3 | 16.1 | 3072 |
| 431 | `+GUARD_LATER=1 PORT_GUARD=1` | 10.90* | 91.4* | 49.6 | 2.7 | 15.9 | 2798 |
| 445 | `ORDER=0`, `PREP_THREADS=4` | **10.80** | **92.4** | 47.7 | 13.9 | 12.5 | 3367 |
| 471 | 445 + FG `FG_DEFER=1` | 10.30 | 96.8 | 54.6 | 5.0 | 13.3 | 3369 |
| 493 | arena control (arena off) | 10.00 | 100.0 | 51.8 | 7.5 | 16.0 | 3353 |
| 496 | `WATCH_ARENA=1 WATCH_CHUNK_MB=0` | **10.80** | **93.0** | 51.9 | 5.2 | 14.5 | 3494 |
| 472c | descriptor shakedown, warm (`making 232`) | 8.95* | 112* | — | — | — | — |
| 473b | descriptor shakedown, cold (`making 458`) | 4.45 | 225 | — | — | — | — |

**496 is the first measured effect of the write-watch arena.** `ask_once` falls from 12.5 to **8.0 ms**
and `GetWriteWatch` from 842 to **690** calls a frame; the heavy line reads **10.7 / 93 ms at 3,640
draws** against 445's 10.3 / 97 at 3,458. The rest of the flat tax is unchanged. The arena is a
sub-allocation of the runtime's write-watched reservations; it is off by default, and the only stable
setting is `VICTORY_WATCH_CHUNK_MB=0` with the default 64 MiB allotment. `CHUNK_MB=8` and a 2 GiB
allotment both ended in the GPU spin and are not used.

> [!WARNING]
> \*431's end line reads 10.90 / 91.4, but the eight-minute summary is 9.9 / 100 and the run stopped
> producing frames at 304 s. The scene was 274 draws lighter and the GPU 2.7 ms: **not a clean win**.
> The guard mechanism itself works — 2.2 ms waiting for the shared lock, 200.6 blocks made read-only by
> the side thread — but the total prep did not fall.
> \*472c's 8.95 / 112 are invalid: translations were still in the window (`making 232`). 473b is a cold
> start (2,626 translations, `making 458`, stop at 263 s) — neither measures promotion.

**Light scenes:** the frame line peaks at **21–22 fps around 1,400 draws** — 21.7 at 1,426
(wave 423), 20.9 at 1,443 (wave 432). This is a peak, not a 480-second median: the medians of the
same runs are 9.8–10.9 fps at 3,000+ draws. The peak is useful for the shape of the frame, not as a
sustained claim.

**24, as of late 4 December: a plan, not a fact.** 24 fps is 41.6 ms. 445 is
92.4 = prep 47.7 + GPU 13.9 + back 12.5 + rest 18.3 at 3,367 draws. With
preparation at **zero**, GPU + back + rest is already **44.7 ms** — 22.4 fps,
and that is the ceiling before a single draw is prepared. The wall is the flat
tax of emulation, not the per-draw table: promotion priced at prep 77.5 at half
the draws and ended in Xid 109; every concurrency lever tried (mesh batch,
folded joins, port #6) ended in the same GPU spin (100 % GPU, 0 % memory,
~34 W, 1650 MHz). The pointer model is already ~95 % in the tree — the shader
computes its own slot via `createHandleFromHeap`, base in user data — so what is
missing is catalog/residency, not fps: 246 fresh tables / 824 slots a frame ≈
1–2 ms. The old 24 µs/draw figure predates `TABLE_SAME` and is stale. The plan:
prep 47.7 → ~12 (`ask_once` 12.5 → 8.0 measured with the arena, 2–3 not reached, copies 8–13 → 3, textures 5–7 → 3, heap
sync 3–7 → 1), back 12.5 → 5–7 (lazy landing), rest 18.3 → 5–7 (batched record),
GPU 13.9 (45–70 heavy) → a loop-exit marker; ~38 ms ≈ 26 fps, **unproven**. The
title's low preset measured −10 ms on a 2060 and resolution is not the wall.
**The honest ceiling stays ~11 fps (15 in the lightest scenes) until the
GPU-hang root cause is fixed and the marker is measured.** Wave 471's 10.30 is
the honest render with FG on; FG presented 12.8–14.0/s on top.

**What is measured and kept:** the 6 GB card budget (55 %, 3,379 MB) removes refusals and gives +27 %
over the 83 % budget in the frozen scene (waves 70/71); the paired wave64 form; `MESH_LAUNCH`
(6.5–6.9 → 9.5–10 fps in waves 350/351); `PREP_THREADS=4` (prep 54.8 → 46.8, frame 104.5 → 97.7,
9.55 → 10.20); `WC_NO_BACK` (back 17 → 7–10 ms, but no net fps). Against the upstream release in the
same scene the tree is about 2.7× (waves 80/81).

**What did not move:** the descriptor lock and raw keyboard input (default-on in `real-ports`) left the
control flat; `GUARD_LATER` removed a 2.2 ms guard wait but not the prep; the profile environment
(`TEXTURE_GUARD=0`, `LEVELS_ON_DEMAND=1`, `PORT_CBV=1`, `MAP_THREADS=1`) did not beat the control.

---

## ▍ The walls

A frame at 3,000 draws is about 100 ms. To reach 24 honest fps the budget is 41.7 ms: CPU (prep) ≤33
and GPU ≤35. In heavy scenes the GPU alone is 53–75 ms (indirect dispatch 24.65, clouds/sky 23.7 in
the diag split), and the CPU prep is 44–61. Both have to fall; batching one of them is not enough.

Public 6 GB class: Turing **14 fps** on an RTX 2060 / 2600X (Windows), Didgori 10–12 (2060 Mobile),
LITE 6.9 (4 GB). The 20–25 fps builds are 12–64 GB Windows or private. This tree is in the 6 GB class,
on Linux, with the numbers open.

---

## ▍ Frame generation (works, bonus only)

The 2060 renders, the Vega 8 generates and presents. Fixed x2 (R-G-R), depth chosen by the motion size,
copy compose, queue latency. Wave 463 still paid 50 ms in the scene capture; `VICTORY_FG_DEFER=1`
(`0f31548`, 4 December) records the capture at present, submits it late and reads after the host
fence, so `scene_sync` fell to **0.06–0.17 ms** and the title stopped paying the settle.

Two live gates, both 480 s without a hang:

- 470, 1080p scene: rendered 7.2–7.4/s, **presented 12.4–13.0/s (×1.7)**, ok 31–32 / none 0–1.
- 471, 445 profile: honest 10.3 / 96.8, **presented 12.8–14.0/s** at 8.2–8.4 rendered,
  `scene_sync` 0.17 ms, compose 8.6, added latency 51–132 ms.

FG is now a real gain over 10.8 honest, but ×1.7, not ×2, and it is a bonus path: it does not replace
honest work. The menu still spikes `radeon_compose` (up to 307 ms) where there is nothing to generate.
Details: [lab/runs-2026-12-04.md](lab/runs-2026-12-04.md).

---

## ▍ What is open, in order

1. **12 honest** — mesh-batch (`dc4a97f`) merged and measured; residency A/B (`VICTORY_MEMORY_CARD_MB`
   0/2048); `CARD_BUFFERS_MB=1400` + queue/resident flags from Turing; `LAND_THREADS=3`.
2. **15 honest** — the same, plus the title settings (LOD 0.5, smallCull 2, ssro 1, water SSR off)
   only with the picture checked and the user's consent; a separate copy queue for the FG readback.
3. **24 honest** — a plan, not a fact: cut the flat tax (prep 47.7 → ~12, back 12.5 → 5–7,
   rest 18.3 → 5–7) and attack GPU 13.9 (45–70 heavy) with a loop-exit marker; ~38 ms ≈ 26 fps
   on paper. The pointer model is ~95 % in the tree; the gap is catalog/residency, not fps.
   First measure the GPU-hang root cause (one bug, four triggers, `INDIRECT_WINDOW=0` as the
   discriminator) — without that, heavy scenes stay at 13–18.

The lever register is [lab/levers.md](lab/levers.md). Do not re-propose a `rejected` lever without new
evidence; the ABI/tables question is closed with numbers there.

---

<div align="center">

*wine-city · measured, not promised*

</div>
