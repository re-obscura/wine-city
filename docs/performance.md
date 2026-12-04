<div align="center">

# Where the time goes

### A frame's cost, split into fixed, per-draw and GPU time — measured, not modelled

*Open numbers. Open lab notebook. No hype.*

<br>

[**The frame**](#-the-frame) &ensp;·&ensp;
[**The GPU**](#-the-gpu) &ensp;·&ensp;
[**CPU per draw**](#-the-cpu-per-draw) &ensp;·&ensp;
[**CPU per frame**](#-the-cpu-per-frame) &ensp;·&ensp;
[**Descriptor corpus**](#-the-descriptor-corpus) &ensp;·&ensp;
[**VRAM**](#-vram) &ensp;·&ensp;
[**Landing**](#-landing) &ensp;·&ensp;
[**A/B results**](#-ab-results-inside-one-run) &ensp;·&ensp;
[**What is next**](#-what-is-next-in-arithmetic)

</div>

<br>

---

## ▍ The frame

A frame here is not "CPU or GPU". It is:

```
frame = fixed (per frame) + price × draws + GPU time not covered by the relay
```

On the reference machine at the end of 30 November: fixed 44–50 ms, price 19–24 µs a draw. At 3 000
draws that is 100–122 ms. No per-draw price for a normal D3D12 layer is quoted here: this tree has
not measured one, and `docs/profiling.md` carries no such figure.

Two concrete frames:

| Scene | Frame | Preparing (CPU) | GPU | Returning shader bytes |
|---|---|---|---|---|
| boat, static, 3 500–4 600 draws | 132 ms (7.6 fps) | 36 ms | 74 ms | 14 ms |
| camera, interior, 4 500–5 300 draws | 93 ms (10.7 fps; 89–112 ms) | 48 ms | 8 ms | 38 ms |

> [!NOTE]
> The relay covers the GPU with the previous frame, so "on the GPU 0.6–5 ms" in the frame line does
> not mean the GPU is idle: it is working on frame N−1. What follows is where the rest goes.

---

## ▍ The GPU

The GPU is "busy" 999 ms of every 1 000 by our own stamps, 350–380 submissions a second at 2.85 ms
each (about 36 a frame, the longest 20–37 ms). At the same time `utilization.gpu` is 97 %,
`utilization.memory` is 6 %, and the GPU draws 47 W of 160 at 1 650 MHz and 47 °C. That is not
throughput: it is latency inside the passes.

The diagnostics build with `VICTORY_GPU_TIMING=1` splits 182.0 ms a frame by command (it inflates the
frame about 3x, so read the shares):

| Command | ms a frame | Commands |
|---|---|---|
| indirect draws | 86.8 | 3 577 |
| compute dispatches | 80.4 | 1 278 |
| mesh | 7.4 | 258 |
| alias copy | 4.9 | 83 |
| plain draws | 2.1 | 227 |
| indexed draws | 0.3 | 111 |

The top compute programs, per frame:

| Program | ms | Launches |
|---|---|---|
| `CS_CloudMultiScatteringCache` | 27.1 (longest 11.4) | 3 |
| `CS_SkyRadianceCache` | 8.8 | 1 |
| `CS_SkyRadianceCache_Camera_Gather` | 6.5 | 1 |
| `CS_Gather_Classified_3` | 5.6 | 1 |
| `MS_VS_OctaSLOD` (mesh + pixel) | 5.3 | 184 |
| `CS_Gather_Classified_18 / 2 / 0` | 4.6 / 4.5 / 1.8 | 1 each |
| `CS_Tree_BatchCull` | 3.0 | 2 |
| `CS_PedStandardSkinning_8` | 2.4 | 47 |

A single group of 64 threads costing 2 ms, and a "cache" costing 9–11 ms a launch, look like loops
that run to their limit. The suspicion is the wave64 → wave32 lowering: a loop that exits on a wave
operation can leave every lane spinning. The test was `VICTORY_SHADER_LOOP_LIMIT`, and it failed: at
1 024 and at 65 536 the game crashes on entering the world at `+0x23cf683`, so some compute loop here
is honestly longer than 64 thousand iterations. The question "which loop runs to the limit" needs a
non-destructive marker (a counter in a root UAV, read once a second), which is designed and not
built.

The other candidate for "card busy, memory 6 %" is reading the title's memory in place over PCIe:
with `VICTORY_PORT_CONSTANTS=1` a dependent read costs 0.8 µs and the traffic does not show up as
VRAM utilization. Upstream disables this port (#180/#181: 8–10 → 20–21 fps on AMD), and the A/B here
is `VICTORY_PORT_CONSTANTS=0 VICTORY_PORT_CBV=1`.

Also on the GPU side: 1 166 barrier calls a frame, 160 compare passes and 45 hash passes of our
own, and 3.4 draws per run of one pipeline state (580–635 runs). The last one is the game's draw
order; we do not reorder.

---

## ▍ The CPU, per draw

`VICTORY_DRAW_PARTS=1` splits one draw into 18 stages over 23 966 draws. The build inflates by about
1.3x (16–20 timestamps a draw), so the "clean" column is an estimate:

| Stage | Measured, µs | Clean | Ideal | Loss at 3 000 draws |
|---|---|---|---|---|
| `slotcopy` — a fresh table: `dynamic(n)`, `CopyDescriptors` per slot | 11.2 | ~9 | 0.3 | 26 ms |
| `slotread` — `readable` + `mirror` + `slot_tabled` per entry | 12.9 | ~10 | 0.3 | 8 ms |
| `record` — the `DrawInstanced` itself, including the deferred barrier flush | 5.2 | ~3 | 0.5 | 7.5 ms |
| `bagwork` — texture uploads by index on the frame's first draw | 3.6 | 3.6 | 0.5 | 9 ms |
| `rootargs` — `Set*Root32BitConstants`, root CBV/SRV/UAV | 2.7 | ~2 | 0.5 | 4.5 ms |
| `vertices` — 32 slots, `find_any` + `refresh`, `IASetVertexBuffers` | 2.1 | 2.1 | 0.3 | 5.4 ms |
| `states`, `heaps`, `rootsig`, `pso`, `extents`, `lookup`, `drew` | ~1.2 | ~1.2 | 0.5 | 1.5 ms |
| **total** | **28–40** | **~17** | **2.5** | **~45 ms** |

> [!NOTE]
> The `slotcopy` 11.2 and `slotread` 12.9 µs are **from before `TABLE_SAME`**. With `TABLE_SAME`
> a frame makes 246 fresh tables ≈ 824 slots, about 1–2 ms (0.5 µs/draw) — noise next to the flat
> tax below. The two figures are kept here for the record, not as today's cost.

The main conclusion: 8.7 of the 15 µs of loss is creating a descriptor table that should not exist.
The constants belong in root constants, not in a table that is copied per draw. This is not slow code;
it is the wrong place for the data.

---

## ▍ The CPU, per frame

| Subsystem | Measured | Ideal | Why |
|---|---|---|---|
| Shadow copies of descriptor heaps | a 28–54 ms round on its own thread; the frame waits 3.87 ms; 4.9 M records read from 4 167 pages | 1–2 ms, by page | The game writes descriptors as raw bytes; we must find them. The implementation looks at every record instead of every changed page. The game really does rewrite ~145 MB of descriptors a frame, so granularity alone does not help |
| Write watch and guards | 1 360 000 checks a frame, 390 000 hashed, 1 380 blocks made read-only, 91.5 ms of guard waits and 32.2 ms of protection changes across all threads | 20–30 ms across threads | Single memory: every write must be caught. Forks measure 8.7 → 2.5 ms with hot-block handling |
| `ask_once` — asking the kernel | 12.3 ms on the frame thread, 38 calls; **8.0 ms / 690 calls with the watch arena** | 1–2 ms | `GetWriteWatch` is the only way to learn what the game wrote. Skipping it fires 0–1 times in 39, so it cannot be skipped; the arena only removes the per-reservation split |
| Copies inside card memory (`CARD_WORK`) | 8.2 ms + 11.5 MB sent | 2–3 ms | 160 passes on the GPU, and the preparation waits for them at the frame boundary |
| Refreshes | 8.3 ms (was 25.8) | 3–4 ms | 9 443 refreshes in 34 flushes; 86 % of "nothing to copy" is already filtered out |
| Landing — returning shader bytes | 11–42 ms: fetch 5–40, merge 5–20 | 5–10 ms | 550 pieces and ~20 MB of changed bytes a frame must go back into the game's memory. There is no duplication (measured: "asked for twice 0.0 MB") |
| Textures | 6–38 ms, depending on streaming | 3–5 ms | 50–120 MB of uploads a frame: the price of loading the world, but the per-pass limit and the order can improve |
| The frame waiting for the heap round | 3.5–6.9 ms | 0 | The frame waits for a round that itself takes 28–54 ms |
| Submit lock | 1.8 ms | 0.2 ms | One mutex over the whole preparation |
| **total fixed** | **48–54 ms** | **8–12 ms** | |

About **55–60 of the 77–82 ms of loss is our choice**, not a property of the platform. What is
inherent to an Xbox port — single memory, raw descriptor writes, bytes the CPU must see — is 25–30 ms,
and part of that is already optimised.

---

## ▍ The descriptor corpus

`cargo run --release -p victory-shader --example corpus -- <known-shaders.bin>` runs natively, with no
Wine and no device. Over the 3 161 programs the game actually translated in wave66:

| Quantity | Number |
|---|---|
| programs / tables | 3 161 / 6 199 (105 programs have no table) |
| named records: SRV / sampler / CBV / UAV | 38 077 / 0 / 6 442 / 3 203 = **47 722** |
| descriptor loads at a fixed address | **49 703** (in 3 056 programs, 16.3 per program) |
| **slots the host copies "up to the farthest register"** | **311 194** = 98.5 per program, 50.2 per table |
| slots per program | ≥64: 61.5 %, 32–63: 6.5 %, 16–31: 3.7 %, ≤15: 25 %, between the bands 3.3 % |
| pixel shaders | 1 335 programs, 186 034 slots = 139 per program at ~21 named records |
| programs with their own constant tables | 164, 11.2 MiB, the largest 1 432 KiB |

The host copies about 98 slots per program so that the shader can read about 16: 6.4x too much. This
is not slow `CopyDescriptors`; it is the model "a table per draw" against the console's layout, where
named records are rare and the far register is far away. A pointer model — the shader reads
`heap[base + reg]` itself, with the base in a root constant — is meant to remove the copy and the
bookkeeping entirely. The open question is where the "game slot → host view" catalogue lives: in
VRAM, or as a 1:1 mirror of the heap.

Two facts that decide the shape of the fix:

- **The shared table pool never hits.** 0 found of 9 621 made, 0 of 31 546 slots reused, because a
  table that names a constant is not eligible, and almost every table names one.
- **About 57 % of constant tables repeat the non-constant content of another table of the same
  window**, at a different address. The game builds a table per draw from a template plus its own
  constants. After promotion, the template part can be pooled by content (heap, length, hash of the
  non-constant slots), which the current pool cannot do because it is keyed by address.

---

## ▍ VRAM

Without the game, `victory warm --used --limit N` plus `nvidia-smi`:

| Pipelines | Added card memory |
|---|---|
| 100 | +176 MiB |
| 300 | +242 MiB |
| 600 | +250 MiB |
| 1 000–1 500 | ~240 MiB (no growth with count) |

Pipelines with large constant tables are different: the 300 heaviest, with tables up to 1 432 KiB,
add **1.96 GB in one step** (1 160 → 3 121 MiB), with 14.7 GB of RSS at 126 pipelines and up to 16 s
per pipeline. That is upstream #140, and `VICTORY_CODE_TABLE_SRV=1` is the port meant to remove it;
it has not been measured in a run.

In the game the budget rule decides everything. At 5 081 MB (83 % of the card) the port logged "no
room" 394 times a run, the frame showed black patches, and VRAM sat at 5 594–5 736 MiB. At 3 379 MB
(55 %) refusals are zero, the frozen scene goes from 6.00 to 7.60 fps and the GPU time from 91 to
74 ms, and the picture lost its black patches. The explanation is simple: at 83 % nothing was left
for pipeline scratch, render targets and the driver.

Peak process RSS while the world loads is 20.9 GB, with 2.7 GB of RAM left. Do not build anything in
parallel with a run.

---

## ▍ Landing

In the camera the return of shader bytes is 40–50 ms a frame (24–30 MB): 30 fetch trips a frame, the
return thread waiting 11.5 ms for the GPU on each piece, 7.2 ms of merging on the wall (37.7 ms
across all threads, 162 jobs), 4.8 ms of page guards and 2.5 ms of service work. The game's own
threads wait 11.8 ms a frame for their memory.

Candidates, all measurable without code: `VICTORY_FETCH_BATCH_MS` (2 → 10), `VICTORY_FETCH_BATCH`,
`VICTORY_LAND_THREADS` (8 → 16). Batching has been tried once at 4 and was **worse** (2–3k draws:
128.0 against 103.1 ms), so the window, not the batch size, is the thing to move.

---

## ▍ A/B results inside one run

| Switch | Effect | Verdict |
|---|---|---|
| `VICTORY_PORT_GUARD` | 138 → 129 ms, ≈ −6.5 % at ±5 % noise | Plausible, needs a repeat; not in the profile yet |
| `VICTORY_BARRIER_SKIP` | −0.3 % | An empty global UAV barrier is not the GPU's problem |
| `VICTORY_FETCH_BATCH=4` | 128.0 against 103.1 ms at 2–3k draws | Worse |
| `COPY_MODE=none` (diagnostic upper bound) | 149 against 103 ms | Not a bound: without the copies the game reads stale memory and changes behaviour |
| `VICTORY_SHADER_LOOP_LIMIT` 1 024 / 65 536 | crash on entering the world, `+0x23cf683` | The limit cannot be lowered blindly |

---

## ▍ What is next, in arithmetic

The 24 fps target is 41.7 ms. At 3 000 draws the GPU alone takes about 22 µs a draw = 66 ms, so CPU
work alone cannot get there: both the per-draw price and the GPU cost per draw have to fall. The lever
is the **flat tax, not descriptor tables**. The pointer model is already 95 % in the tree: the shader
computes the slot itself and takes the descriptor through `createHandleFromHeap`, with the base in
user-data. With `TABLE_SAME` a frame makes 246 fresh tables ≈ 824 slots (~1–2 ms); what is missing is
the catalogue for slots beyond the mirror — cap/residency, not fps. That catalogue is deferred;
promotion is the next ABI step.

From the best honest run, 445 at 10.8 / 92.4 ms (prep 47.7 + GPU 13.9 + back 12.5 + rest 18.3):

- `ask_once` 12.5 → 8.0 measured with the watch arena (2–3 not reached), copies 8–13 → 3, textures 5–7 → 3, heap sync 3–7 → 1: prep 47.7 → ~12 ms.
- Lazy landing: back 12.5 → 5–7 ms; record batching: rest 18.3 → 5–7 ms.
- GPU 13.9 ms (45–70 in heavy scenes) needs the loop marker, not a change of resolution.
- Together ~38 ms → ~26 fps. **A plan, not a measurement.**

Earlier arithmetic (before `TABLE_SAME`), kept for the record:

- Moving the constants out of the per-draw table (ABI) is about −10 µs a draw = −30 ms: 103 → ~73 ms,
  13.7 fps.
- The first five CPU items together (constants, remembering instead of re-checking, root-binding
  cache, vertices by bound slots, barriers at the batch boundary) take the draw price from 17 to
  5–6 µs and the fixed part from 48 to 30 ms: 30 + 18 = 48 ms, about 20.8 fps.
- All of them, plus residency and one pass instead of 205 compare/hash passes: 4 µs a draw, 22 ms
  fixed, GPU 28 ms — about 40 ms (25 fps) at 3 000 draws, about 28 ms (35 fps) at 1 500.

That is not one night of work, and it is why the roadmap is ordered by measured gain per risk rather
than by size.

<br>

<div align="center">

*wine-city · measured, not promised*

</div>
