<div align="center">

# Measurements: method and runs

*Open numbers. Open lab notebook. No hype.*

<br>

[**What a run is**](#-what-a-run-is) &ensp;·&ensp;
[**Protocol**](#-the-protocol) &ensp;·&ensp;
[**Frame line**](#-the-frame-line) &ensp;·&ensp;
[**Facts**](#-facts-behind-the-method) &ensp;·&ensp;
[**29 November**](#-runs-29-november-and-the-night) &ensp;·&ensp;
[**30 November**](#-runs-30-november) &ensp;·&ensp;
[**Refuted**](#-refuted-by-measurement) &ensp;·&ensp;
[**Confirmed**](#-confirmed)

</div>

<br>

> [!NOTE]
> Source: the Russian notes `measurements.md` and `runs.md` plus the 30 November
> run logs. Everything here was measured, not estimated. Reference machine:
> Ryzen 7 5700G (8C/16T), RTX 2060 6 GB, 30 GB RAM, Fedora, GE-Proton 11-14
> (vkd3d-proton `vkd3d-1.1-5769-gcae8353ed`, view-tree patch), output 1280×720
> at render scale 0.75 (960×540 internal), Series S profile. One machine.

---

## ▍ What a run is

A run is one launch of the title on a key script (`VICTORY_KEYS`, Enter at 30,
38, 46 … 86 s — every 8 s), read from the per-frame line. A run lasts 9–14
minutes: ~6 minutes of world load, the rest of scene. After the reference scene
fails, the title renders the frozen scene under the fail screen (about
3 800–4 000 draws) — a static load for A/B. Snapshots and memory (system and
VRAM) are taken every 2 s. Numbers are medians over draw-count ranges of
5-second log rows.

The boat scene line is `N fps, X ms/frame (A preparing…; B on the GPU; C
copying back…)`: A is CPU preparation, B is the time the frame's thread spent
at the fence, C is landing (copy-back).

---

## ▍ The protocol

- one change at a time, same save, same spot;
- compare by draw-count range, never by wall clock: the scene drifts between
  runs by more than the effect;
- the noise of a single run is ±10–15 %, so a change below 5 % is not a
  result;
- prefer counters from inside the runtime (GPU stamps, copies, compares) over
  external tools;
- for anything below ~30 % use the in-run A/B (`VICTORY_AB=<s>,<switch>`):
  phases cycle every combination of the switches, each phase prints its own
  median, p90 and draw count; fit a model over the phases instead of comparing
  their medians;
- every speed result is paired with a picture check by eye — an A/B fit of
  R² 0.956 once described a broken picture (see `journal.md`, 30 Nov 10:30).

Worked example (29 Nov, three runs, same route, ~1,450 draws): 62.4 / 67.8 /
69.8 ms — the spread exceeds the differences; the in-run A/B later put both
switches at −2.1 and −3.8 ms, which is the number to trust.

---

## ▍ The frame line

```
frame = fixed + price × draws

29 Nov, start:  fixed ≈ 85–104 ms   price ≈ 15–23 µs
30 Nov, end:    fixed ≈ 44–50 ms    price ≈ 19–24 µs
```

In-run A/B model (30 Nov, 14 phases, 1,383–3,851 draws):
`frame = 29.5 + 29.6·draws − 2.1 (refresh skip) − 3.8 (barrier skip)`,
R² = 0.893. Batch/slab model (30 Nov, 10:30):
`frame = 23.5 + 43.3·draws − 3.9 (batch) − 6.5 (slab)`, R² = 0.956.

---

## ▍ Facts behind the method

| claim | number | how |
|---|---|---|
| pixels are nearly free | 853×480 → 1280×720 costs **+5 %** of the frame | A/B, same scene |
| system memory is 20× slower for the GPU | same texture: 5.6 ms in VRAM, 113.7 ms in RAM | bare-Vulkan bench |
| a bare draw is cheap | 5,000 trivial draws = 0.05 ms | bare-Vulkan bench |
| the GPU is not idle | ~98 % busy at 40 W of 160 | `nvidia-smi`, runtime counter |
| the bus is the wall on 6 GB | BAR1 = 256 MiB, no Resizable BAR | `nvidia-smi`, `lspci` |
| two teams, two cards | RX 9070 XT under Proton: 3.7 fps median; RTX 4070 SUPER on Windows: 24 fps median | two independent teams' reports |

---

## ▍ Runs, 29 November and the night

| # | change | draws | frame, ms | fps | note |
|---|---|---|---|---|---|
| 0 | baseline | 4,100 | 162 | 6.2 | "on the GPU" 112 is a fence wait, not GPU work |
| 0.5 | `PORT_CONSTANTS=0`, `CARD_AWAKE=0`, `GPU_RO_SKIP=1` | 1,450 | 114 | 8.8 | GPU 112 → 33–52 from the constants port alone |
| 1 | `TEXTURE_GUARD=1`, budget 4864, `BURY_ASIDE`, AVX2, landing pool | 3,052 | 162.7 | 6.1 | textures 139 → 25 MB; `no card copy` 0 |
| 2 | `FETCH_BATCH=3` | 2,700 | 184 | 5.4 | rejected: `1.0 landings to a fetch` |
| 3 | `TEXTURE_POOL=1`, `TEXTURE_BUDGET=2400` | 3,828 | 206 | 5.4 | fixed 101 → 70 ms, draw price 24 → 36 µs: `no room` every frame |
| 4 | budget 5081, `ROOM_REAL=0`, targets 3072 → 1024, 64 KiB windows, `TEXTURE_STAGE_MS=8` | 3,901 | **152.2** | **6.6** | −22 % at equal draws |
| 5 | folded wave64 by names + `WAVE_WHY` | — | crash `+0x23cf683` — `WAVE_WHY` is the cause | | |
| 5b | folded by names, no `WAVE_WHY` | 2,990 | 158.3 | 6.3 | sun stripes and hair blocks gone; 0 crashes |
| 6 | `TEXTURE_BUDGET=2400`, pool on | 3,125 | 231.9 | 4.3 | blacks fewer (`no room` 96 → 27), preparing 115 → 166 |
| 7 | `TEXTURE_BUDGET=1200`, pool on | 3,363 | 192 | 5.2 | blacks return — the limit is the cause, not the pool |
| 8 | `TEXTURE_BUDGET=1800`, pool off | 2,981 | 159.9 | 6.3 | `no room` 45 |
| 10 | `ASYNC_SUBMIT=1`, `JOIN_PARTS=16`, `SUBMIT_FRAMES=2`, `FETCH_BATCH=4` | 2,708 | 152.1 | 6.6 | submits 39 → 14, wait 37 → 2 ms, but copies 50–65 ms and stalls to 1,253 ms |
| 12 | `PORT_CONSTANTS=1`, `INPLACE_CONSTANTS=1` | 1,137 / 2,606 | 56.9 / 111.4 | **17.6 / 9.0** | breakthrough: preparing 119–135 → 50–97; 174 MB not copied |
| 13 | `OUTPUT=960x540` | — | crash `0x80000003` — the mode is not in the engine's list | | |
| 13b | `OUTPUT=1280x720` + `RENDER_SCALE=0.75`, mip caps 512/256 | 1,550 / 3,316 | 77.7 / 143.8 | 12.9 / 7.0 | `no room` 88, dropped 144 |
| 14 | heap-sync quartet, `PASSES_HOT`, caps 512/256 | 1,660 / 3,232 | 82.4 / 117.7 | **12.1 / 8.5** | caps worked: 768 copies (was 1) |
| 16 | 8 uploads per pass, sparse, caps 256/128 | 1,553 / 2,678 | 91.7 / 151.2 | 10.9 / 6.6 | queue 11,207 due, oldest 803 frames |
| 18 | sparse off, rest as 16 | — | 177–355 | 2.8–5.6 | 17,712 wait for memory — VRAM, not disk |
| 19 | revert to 14 + NVMe (7 rpf off HDD) | 1,541 / 3,078 | 74.5 / 143.6 | **13.4 / 7.0** | waiting-for-memory 2,163 → 380; fps unchanged by the disk |
| 20 | `JOIN_BARRIERS=1` | 3,110 / 3,478 | 120.7 / 128.5 | **8.3 / 7.8** | 2,289 → 2,039 calls, 2.4 ms |
| 21 | descriptor sync in blocks (×64 fewer `rep movsb`), `LAND_OFF_FRAME` | 3,223 | 131.9 | 7.6 | heap round 28.2 ms on its own thread; the frame waits 3.87 ms |
| 22 | `SEND_SPARE_MB` 32 → 256 | 1,449 / 3,204 | **62.4** / 135.2 | **16.0** / 7.4 | `send::take` 24.5 → 1.85 ms |
| 23 | `BARRIER_SKIP=1` | 1,488 / 2,670 | 67.8 / 117.8 | 14.7 / 8.5 | 217 of 742 global UAV barriers skipped |
| 25 | `REFRESH_SKIP_EMPTY=1`, `ASK_SKIP=1` | 1,458 | 70.4 | 14.2 | refreshes 25.8 → 8.3 ms; `ASK_SKIP` inert |
| 27 | in-run A/B `REFRESH_SKIP_EMPTY,BARRIER_SKIP` | 1,383–3,851 | — | — | model above, R² 0.893 |
| 28 | `LOD_SCALE=0.35 SMALL_CULL=4.5 VEHICLE_LOD_BIAS=1.5` | 2,585 / 5,004 | 150.4 / 189.8 | 6.6 / 5.3 | rejected: draws unchanged, frame worse |
| 31 | `EARLY_TEXTURES_MS=0 BAKE_TEXTURES_MS=0` | 1,429 / 3,375 | 68.2 / **83.0** | 14.7 / **12.0** | `bags` 10.5 → 0.1 µs/draw |
| 32 | bake predicate cached; 18-stage split | 1,470 / 3,088 / 5,447 | 64.1 / 91.0 / 143.1 | 15.6 / 11.0 / 7.0 | `slotcopy` 11.2, `slotread` 12.9, `record` 5.2 µs |
| 33 | table caches `TABLE_SAME`, `SHARED_TABLES`, `PARK_TABLES` | 1,418 / 2,704 / 3,269 / 4,990 | **62.0** / 102.3 / **106.7** / 135.0 | **16.1** / 9.8 / **9.4** / 7.4 | stale-table writes 880,897 skipped; fresh tables 9,191 made, 0 found ready |
| 34 | + `SEND_WB=1 SEND_FAST=1` | 1,380 / 2,703 / 3,506 / 4,531 | 67.7 / 116.5 / 121.9 / 111.3 | 14.8 / 8.6 / 8.2 / 9.0 | worse than 33 everywhere but 4,000+; reverted |

Ranges are the only honest comparison when the scene drifts: wave32 vs wave33
at 3,000–4,000 draws is 188.2 → 106.7 ms (+76 % fps at that range).

---

## ▍ Runs, 30 November

| # | change | draws | frame, ms | fps | note |
|---|---|---|---|---|---|
| 36–40 | heap granularity, batch+slab, guards, scoped barriers | see `journal.md` | 59.4–133.4 | 7.5–16.8 | batch/slab break correctness (GPU 40–65 ms); scoped barriers worse |
| 59 | counters window (`TABLE_WHY`-era) | 22,078 | — | — | 330,483 fresh tables (15/draw); 2,054,251 slots in 231,473 calls |
| 62–64 | — | — | — | — | numbers invalid: the shader-cache codec dropped the promoted list; wave64 crashed |
| 66 | `TABLE_WHY=1 DRAW_PARTS=1`, promotion off, cold caches | 3,654–5,445 | — | 3.8–8.0 | fresh-table analysis; perf: ours 37.5 %, game 26.5 %, driver ~22 % |
| 70 | base, budget 5081 (83 %) | 3,800–4,000 | 39.4 + 91.1 + 20.6 | 6.00 | `no room` 394; VRAM 5,594–5,736 MiB |
| 71 | `VICTORY_CARD_BUDGET_MB=3379` (55 %) | static window (+330 s) | 6.00 → 7.60 fps | GPU 91 → 74 ms | `no room` 394 → 0; frames under 3,900 draws: GPU 46.5 → 22.8 ms, 7.8 → 10.2 fps |
| 72 | 3379 + paired wave64 (water back) | 3,974 | 37.8 + 76.8 + 16.2 | 7.30 | vs 7.60 without water: water costs ~4 % |
| 73 | A/B + `GPU_STAMPS` + `CARD_SPANS` | 3,810–3,834 | 39.3 + 70.3 + 15.2 | 7.80 | `BARRIER_SKIP` −0.3 %; `PORT_GUARD` ≈ −6.5 %; GPU 97 % busy, `utilization.memory` 6 % |
| 74 | diagnostics + `GPU_TIMING=1` | — | 182 ms of GPU time | — | indirect 86.8, dispatch 80.4, mesh 7.4, draw 2.1 ms; `CS_CloudMultiScatteringCache` 27.1 |
| 77–78 | `SHADER_LOOP_LIMIT` 1,024 and 65,536 (diag) | — | — | — | both crash on world entry: an honest loop longer than 64 K iterations exists |
| 80 | upstream release v2026.11.29.02 + `VICTORY_POKE` | 4,562–5,247 | 85.8 + 60.4 + 95.2 | 4.00 | the 15 lines of 4,500–5,300 draws after +330 s; all lines after +330 s 4.30 fps; VRAM 93 %; `no room` 99; dropped 285 |
| 81 | this build, fresh data dir, same camera | 4,576–5,176 | 48.2 + 8.1 + 37.6 | **10.70** | the same 15 lines; all lines after +330 s 9.80 fps; landing 40–50 ms (24–30 MB); dropped 293 |
| 82 | `VICTORY_SINGLE_BACKEDGE=1`, one run | — | — | — | both refused pipelines created (`fdd56d97a806bcca`, `ef154ebc9e03d1b1`); crash at world entry: 34 s without a frame while 1 300+ pipelines compile, then the watchdog → `0xc0000005` `+0x23cf683`; snapshot unchecked |

---

## ▍ Refuted by measurement

| change | why |
|---|---|
| `RELAY=1` | frame 248 vs 163 ms, GPU 167 vs 38 — two frames in flight are required |
| `FETCH_BATCH` 3–4 | the batch does not assemble: `1.0 landings to a fetch` |
| `ASYNC_SUBMIT` + `JOIN_PARTS` | more lists in the air → copies +30 ms, stalls to 1.2 s |
| `TEXTURE_POOL=1` (as tested then) | +40 ms (192 vs 152) |
| `TEXTURE_BUDGET=1200` | black textures |
| `TEXTURE_BUDGET=2400` without the refresh fix | +51 ms of preparation |
| `series-x` instead of `series-s` | the picture unchanged, the cost higher (more meshes, LOD 0.75) |
| `LEVELS_ON_DEMAND=1` (sparse) | textures 30–66 ms instead of 6–12: `UpdateTileMappings` per level |
| `LAND_OFF_FRAME=1` | 0.1 waits of 38 — `RELAY=2` + `LATE_WAIT=2` already took it off the frame |
| `LOD_SCALE`/`SMALL_CULL`/`VEHICLE_LOD_BIAS` | draws 2,585 vs 2,699; frame 150.4 vs 112.7 — worse |
| `SEND_WB=1` (write-back heap) | worse than wave33 in every range; `copies` did not fall |
| `PORT_CBV` (raw views) | 2,184 of 8,741 constants not 16-byte aligned — raw views cannot express them |
| `VICTORY_DYNAMIC_FLOOR=131072` | fresh tables −24 %, frame worse: copies traded for fence waits |
| `SHADER_LOOP_LIMIT` 1,024 / 65,536 | both crash the game; a longer honest loop exists |
| `COPY_MODE=none` | the game reads stale memory and changes behavior — not an upper bound of landing's prize |

---

## ▍ Confirmed

| change | effect |
|---|---|
| `PORT_CONSTANTS=0` | GPU 112 → 33–52 ms |
| `TEXTURE_GUARD=1` | textures 139 → 25 MB, −32 ms |
| system budget (5081) + `ROOM_REAL=0` | refusals → 0; GPU 72.6 → 37.6 ms |
| targets reserve 3072 → 1024 | more textures fit; walls stop being black |
| folded wave64 by names | sun stripes and hair blocks; GPU not higher |
| `INPLACE_CONSTANTS` | preparing 119–135 → 50–97 ms |
| `JOIN_BARRIERS` | 2,289 → 2,039 calls, 2.4 ms |
| `BARRIER_SKIP` | 217 of 742 global UAVs skipped; −3.8 ms by model |
| descriptor sync in blocks | `rep movsb` 2.6 M → 40,856 (×64) |
| `SEND_SPARE_MB=256` | `send::take` 24.5 → 1.85 ms |
| `REFRESH_SKIP_EMPTY` | refreshes 25.8 → 8.3 ms; −2.1 ms by model |
| bake-predicate cache | `bags` 10.5 → 0.1 µs/draw |
| table caches (wave33) | +76 % fps at 3,000–4,000 draws |
| slab fix after the audit | 2–3k draws −20 %, 4–6k −14 % |
| card budget 55 % (wave71) | `no room` 394 → 0; 6.00 → 7.60 fps and GPU 91 → 74 ms in the static window (+330 s); frames under 3,900 draws: GPU 46.5 → 22.8 ms, 7.8 → 10.2 fps |
| paired wave64 (wave72) | water back for ~4 % fps |
| 55 % + in-place constants + ports | 10.7 fps against 4.0 of the upstream release in frames of 4,500–5,300 draws (9.8 against 4.3 over all frames after +330 s), same scene, camera and machine (waves 80/81) |

---

<div align="center">

*wine-city · measured, not promised*

</div>
