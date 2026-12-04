<div align="center">

# Lab journal, 29–30 November 2026

*Open numbers. Open lab notebook. No hype.*

<br>

[**29 November**](#-29-november) &ensp;·&ensp;
[**Night of 29–30 November**](#-night-of-2930-november) &ensp;·&ensp;
[**30 November**](#-30-november)

</div>

<br>

> [!NOTE]
> Source: the Russian working journal (`architecture-progress.md` and the run
> logs), 29–30 November 2026. Machine: Ryzen 7 5700G, RTX 2060 6 GB, Fedora,
> GE-Proton 11-14, 1280×720 at render scale 0.75 (960×540 internal). Each entry:
> what was measured → what was seen (numbers) → what was decided. Tooling
> accidents are left out unless they carry a lesson.

---

## ▍ 29 November

### ◆ The frame has a line

- Measured: scripted runs of one scene, medians by draw-count range.
- Seen: across 1,000–7,000 draws the frame follows
  `frame = fixed + price × draws`; on 29 Nov, fixed ≈ 85–104 ms, price
  ≈ 15–23 µs. Check: 7,029 draws → 211 ms, predicted 209. The fixed part does
  not move with draws, resolution or texture size.
- Decided: compare runs by draw-count range only, never by wall clock.

### ◆ "On the GPU" was not the GPU

- Measured: `VICTORY_PORT_CONSTANTS=0` (+ `CARD_AWAKE=0`, `GPU_RO_SKIP=1`).
- Seen: the 112 ms of "on the GPU" fell to 33–52 ms at the same draws. It was
  the submit thread waiting at a fence while the GPU read the game's memory
  over PCIe, not GPU work.
- Decided: the GPU is not the wall; the CPU side is measured next.

### ◆ The first wave of fixes

- Measured: `TEXTURE_GUARD=1`, texture budget 4864, `BURY_ASIDE`, AVX2 copies,
  landing pool (wave1).
- Seen: dense scene 190.6 → 162.7 ms (5.2 → 6.1 fps); GPU 72.6 → 37.6 ms;
  texture hashing 139 → 25 MB a frame; `no card copy` refusals → 0.
- Decided: guard and budget stay on; the budget rule becomes "55 % of the card
  for ≤10 GB NVIDIA" later (see 30 Nov, wave71).

### ◆ Landing (copy-back) itemized

- Measured: per-frame phases of the landing thread.
- Seen: 23.3 MB of new bytes move through ~440 MB of traffic (19×): scan of
  copies 9.7 ms (127 MB declared, 14 MB changed — 11 %), merge 6.5 ms wall /
  28.4 ms CPU over 8 threads, read-backs 5.7 ms, guards 3.0 ms, gather 1.5 ms.
- Decided: landing is innate for an Xbox port (shader bytes must reach CPU
  memory), but its implementation is not free of duplication — none found
  (`asked for twice 0.0 MB`).

### ◆ Budget and reserve (wave4)

- Measured: budget 5081 MB, `ROOM_REAL=0`, render-target reserve 3072 → 1024,
  64 KiB windows.
- Seen: 152.2 ms at 3,901 draws (6.6 fps); −22 % at equal draws; GPU 38 →
  25.3 ms. Texture-budget probes: budget 2400 + pool → preparing 115 → 166 ms;
  1200 + pool → black textures return; 1800 without pool → `no room` 45.
- Decided: the budget above the DXGI figure is kept; the black-texture cause
  was the limit, not the pool.

### ◆ Disk removed as a suspect

- Measured: 7 rpf archives (~48 GB) moved from HDD to NVMe (wave17/19).
- Seen: "waiting for memory" 2,163 → 380 per run; fps unchanged.
- Decided: the disk was never the main cost.

### ◆ Table caches, and their limit (wave33)

- Measured: `TABLE_SAME`, `SHARED_TABLES`, `PARK_TABLES`.
- Seen: 3,000–4,000 draws 188.2 → 106.7 ms (+76 % fps at that range), but
  9,191 fresh tables made a frame and 0 found ready — they are unique per draw.
- Decided: caches stay; the fresh-table cost needs a different answer (see the
  ABI and mirror entries of 30 Nov).

### ◆ Method lesson: spread beats effect

- Measured: three runs of the same route: 62.4 / 67.8 / 69.8 ms at near-equal
  draws.
- Seen: the spread between runs exceeds the effects being measured.
- Decided: everything below ~30 % goes through the in-run A/B
  (`VICTORY_AB=<s>,<switch>`); a model is fitted over phases, not compared by
  medians.

---

## ▍ Night of 29–30 November

### ◆ Constants read in place (wave12)

- Measured: `INPLACE_CONSTANTS=1` (+ `PORT_CONSTANTS=1`).
- Seen: preparing 119–135 → 50–97 ms; 1,771 fills per frame read in place and
  174 MB of copies disappear; 17.6 fps light / 9.0 fps medium.
- Decided: adopted; the biggest single CPU win of the night.

### ◆ One draw, 18 stages

- Measured: `VICTORY_DRAW_PARTS=1`, 23,966 draws in the window (diagnostics
  build, ~1.3× inflated).
- Seen: `slotcopy` 11.2 µs/draw, `slotread` 12.9, `record` 5.2, `bagwork` 3.6,
  `rootargs` 2.7; total 28–40 µs, of which 5 µs is the draw itself — 83 % is
  setting state. The bake predicate alone (`bagcheck`) cost 10.5 µs/draw and
  fell to 0.1 once cached on the pipeline.
- Decided: the per-draw price is descriptor work, not slow `DrawInstanced`;
  the target is removing the table-per-draw.

### ◆ CPU-only fixes stop paying (30 Nov, 03:40)

- Measured: safe set (wave39) vs scoped barriers (wave40).
- Seen: at 3,000 draws the GPU takes ~22 µs/draw ≈ 66 ms ≈ 15 fps. Once CPU
  drops below that, the frame is GPU-bound; mixed results (worse frame, much
  higher "on the GPU") meant broken batching, not "CPU waits for the GPU".
- Decided: GPU-side cost (barriers, PSO runs of 3.4 draws, 205 compare/hash
  passes) becomes the next priority.

### ◆ Skip pipelines (from Neo's issue 25)

- Measured: `VICTORY_SKIP_PIPELINES` moved to numeric comparison, Neo's
  `ptfx_CS_lightAtlas_Sprite` list (one dispatch held an RTX 4090 at 141 ms).
- Seen: 2,000–3,000 draws 129.4 → 103.9 ms (9.6 fps); 4,000–6,000
  143.2 → 124.4; GPU 36.1 → 4.1 ms; light scenes within noise.
- Decided: kept behind a switch; the picture must be checked before any
  default list.

---

## ▍ 30 November

### ◆ Two copies of the title's memory, and four cost streams (00:57)

- Measured: subsystem counters (`VICTORY_DRAW_PARTS`, in-run A/B).
- Seen: the port keeps two copies of the title's memory — the host mirror of
  its descriptor heaps (the game writes descriptors as raw bytes, so the layer
  must find what changed) and the working copies in VRAM. Fixed cost: heap
  round 28–54 ms on its own thread (the frame's thread waits 3.87 ms), ~4.9
  million records read; write-watch and guards 1,360,000 checks and 91.5 ms of
  guard waits across threads; `ask_once` 12.3 ms. The frame adds up as four
  streams: CPU→GPU (uploads and ports), GPU→CPU (landing), descriptor tables
  per draw, and GPU↔GPU (barriers plus compare/hash passes). Losses: per-draw
  price 44–48 ms, fixed 38–42 ms, unoverlapped GPU 30–40 ms at 3,000 draws.
- Decided: ~55–60 ms of the 77–82 ms of loss is our choice, not the platform;
  the innate part (unified memory + raw descriptors) is 25–30 ms.

### ◆ The architecture list (01:00)

- Measured: base at list creation: 18.5 µs/draw + 48 ms fixed; 16.1 fps light,
  9.4 fps at 3,000 draws.
- Seen: the reason for fresh tables is the driver limit `PORTABLE_VIEWS =
  1,000,000` (tier 2) against the game heap "a little over 1,000,000 views":
  slots ≥1M clamp to null, and tables carrying them demand a fresh copy —
  9,191 per frame. Root constants are impossible (contract test `draw.rs:6542`:
  constants written between recording and submission must land in the frame);
  root CBV is possible (250–400 lines in two crates); `PORT_CBV` already
  written and off.
- Decided: item list with acceptance per item; root constants never.

### ◆ Batch, slab, guards, heap granularity (03:00)

- Measured: waves 36–39, by draw range.
- Seen: `TABLE_BATCH`/`DYNAMIC_SLAB` break correctness, not speed — the GPU
  reads wrong descriptors (GPU 40–65 ms at the same draws). Guards and
  `VERT_SAME` are safe. Heap granularity 4 KiB: 51.06 vs 54.08 ms — the game
  really rewrites ~145 MB of descriptors a frame; nothing to compress.
  `PORT_CBV` is dead: 2,184 of 8,741 constants are not 16-byte aligned, so a
  raw view cannot express them — root SRV (4-byte alignment) is required.
- Decided: flags off; the ABI step becomes the constants answer.

### ◆ Heap rebalance rejected (09:00)

- Measured: `VICTORY_DYNAMIC_FLOOR` 262,144 → 131,072.
- Seen: fresh tables 9,191 → 6,475–7,249 (−24 %), but the frame gets worse
  (2,000–3,000 draws 149.0 vs 129.4 ms; 4,000–6,000 173.3 vs 143.2): the
  dynamic ring tightens and the allocator waits on fences.
- Decided: trading copies for waits loses; the flag stays in code, out of the
  profile. This path only makes sense with a residency scheme that does not
  accumulate 30k slots a frame.

### ◆ A/B said faster, the picture said broken (10:30)

- Measured: batch + slab in-run A/B: `frame = 23.5 ms + 43.3 µs/draw − 3.9
  (batch) − 6.5 (slab)`, R² 0.956.
- Seen: profiled anyway, the picture corrupted (checked by eye, not logs).
- Decided: every speed measurement is paired with a picture check. A rising
  "on the GPU" (6.8 → 40–65 ms) can mean wrong descriptors, not a faster CPU;
  the two readings share the same numbers and only eyes separate them.

### ◆ The slab audit: batch innocent, slab guilty (12:00)

- Measured: `VICTORY_TABLE_VERIFY=1` — 100,005 batched copies, 0 mismatches.
- Seen: the slab closed after the first shared table: `after == 0` on every
  hand-off, so the remainder went to a list kept until the end of submission —
  256 slots burned per shared table; at ~11,000 tables a frame the ring ran
  out, `dynamic_slab` returned `None`, tables were refused, geometry vanished,
  and every refusal waited on a fence (the 40–65 ms of "on the GPU"). A latent
  defect would have re-issued handed-out slots in the `after > 0` branch.
- Decided: fix per audit — remainder goes to its own list, the slab continues
  from `end`. Result: 2,000–3,000 draws 129.4 → 103.1 ms (−20 %), 4,000–6,000
  143.2 → 122.7 (−14 %). P2 defects from the same audit stay open:
  `slab_handed` early return, `release_dynamic` against a removed heap.

### ◆ ABI step 2 in the game: clean, and alone worth little (11:05)

- Measured: `VICTORY_TABLE_CBV_SRV=1`, 66 frames, full scene.
- Seen: 0 crashes; 0 OOM after the fix (the constant copy takes exactly
  `size`, not to the end of the buffer); 0 bind warnings; 1–2k draws 17.7 fps,
  2–3k 10.4, 3–6k 9.0. Steady state: 36.4 µs/draw, `slotcopy` 12.6 + `slotread`
  13.1 = 25.7 µs (71 %). Constants are 8,741 per frame against 2,043,872
  descriptors copied — promotion alone saves little. Counter: `fresh tables
  0 found ready and 9,621 made (0% found)`.
- Decided: the shared-table pool never hits because `SharedTables::add` runs
  only for tables without constants, and 1.78 tables per stage name a constant
  (17 at most). Counters `TABLES_CONST_BLOCKED` / `TABLES_SHARE_MISSED` added
  to separate "pool blocked by constants" from "key changes every frame".

### ◆ Promotion needs a budget refusal (12:10)

- Measured: counters over 341,895 stages.
- Seen: a stage's tables name 1.66 constant buffers on average, 17 at most;
  bound as root descriptors they take 34 dwords of the root signature's 64.
- Decided: promote while it fits the budget, otherwise leave the table — step 5
  of `abi-constants.md` in `docs/lab/`.

### ◆ Three findings: cache codec, descriptor reads, the real cause of fresh copies (12:00)

- Seen: (1) the shader-cache codec returned an empty `table_cbv_srvs` while
  `cached()` still served the entry (wave64: 938 shaders, 1,082 entries), so
  DXIL read constants through a root SRV the host never bound — wave64
  crashed and wave62–64 fps numbers are invalid; the codec now carries the
  list, and entries of the old kind re-translate when the flag is on.
  (2) The translator decided promotion per load: loads that go through a
  descriptor (two leaves or a dynamic index) now set the `TABLE_CBV_DESCRIPTOR`
  bit (bit 31 of the offset), and the host stops skipping them.
  (3) The real cause of fresh copies is `has_cbv`, not the heap limit: wave59
  made 330,483 fresh tables for 22,078 draws (15 per draw, 1.7 constants per
  table) and copied 2,054,251 slots in 231,473 calls (~10 calls, ~90 slots per
  draw). For a fully promoted table `has_cbv` drops — the title's table is
  read in place and the constant binds as a root SRV from scratch with a zero
  tail (reads past `size` return 0, as through a descriptor).
- Decided: written; not yet verified in the game (expected in wave66 and on).

### ◆ Wave66: why tables are fresh, and the first real profile (12:20)

- Measured: `VICTORY_TABLE_WHY=1 VICTORY_DRAW_PARTS=1`, flag off, ~5.4 s
  windows (caches cold after the translator change; fps below normal).
- Seen: four windows at 3,654/3,335/4,445/5,445 draws: 8.0/6.9/5.4/3.8 fps;
  draw cost 40.3/51.5/66.4/29.8 µs. Fresh tables without constants ≈ 6,500 per
  window, all beyond the mirror; fresh with a constant ≈ 98,600, of which
  43,685 (44 %) lie fully inside the mirror — "in place" covers less than half.
  About 57 % of constant tables repeat the non-constant content of another
  table of the same window (75,938 distinct addresses): the title builds a
  table per draw from a template plus its constants. perf profile (30 s,
  pipeline-compile phase): our code 37.5 % of CPU, game code 26.5 %, NVIDIA
  driver ~22 %, vkd3d 3.5 %; no single hot spot (`make_listed_at` 8.6 %,
  `view_at` 5.6 %, `record` 3.7 %, `shadow::lookup` 5 %).
- Decided: pool the template part by content (key: heap, length, hash of the
  non-constant slots — the address-keyed `SharedTables` cannot); the win comes
  from eliminating work, not micro-optimizing it.

### ◆ Two hypotheses closed (13:00)

- Measured: `FETCH_BATCH=4`; `COPY_MODE=none`.
- Seen: fetch batching gets worse (2–3k draws 128.0 vs 103.1 ms), confirming
  the earlier rejection at 3–4. Without copy-back the game reads stale memory
  and changes behavior (149 vs 103 ms) — useless as an upper bound of
  landing's prize.
- Decided: both dropped.

### ◆ Memory bench without the game (13:30)

- Measured: `tools/membench` (C++/D3D12, compute, no window), warm GPU.
- Seen: dependent GPU read from VRAM 151 ns; each next dependent load in a
  chain +170–190 ns; stream read 294.5 GB/s from VRAM vs 13.1–13.2 GB/s from
  RAM over PCIe; staging→VRAM copy 10.5–12.9 GB/s (Gen3 x16 under load);
  GPU→CPU through a 4 KiB readback 114–147 µs; a texture indexed from a record
  (`ResourceDescriptorHeap`) +52 ns per step over a static one; a
  shader-visible heap holds exactly 1,000,000 descriptors (1,048,576 →
  `E_INVALIDARG`); a `CUSTOM` heap with a `L1` pool (246 MiB of CPU-visible
  VRAM) is rejected. Cold start lies: first commands run at idle clocks and
  Gen1 link, 3.8 µs per read, copies 5× slower.
- Decided: catalog and descriptor records live in VRAM only (+360 ns of
  decoupling from two extra loads per wave); "in place" reads only for large
  portions; the 246 MiB CPU-visible-VRAM heap idea is closed.

### ◆ Corpus of 3,161 programs (14:45)

- Measured: `cargo run --release -p victory-shader --example corpus` offline,
  native, no device; 3,161 programs translated by the game (wave66 set,
  promotion off).
- Seen: 3,161 programs / 6,199 tables (105 programs without a table); 47,722
  named entries (SRV 38,077, CBV 6,442, UAV 3,203, sampler 0); 311,194 slots
  copied by the host "up to the farthest register" — 98.45 per program, 50.2
  per table; 49,703 static descriptor loads (16.26 per program); 61.5 % of
  programs name 64 or more slots; pixel shaders: 1,335 programs carry 186,034
  slots = 139 per program at ~21 named entries; the programs' own constant
  tables: 164 programs, 11.2 MiB, the largest 1,432 KiB. Promotion on: 862
  programs promoted, 9,099 loads taken as root SRV, 40,688 left to the
  descriptor — about 13 % of CBV slots; the copy volume barely moves, the
  table is pulled by SRVs.
- Decided: the host copies ~98 slots so the shader reads ~16 — 6.4× excess.
  That is the table-per-draw model itself at console layout, not a slow
  `CopyDescriptors`. The pointer model (the shader reads `heap[base + reg]`,
  the base is a root constant) is meant to remove the copy and the accounting
  together.
  VRAM is the second bottleneck: wave66 logs 330 "no room" messages, and this
  tree lacks port #140 (constant tables as arrays per stream) — port it first.

### ◆ Card budget 55 % (15:00, waves 70–71)

- Measured: wave70 base (budget 5081, 83 % of the card) vs wave71
  (`VICTORY_CARD_BUDGET_MB=3379`, 55 %), static fail-screen scene.
- Seen: wave70: 6.00 fps, preparing 39.4 + GPU 91.1 + 20.6 ms, "no room" 394
  per run, VRAM 5,594–5,736 MiB. wave71: 7.60 fps, 36.2 + 74.4 + 14.1 ms,
  "no room" 0; in frames under 3,900 draws (an early draw filter, not the
  static window) the GPU went 46.5 → 22.8 ms and 7.8 → 10.2 fps; textures and
  geometry intact, black spots remain on the sweater (meshlet texture slots,
  upstream #166/#178).
- Decided: 55 % accepted into the profile. At 83 % the port left no room for
  pipeline scratch, targets and the driver; the driver refused, and textures
  never became resident.

### ◆ Water back with one profile flag (15:15, wave72)

- Measured: the five translator refusals on the 32-lane NVIDIA host, then
  `VICTORY_WAVE_PAIRS=1` with the 29 standard hashes plus
  `CS_GenerateWaterPatchWritingJobs_WithLODStitching`.
- Seen: paired wave64 fixes 4 of 5 (`CS_TransmissionVolumetrics_Tiled`,
  `_Tiled_LocalLights`, `Submerged`, and the water-patch program);
  `CS_ShadowTileBalanceRTCost` remains. `VICTORY_WAVE_WHY=1` names why folded
  forms refuse: `v_add_f64 is not supported` (the water uses 64-bit math).
  wave72: 7.30 fps vs 7.60 without water (GPU 76.8 vs 74.4 ms, dropped 190 vs
  119) — water costs ~4 % fps.
- Decided: paired form on in the profile; the remaining refusal is a candidate
  for `VICTORY_FIRSTLANE_OWN=1`.

### ◆ The GPU is not starving (15:35, wave73)

- Measured: `VICTORY_GPU_STAMPS=1`, `VICTORY_CARD_SPANS=1`, plus in-run A/B of
  `BARRIER_SKIP` and `PORT_GUARD` on clean phases (3,810–3,834 draws).
- Seen: the GPU is busy 999 ms of every 1,000 on our submissions (350–380
  submissions/s, 2.85 ms average); spans say "the card about 97 % busy";
  `utilization.memory` 6 % and 47 W of 160 — the time is latency inside
  passes, not starvation and not memory traffic. (Wave71 telemetry, earlier
  the same day: 1650 MHz, 47 °C, no throttling, 35–48 W of 160,
  `utilization.memory` 3–7 %.) A/B: `BARRIER_SKIP` −0.3 %
  (an empty global UAV barrier is not the source of GPU time); `PORT_GUARD`
  ≈ −6.5 % (138 → 129 ms) at ±5 % noise — plausible, needs a repeat.
- Decided: barrier-skip is not the lever; the latencies need per-command
  timing.

### ◆ Where the GPU time goes (15:55, wave74)

- Measured: diagnostics build with `VICTORY_GPU_TIMING=1` (the frame inflates
  ~3×; shares are the signal).
- Seen: GPU time 182.0 ms a frame over all 1,109 command kinds: indirect
  draws 86.8 ms on 3,577 commands, compute dispatches 80.4 ms on 1,278, mesh
  7.4 ms on 258, plain draws 2.1 ms on 227. Top items: `CS_CloudMultiScatteringCache`
  27.1 ms (3 launches, up to 11.4 each), `CS_SkyRadianceCache` 8.8,
  `CS_SkyRadianceCache_Camera_Gather` 6.5, `CS_Gather_Classified_{0,2,3,18}`
  1.8–5.6 each. Hypothesis: some compute loops run to `LOOP_LIMIT` — a launch
  taking 2 ms is the price of empty iterations, the sky/cloud "caches" are the
  same at 9–11 ms per launch.
- Decided: test by lowering `VICTORY_SHADER_LOOP_LIMIT` — see the next entry;
  Neo's issue 25 (a single shader held an RTX 4090 at 141 ms) is the same
  class.

### ◆ Loop limits cannot be lowered blindly (waves 76–78)

- Measured: `VICTORY_SHADER_LOOP_LIMIT=1024` (wave77) and 65,536 (wave78);
  the switch is read by the diagnostics build only, so wave76 (release) was
  empty.
- Seen: both runs crash the game on world entry: `0xc0000005, write 0x0` in
  game code, 1.5–2 minutes in. The title has an honest compute loop longer
  than 64 thousand iterations.
- Decided: blind lowering is destructive; the answer needs a non-destructive
  limit-exit marker (a counter in a root UAV, read once a second) — designed,
  not implemented.

### ◆ dxil-spirv: two back edges in one block (15:55, merged 17:05)

- Measured: vkd3d stand built from sources with debug symbols
  (`tools/vkd3d-stand/README.md`).
- Seen: the stack overflow on `CS_Prop_BatchNoCull` (prop batching; its
  constant table is 60,848 B per stream) is proven: dxil-spirv's
  `CFGStructurizer` keeps the invariant "one back edge per block", our wave-32
  DXIL emits latches with two; release builds turn the assert off and
  `LoopMergeTracer::trace_from_parent` recurses endlessly (a 4 GiB stack does
  not save it). `CS_PreSimWithDisturb` (water pre-simulation) breaks the same
  invariant statically but does not crash the stand. With the compiler refusing
  these two, prop batching is off and water pre-sim does not write heights.
- Decided: the workaround is ours — `VICTORY_SINGLE_BACKEDGE`; merged into
  main on 30 Nov together with ports #140 (`VICTORY_CODE_TABLE_SRV`),
  #666 (`VICTORY_VIEW_FX`) and foxhound #83 (`VICTORY_TEXTURE_TURN`), all new
  flags off by default. Not yet checked in the game.

### ◆ Against the upstream release (waves 79–81)

- Measured: cool_fox v2026.11.29.02, our profile, same machine. Wave79
  (without `VICTORY_POKE`) crashes at world entry — the release expects the
  poke of their fix #80. Wave80 (with POKE): opening scene camera. Wave81: this
  build, fresh data dir, same camera, menus driven by hand (the upstream
  release ignores scripted keys — wave75's comparison was void for that
  reason).
- Seen (as first written): upstream 3.0–3.6 fps; in frames of 3,900 draws or
  more, preparing 86.9 + GPU 44.9 + landing 113.2 ms, VRAM at 93 %, dropped
  224–402 a frame. Ours (wave81): 4,576–5,176 draws at 9–10.7 fps; preparing
  48.2 + GPU 8.1 + landing 37.6 ms (24–30 MB); dropped 274–304 per frame.
- Corrected (30 Nov, 18:10): the upstream figures were not reproduced when the
  saved `wave80.log` was recomputed, by any choice of frames; they are not used.
  One method for both runs: the 5-second lines after +330 s with 4,500–5,300
  draws, 15 in each. Upstream 4.00 fps (2.50–4.40), preparing 85.8 + GPU 60.4 +
  landing 95.2 ms, dropped 285 a frame; ours 10.70 fps (8.90–11.30), 48.2 + 8.1 +
  37.6 ms, dropped 293. All lines after +330 s: 4.30 against 9.80 fps.
- Decided: in one scene, on one machine, under one profile, this build is 2.7×
  the upstream release in frames of 4,500–5,300 draws, 2.3× over all frames.
  In interiors landing (40–50 ms) is now the main CPU
  brake — next priority: batch fetches (`VICTORY_FETCH_BATCH_MS`), more landing
  threads (`VICTORY_LAND_THREADS`). The ~300 dropped draws are the dispatches
  of the two compiler-refused pipelines; `VICTORY_SINGLE_BACKEDGE` should
  return them.

### ◆ Night's arithmetic

- Seen: best values with an intact picture: 16.5 / 9.7 / 8.1 fps over the
  1–2k / 2–3k / 4–6k draw ranges. At 3,000 draws the GPU takes ~22 µs/draw;
  even the full ABI step (−10 µs/draw = −30 ms) lands at ~73 ms (13.7 fps).
- Decided: 24 fps needs the ABI, residency, and less GPU-side work together —
  not one night.

### ◆ 3 December: the CPU wall, frame generation, and upstream

- Seen: the frame is now `prep + GPU + back` with `prep` the largest part. In
  wave 392 the control read 9.55 fps / 104.5 ms (prep 54.8, GPU 9.6, back 17.0);
  with `VICTORY_PREP_THREADS=4` (393) 10.20 fps / 97.7 ms (prep 46.8), a heavier
  scene by 325 draws. The 8.0 ms of preparation became 6.8 ms of frame.
- Seen: FSR 3.1.6 on the Vega 8 presents over the title's window while the 2060
  renders. Four fixes were needed: the loader reads the ICD list at the first
  instance; Wine's `vulkan-1.dll` reads the Unix environment, not the Windows
  one; and the title does not call FidelityFX, so depth (the largest non-square
  DSV, 3840x2160 D32) and motion (960x540 R16G16F) are captured from the frame.
  Wave 401 ran 480 s at `M=2, rendered 27–29/s, presented 22–24/s`; the world
  rendered 9.7 fps. The live 1080p/0.5 run's black UI and flat generated frames
  had one cause: `VK_IMAGE_TYPE_2D` was passed as `0` (`VK_IMAGE_TYPE_1D`), so
  every FG image was one row tall. `59a4fcc` fixes the type, composes the
  interface after generation instead of interpolating it, and adds the
  moving-rectangle Proton test; the first live wave with it is pending.
- Seen: upstream `cool_fox@821654f`, warmed for 20 minutes on the same save,
  reads 4.50 fps / 224.1 ms (prep 43.0, GPU 165.0, back 15.8). It has no
  `VICTORY_MESH_LAUNCH`, this fork's 2x path, so the number is not a verdict on
  upstream. The first two attempts were killed by the sentinel's 120-second
  no-frame rule during cold pipeline translation (`made=454`, then `loaded=836`),
  not by a menu hang.
- Decided: port upstream's Proton work into this tree instead of merging it
  whole (29 conflicted files): `GUARD_LATER`/`PORT_GUARD` (refreshes 93.7→44.0
  and 50.0→28.4 ms, protection changes 62.8→37.5 ms), raw keys (0.4 core),
  descriptor slot without its lock (0.2 core), `SHARED_PRESSURE`, and the
  port-1 clamps. `MESH_LAUNCH` stays.
- Decided: the title's own `settings.xml` low preset (lodScale 0.5, grassLod 0.2,
  smallCull 2, ssro 1) measured 106 → 96 ms on an RTX 2060 in VIctory-Turing;
  it is a candidate only with the picture checked and the user's consent.
- Data: every wave of 30 November–3 December is in
  `wave-results-2026-11-30_2026-12-03.txt`; the summary is
  `runs-2026-12-03.md`.

### ◆ 4 December: promotion stalls, FG alive but not free

- Seen: the honest reference did not move. 445 is still 10.8 fps / 92.4 ms
  (prep 47.7, GPU 13.9, back 12.5); 459 with the port-waits fix equals it.
- Seen: the constant-table promotion reaches far and costs too much. Step 2
  (461) promoted **993 shaders / 1,316 entries** — but `prep` 127–192 ms,
  copies 55–70 ms / 70–78 MiB, textures 30–89 ms / 124 MiB, frames 3.9–4.5,
  and a CPU stall at 273 s with the GPU idle. Step 1 alone (462) promoted 0 and
  hung at 80 s. The split (465) looked like 0 promoted, but that counter only
  counts translations and the cache was warm: 322 pipelines held 333 skippable
  entries and 139 root SRVs, so it was on. It stopped on the pipeline book —
  3,095 PSO loaded, RSS 24.2 GB against 20.2 in 461. The split also put
  `place_only` on the shadow hot path; reverted. The fixed run (466) got the
  honest price: 10.3 / 96.8 ms at **1,514 draws** (prep 77.5) against 445's
  10.8 / 92.4 at 3,458, then stopped at 200 s. The stop is the GPU: **Xid
  109, CTX SWITCH TIMEOUT** for this run. The promoted root-SRV binding hangs
  the context under vkd3d. The promotion is real, costs more than it returns,
  and is unsafe on this binding — parked.
- Seen: FG is no longer broken, only expensive. `be4b688` cut `scene_sync`
  from 43–54 to 12–16 ms and the world generated real frames (last five
  seconds: rendered 6.4/s, presented 8.8/s, ok 20 / none 3). The readback pair
  still syncs 16–87 ms, so the frame is 135 ms and presented stays below the
  honest 10.8. FG is correct; it is not yet a gain.
- Seen: Darner's ambient alpha is a real pass and a real cost here. 464 after a
  1,500 warm: 8.9 / 112 ms (prep 60.6, GPU 5.0), heavy 8.5 / 117 at 3,794 draws,
  against 445's 10.8 / 92.4. Ported behind `VICTORY_AMBIENT_ALPHA`, off.
- Decided: the structural path (promotion) is debugged against the live
  461-versus-465 difference before another wave; in-place stays a separate
  switch, off by default. Pool small (Darner #151), Ochin's gather/leak fixes
  and Gellhorn's constants-per-group are the next ports; the first two target
  `prep`, which is where the 92.4 ms actually is.
- Data: waves 461–465 and the FG gate are in `runs-2026-12-04.md`; ports in
  `ports.md`.

### ◆ 4 December, late: the pointer model is nearly in, the tax is flat

- Seen: the pointer model is ~95 % in the tree — the shader computes its own slot
  and reads `heap[base + reg]`, with `createHandleFromHeap` and the base in user
  data. What is missing is catalog/residency, not fps: 246 fresh tables / 824
  slots a frame ≈ 1–2 ms. The older 24 µs/draw figure predates `TABLE_SAME` and
  is stale.
- Seen: 472c (warm) ran the full 480 s without a hang and left descriptor #163
  stable; its 8.95 / 112 are invalid (`making 232` — translations still in the
  window). 473/473b were cold: 2,626 translations, `making 458`, 4.45 / 225,
  stop at 263 s at 10 W. Neither is a verdict on promotion — a cold start lies.
- Seen: the frame's cost is a flat tax, not the per-draw table. 445 is 92.4 ms =
  prep 47.7 + GPU 13.9 + back 12.5 + rest 18.3 at 3,367 draws; promotion cost
  prep 77.5 at half the draws and ended in Xid 109.
- Decided: 24 is a plan with prices per line — prep 47.7 → ~12 (`ask_once` 12.3 →
  2–3, copies 8–13 → 3, textures 5–7 → 3, heap sync 3–7 → 1), back 12.5 → 5–7
  (lazy landing), rest 18.3 → 5–7 (batched record), GPU 13.9 (45–70 heavy) → a
  loop-exit marker; ~38 ms ≈ 26 fps, not proven. The hang class (441/442) is one
  bug with four triggers — 100 % GPU, 0 % memory, 34.1–34.6 W, Xid 109 after
  30 s — with `INDIRECT_WINDOW=0` as the discriminator.
- Data: 472c/473 and the flat-tax arithmetic are in `runs-2026-12-04.md`.

---

<div align="center">

*wine-city · measured, not promised*

</div>
