<div align="center">

# Roadmap

### The ordered plan to 24 honest fps — by measured gain per risk, not by size

*Open numbers. Open lab notebook. No hype.*

<br>

[**1 · Merged ports**](#-1-prove-the-two-merged-ports-in-the-game) &ensp;·&ensp;
[**2 · GPU latency**](#-2-gpu-latency) &ensp;·&ensp;
[**3 · Landing**](#-3-landing--returning-shader-bytes) &ensp;·&ensp;
[**4 · Descriptors**](#-4-descriptor-tables-on-every-draw) &ensp;·&ensp;
[**5 · Ports**](#-5-ports-after-an-ab-each) &ensp;·&ensp;
[**6 · Native Vulkan**](#-6-long-term-a-native-vulkan-host)

</div>

<br>

Ordered by measured gain per risk, not by size. Every item says what it is, what it should be worth,
how to check it, and where it stands.

The target is 41.7 ms a frame (24 fps) at 3 000 draws, without frame generation. The arithmetic at the
end of 30 November: the GPU takes about 22 µs a draw, so the per-draw price and the GPU work both
have to fall. Constants out of the table is −10 µs a draw (−30 ms); the rest is in
[performance.md](performance.md).

**4 December, late:** 445 stays the reference at **10.8 / 92.4 ms** (prep 47.7 + GPU 13.9 + back
12.5 + rest 18.3). With prep at zero, GPU + back + rest is 44.7 ms — already over the 41.6 ms
budget. The promotion that was to remove the constant-table cost priced at prep 77.5 and ended in
Xid 109; mesh batch, folded joins and port #6 all ended in the same GPU spin. Two corrections matter:
the **pointer model is already ~95 % in the tree** (the shader computes the slot and reads
`heap[base + reg]`, base in user-data); the missing catalogue is cap/residency, not fps (246 fresh
tables / 824 slots ≈ 1–2 ms; the 24 µs/draw figure predates `TABLE_SAME` and is stale). So the 24
plan is the **flat tax**: prep 47.7 → ~12 (`ask_once` 12.3 → 2–3, copies 8–13 → 3, textures 5–7 → 3,
heap sync 3–7 → 1), back 12.5 → 5–7 (lazy landing), rest 18.3 → 5–7 (batched record), GPU 13.9
(45–70 heavy) → a loop marker; ~38 ms ≈ 26 fps **on paper, not measured**. It is gated on the
GPU-hang root cause (one bug, four triggers, `INDIRECT_WINDOW=0` as discriminator) and the marker.
Until both are measured, the honest ceiling stays ~11 fps (15 in the lightest scenes). FG presents
12.8–14.0/s on top of 10.3 honest — a bonus, not the target.

---

## ▍ 1. Prove the two merged ports in the game

**What.** `VICTORY_SINGLE_BACKEDGE=1` (workaround for the host compiler's two-back-edge crash) and
`VICTORY_CODE_TABLE_SRV=1` (upstream #140: shader constant tables from a root SRV instead of a
per-thread array). Both are merged and off by default.

**Expected.** The single-back-edge fix should let `CS_Prop_BatchNoCull` and `CS_PreSimWithDisturb`
compile, which is expected to remove the ~300 draws a frame that are dropped in interiors and to turn
on prop batching and water pre-simulation (waves and ripples, and possibly the boat's interaction with
the water). The code-table port is expected to remove the 1.96 GB VRAM step that pipelines with large
constant tables add.

**How to check.** Run with each flag alone, in the same scene. Count dropped draws in the frame line;
screenshot the props and the water; for the VRAM port use `victory warm --used --limit N` with
`nvidia-smi` before and after, and then a game run at the 3 379 MB budget.

**Status.** In progress: code merged, not proven in the game. One item is open on its own: a cold
start on HEAD with `VICTORY_POKE` is unchecked. The profile now sets the poke, and no run since has
started the world from a cold shader cache — wave82 with `VICTORY_SINGLE_BACKEDGE` died at world
entry before the first frame.

---

## ▍ 2. GPU latency

**What.** Three candidates for "the GPU is busy and its memory is idle": reading the title's memory
in place over PCIe (`VICTORY_PORT_CONSTANTS=0`, with `VICTORY_PORT_CBV=1`), the sky and cloud caches
(`CS_CloudMultiScatteringCache` is 27.1 ms a frame in three launches), and compute loops that run to
their limit.

**Expected.** Upstream measured the port-off combination at 8–10 → 20–21 fps on AMD; here it has not
been run. The cloud and sky caches are 42 ms of the 182 ms by-command total, so any loop that is
spinning there is a large share of the GPU time. A non-destructive loop-limit counter would answer
the question without crashing the game.

**How to check.** In-run A/B of the constants pair, then the sky caches one at a time with
`VICTORY_GPU_TIMING=1` on a diagnostics build, comparing the by-command table. The loop question
needs the counter first: lowering `VICTORY_SHADER_LOOP_LIMIT` crashes the game at `+0x23cf683`.

**Status.** The non-destructive loop marker is being built; the blind loop limit is closed (1 024 and
65 536 both crash). 473/473b were cold starts, not a promotion verdict.

---

## ▍ 3. Landing — returning shader bytes

**What.** In interiors the return of shader bytes costs 40–50 ms a frame (24–30 MB): 30 fetch trips,
11.5 ms of waiting for the GPU on each piece, 7.2 ms of merging on the wall, and 11.8 ms a frame that
the game's own threads spend waiting.

**Expected.** The merge and the per-piece waits are the parts that can move without changing what is
returned. A window instead of a batch: `VICTORY_FETCH_BATCH_MS` from 2 to 10; more threads:
`VICTORY_LAND_THREADS` from 8 to 16. Batching at 4 was already measured and was worse (128.0 against
103.1 ms at 2–3k draws), so the window is the knob, not the size.

**How to check.** In-run A/B on the camera scene, where landing dominates and the GPU is free; the
frame line splits preparing, GPU and returning, so the effect is visible directly.

**Status.** Not started; both switches exist and are read. The `ask_once` journal (12.3 → 2–3 ms) and
lazy landing are the first cuts.

---

## ▍ 4. Descriptor tables on every draw

**What.** The host copies about 98 descriptor slots per program so the shader can read about 16. Two
ways out: a cache that survives between frames (the table is rebuilt per draw today, and the shared
pool never hits because almost every table names a constant), or the pointer model, where the shader
reads `heap[base + reg]` itself with the base in a root constant.

**Expected.** The ABI promotion is about −10 µs a draw = −30 ms at 3 000 draws: 103 → ~73 ms, 13.7 fps.
The pointer model is meant to remove the copy and the bookkeeping entirely, but needs a catalogue
from game slot to host view — in VRAM, or as a 1:1 mirror of the heap.

**How to check.** `VICTORY_DRAW_PARTS=1` for `slotcopy` and `slotread` per draw, and the corpus
(`examples/corpus`) for how many slots a program really needs. The picture must be checked by eye:
this path has already "improved" the numbers while showing the wrong descriptors.

**Status.** The pointer model is already ~95 % in the tree: the shader computes the slot and reads
`heap[base + reg]`, with `createHandleFromHeap` and the base in user-data. What is missing is the
catalogue for slots beyond the mirror — cap/residency, not fps; with `TABLE_SAME` a frame makes 246
fresh tables / 824 slots ≈ 1–2 ms. The catalogue is deferred; promotion is the next ABI step.
`VICTORY_TABLE_CBV_SRV` exists and is off.

---

## ▍ 5. Ports, after an A/B each

**What.** The ports that are merged but off, and the ones still on the shelf:

- `VICTORY_VIEW_FX` (#666, merged) and `VICTORY_TEXTURE_TURN` (foxhound #83, merged) — A/B first.
- `UAV_POOL` — reuse scratch UAVs by fence, cap 128 MiB. Hydra claims +14 % on an RTX 3060 12 GB.
- `fetchmem` — a small fetch buffer with pause and retry instead of dying on OOM. This is a
  robustness item, not a speed one.
- `DROP_MIPS` — the real reader for `VICTORY_TEXTURE_DROP_MIPS`. Upstream #59 reports 43–52 → 27–32
  ms on the GPU.
- `#166` — the texture pool with 16 MiB blocks and textures taken from free pieces; upstream measured
  111/280 → 93/101 ms. The pool exists here with 64 MiB blocks and is off; it has been measured here
  as worse (+40 ms) in its current form, so the block size is the thing to port.

**How to check.** One flag per run, in-run A/B where the effect is small, screenshots for the picture
(`DROP_MIPS` and the pool both change what is visible).

**Status.** Two merged and off; three not started; the pool needs the block size ported before it is
worth another run.

---

## ▍ 6. Long term: a native Vulkan host

**What.** Replace the D3D12-on-vkd3d path with a Vulkan host of our own, so the layer does not pay for
translation it does not need.

**Expected.** No number. This is the only item here without a measurement behind it, and it stays last
for that reason: everything above is cheaper and proven to move the frame.

**How to check.** It would be judged by the same protocol as everything else — one scene, one machine,
medians by draw range — and it would have to beat the current path on the same card.

**Status.** Not started.

<br>

<div align="center">

*wine-city · measured, not promised*

</div>
