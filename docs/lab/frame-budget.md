<div align="center">

# The frame budget

*Open numbers. Open lab notebook. No hype.*

<br>

[**Model**](#-the-model) &ensp;·&ensp;
[**3,000 draws**](#-where-the-time-goes-at-3000-draws) &ensp;·&ensp;
[**One draw**](#-one-draw-itemized) &ensp;·&ensp;
[**Fixed costs**](#-the-fixed-costs) &ensp;·&ensp;
[**The GPU**](#-the-gpu-when-it-becomes-the-wall) &ensp;·&ensp;
[**Composition**](#-fresh-composition-30-nov-evening) &ensp;·&ensp;
[**Innate vs choice**](#-innate-vs-our-choice) &ensp;·&ensp;
[**24 fps budget**](#-the-24-fps-budget)

</div>

<br>

> [!NOTE]
> Source: the Russian notes "Where the time goes" and "Plan for 24 fps",
> 29–30 November 2026, plus the run numbers of 30 November. Machine: Ryzen 7
> 5700G, RTX 2060 6 GB, 960×540 internal, GE-Proton 11-14. One machine.

---

## ▍ The model

Across 1,000–7,000 draws the frame follows one line:

```
frame = fixed + price × draws

29 Nov, start:  fixed ≈ 85–104 ms   price ≈ 15–23 µs
30 Nov, end:    fixed ≈ 44–50 ms    price ≈ 19–24 µs
```

Checks (29 Nov): 2,757 draws → 145.5 ms; 4,100 → 168.6; 7,029 → 211
(predicted 209). The in-run A/B of 30 Nov over 14 phases (1,383–3,851 draws)
fits `frame = 29.5 ms + 29.6 µs/draw − 2.1 (refresh skip) − 3.8 (barrier
skip)`, R² = 0.893. The GPU is already overlapped: "on the GPU" inside the
frame line is 0.6–5 ms in GPU-bound frames because the relay feeds frame N−1
while N is prepared. The wall at 3,000 draws is ~22 µs/draw of GPU time
≈ 66 ms.

---

## ▍ Where the time goes at 3,000 draws

| item | now | ideal | loss | root |
|---|---:|---:|---:|---|
| draw price (CPU) | 17.0–18.5 µs × 3,000 = **51–55 ms** | 2–2.5 µs → 7.5 ms | **44–48 ms** | every draw's constants live in their own descriptor table; state is re-verified instead of remembered |
| fixed (CPU) | **48–54 ms** | 8–12 ms | **38–42 ms** | shadow copies of descriptor heaps, write-watch and guards, landing, `ask_once` |
| unoverlapped GPU | 0–80 ms (~22 µs/draw = 66 ms in GPU-bound frames) | 8–10 µs/draw = 24–30 ms | **30–40 ms** | 1,166 barrier calls, 3.4 draws per PSO run, 205 compare/hash passes |
| **frame** | **102–107 ms** | **~25 ms** | **77–82 ms** | |

> [!NOTE]
> This 3,000-draw table was taken **before `TABLE_SAME`**. With `TABLE_SAME` a frame makes 246 fresh
> tables ≈ 824 slots (~1–2 ms, 0.5 µs/draw): the pointer model is already 95 % in the tree and the
> descriptor tables are no longer the main loss.

Landmarks for "ideal": a bare `vkCmdDraw` on this machine is 10 ns (5,000
trivial draws = 0.05 ms, bare-Vulkan bench); a normally written D3D12 layer
costs 1–3 µs per draw with state changes; our `record` (the call itself) is
5.2 µs.

---

## ▍ One draw, itemized

`VICTORY_DRAW_PARTS=1`, 18 stages, 23,966 draws (diagnostics build, ~1.3×
inflated; the shape is the signal):

| stage | µs/draw | at 3,000 draws | why |
|---|---:|---:|---|
| `slotcopy` — fresh table: `dynamic(n)`, `CopyDescriptors` per slot, `keep` | **11.2** | 26 ms | every draw gets its own table: constants sit in a table, not in root constants (the host wants 256-byte alignment, the console 16). 9,191 tables made a frame, 0 found ready |
| `slotread` — `readable` + `mirror` + `slot_tabled` per entry | **12.9** | 39 ms | per entry: `host_copy` under a lock, `ensure_state` under two locks, a global `RwLock<VIEWS>` |
| `record` — the `DrawInstanced` itself | 5.2 | 16 ms | includes flushing accumulated barriers at first use of a list (~2.4 µs) + the COM call through vkd3d |
| `bagwork` — texture upload pass of the frame's first draw | 3.6 | 11 ms | one pass a frame (~2.9 ms) averaged over all draws |
| `rootargs` — `Set*Root*` per stage | 2.7 | 8 ms | 4–8 calls per draw, values rewritten without comparing to the previous draw |
| `vertices` — 32 slots, `find_any` + refresh | 2.1 | 5.4 ms | loops over 32 slots per draw instead of "what is bound" |
| the rest (`states`, `heaps`, `rootsig`, `pso`, `extents`, …) | ~2 | 6 ms | already cached |
| **total** | **28–40** | **84–120 ms** | |

83 % of a draw is setting state; 5 µs is the draw itself. 8.7 of the 15 µs of
loss is the creation of a table that should not exist — the wrong place for
constants, not slow code.

---

## ▍ The fixed costs

| subsystem | measured | why |
|---|---|---|
| shadow copies of descriptor heaps | round 28–54 ms on its own thread; the frame's thread waits 3.87 ms; 4.9 M records read | the game writes descriptors as raw bytes; the layer must find what changed. 4 KiB granularity measured 51.06 vs 54.08 ms — the game rewrites ~145 MB of descriptors a frame; nothing to compress |
| write-watch and guards | 1,360,000 checks, 390,000 hashes, 1,380 blocks read-only, 91.5 ms of guard waits across threads | unified memory: every write must be caught for CPU↔GPU visibility |
| `ask_once` (kernel poll) | 12.3 ms on the frame's thread, 38 calls | `GetWriteWatch` is the only way to learn what the game wrote; skipping fires 0–1 of 39 because the kernel keeps finding writes — skipping risks corruption |
| card-memory copies (`CARD_WORK`) | 8.2 ms + 11.5 MB of sends | 160 compare passes on the GPU, in batches per submission |
| refreshes | 8.3 ms (was 25.8) | 86 % of "nothing to copy" already cut at queueing |
| landing (copy-back) | 11–42 ms (fetch 5–40, merge 5–20) | innate: ~550 pieces, ~20 MB of changed bytes must return to game memory; no duplication found |
| textures | 6–38 ms | 50–120 MB of uploads a frame; streaming order and per-pass limits are improvable |

---

## ▍ The GPU when it becomes the wall

| item | measured |
|---|---|
| barrier calls | 1,166 a frame (786 submitted), 1.45 ms CPU |
| our passes on the GPU | 160 compare + 45 hash passes |
| PSO runs | 3.4 draws per run, 580–635 runs |
| mesh through the GPU | 3,161 indirect-mesh records (by design, `MESH_LAUNCH`) |

By command (diagnostics build, frame inflated ~3×; shares are the signal):
indirect draws 86.8 ms on 3,577 commands, compute dispatches 80.4 ms on 1,278,
mesh 7.4 ms on 258, plain draws 2.1 ms on 227. Top compute:
`CS_CloudMultiScatteringCache` 27.1 ms (3 launches), `CS_SkyRadianceCache` 8.8,
`CS_SkyRadianceCache_Camera_Gather` 6.5. The GPU reports 97 % busy with
`utilization.memory` at 6 % and 47 W of 160 — the time is latency inside
passes.

---

## ▍ Fresh composition (30 Nov evening)

- Boat (static fail-screen scene, 3,500–4,600 draws): ≈130 ms = preparing 37 +
  GPU 75 + landing 16.
- Camera (interior, 4,500–5,200 draws): 93–112 ms = preparing 44–56 + GPU
  3–10 + landing 40–50 (24–30 MB). Landing has ~30 trips a frame: 11.5 ms
  waiting on piece unloads, merge 7.2 ms wall (37.7 ms across threads, 162
  jobs), guards 4.8, service 2.5; the title's threads wait 11.8 ms.

So the leader alternates: GPU-bound scenes put the GPU first; interiors put
landing (CPU) first.

---

## ▍ Innate vs our choice

| loss | innate for an Xbox port | our choice | removable |
|---|---|---|---|
| heap shadow copies (3.87 ms to the frame) | yes — raw descriptor writes | search runs over all records | yes, to 1–2 ms |
| write-watch / guards (10–20 ms) | yes — unified memory | guards set wider than needed | yes (forks measure 8.7 → 2.5 ms) |
| `ask_once` 12.3 ms | yes — only the kernel knows | — | partly (ask less often) |
| landing 10–25 ms | yes — shader bytes are read by CPU | — | no |
| **a table per draw (26 ms)** | **no** | **yes** — constants in a table instead of root bindings | **yes, fully** |
| `record` 5.2 µs | no | deferred barriers flush at the draw | yes |
| `rootargs` 4.5 ms | no | no value cache | yes |
| `vertices` 5.4 ms | no | the 32-slot loop | yes |
| 205 compare/hash passes | no | batches per submission | yes |
| 1,166 barriers | partly (the game asks) | part is ours (table-build transitions) | yes, together with tables |

About 55–60 ms of the 77–82 ms of loss is our choice. The innate part
(unified memory + raw descriptors) is 25–30 ms and is already partly
optimized.

---

## ▍ The 24 fps budget

41.7 ms a frame = `max(CPU, GPU)` at full overlap: CPU ≤ 33 ms, GPU ≤ 35 ms.

| draws | fixed allowed at price 7 µs | verdict |
|---|---|---|
| 1,500 | ≤ 31 ms | reachable |
| 3,000 | ≤ 20.7 ms | borderline |
| 5,400 | ≤ 4 ms | does not converge without dropping the draw count |

> [!WARNING]
> Best honest run at 4 Dec: 445 — 10.8 / 92.4 ms (prep 47.7 + GPU 13.9 + back
> 12.5 + rest 18.3) at 3,367 draws; heavy 10.3 / 97 ms at 3,458. Even prep → 0
> leaves GPU + back + rest = 44.7 ms, over the 41.6 ms budget. The remaining gap
> is the **flat tax**, not tables: `ask_once` 12.3 → 2–3, copies 8–13 → 3,
> textures 5–7 → 3, heap sync 3–7 → 1 (prep 47.7 → ~12); lazy landing (back
> 12.5 → 5–7); record batching (rest 18.3 → 5–7); a loop marker for GPU 13.9
> (45–70 in heavy scenes). Together ~38 ms ≈ 26 fps — **a plan, not a
> measurement**. The pointer model is 95 % done; the catalogue beyond the mirror
> is cap/residency and is deferred.

---

<div align="center">

*wine-city · measured, not promised*

</div>
