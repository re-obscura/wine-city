<div align="center">

# Ported from other forks, and why

*Open numbers. Open lab notebook. No hype.*

<br>

[**In the tree**](#-in-the-tree) &ensp;·&ensp;
[**A/B candidates**](#-ab-candidates-without-new-code) &ensp;·&ensp;
[**Not taken**](#-not-taken-and-why) &ensp;·&ensp;
[**Findings**](#-two-findings-worth-repeating) &ensp;·&ensp;
[**What nobody had**](#-what-nobody-had-searched-across-13-forks-2930-nov) &ensp;·&ensp;
[**3 December**](#-3-december-2026)

</div>

<br>

> [!NOTE]
> Source: the Russian port notes of 29–30 November 2026 (`ports.md`,
> `ports-2026-11-29.md`, `ports-2026-11-30.md`). Not invented here: every ported
> item below was measured by someone else first, and the number in the "their
> result" column is theirs. The "here" column states where it stands in this
> tree: **ported, on** (default), **ported, flag** (in the tree, off by
> default), **planned**, or **not taken** (with the reason).

---

## ▍ In the tree

| PR / commit | from | what it gives (their result) | here |
|---|---|---|---|
| `GPU_RO_SKIP` | VIctory-NVIDIA | 20.80 → 24.15 fps; fills −74 %; waits 2.90 → 0.90 ms | **ported, on** (`VICTORY_GPU_RO_SKIP=1`) |
| mesh launch (`launch.rs`) | Hydra, kelvaroq | 198.3 → 119.8 ms; GPU 78 % → 35 %; 14 → 4 µs a draw | **ported, on**; here 16.8 → 7.5 µs a draw |
| `TableBatch` + `DYNAMIC_SLAB` | foxhound + Hydra | batching and a two-ended slab for dynamic slots | **ported, on** after the slab audit fix (2–3k draws −20 %; see `journal.md`) |
| folded wave64 (`fold.rs`) | VIctory-Neo | shadow-mask and hair programs become exact; sun stripes and hair blocks gone | **ported, on** |
| paired wave64 (paired.rs) | Vice-Tay (via Hydra) | runs two host waves as one console wave; fixes 4 of 5 refusals on a 32-lane host, water included | **ported, on in profile** (`VICTORY_WAVE_PAIRS=1`); water costs ~4 % fps |
| `JOIN_BARRIERS` | Vice-Tay / Hydra (`host/rec.rs`) | 2,490 calls → 2.4 ms of a 79.5 ms frame (their replay) | **ported, on**: 2,289 → 2,039 calls, 2.4 ms |
| `INPLACE_CONSTANTS` | victory-rtx3060 (`d413611`), fxceless (`bcc5421`) | preparing 119–135 → 50–97 ms; 174 MB of heap not copied | **ported, on** (`VICTORY_INPLACE_CONSTANTS`) |
| residency priority (`SetResidencyPriority(HIGH)`) | VIctory-Neo (`7ac4840`), NVIDIA #3804 | RTX 4060 Ti 8 GB: 3.4 → 14.9 fps, GPU 181 → 2.3 ms; over-budget paging 682 → 216 MB | **ported** (`host::prioritise`), `VICTORY_RESIDENCY_PRIORITY=0` turns off |
| `PLANE_SAME` | foxhound | submitting thread 21 % → 2 %; frames 48–69 → 33–43 ms | **ported, on** |
| `PLANE_PIN` | foxhound | 19 waits and 4.9 ms a frame → gone | **ported** (`VICTORY_PLANE_UNPINNED=1`) |
| `BURY_ASIDE` | foxhound | scene start 533 → ~100 ms, no 10–27 ms stalls | **ported, on** |
| AVX2 streaming copies (PR #36) | foxhound | median 33.5 vs 36.8 ms; frames >50 ms: 87 vs 102 | **ported, on** (730 MB a run) |
| `TEXTURE_GUARD` (write guard) | foxhound | here: 139 → 25 MB of hashing a frame, −32 ms | **ported, on** |
| read-back buffer pool | Vice-Tay | replaces 157 `CreateCommittedResource` a frame (~7.4 ms) | **ported, on** (`VICTORY_READBACK_POOL=1`) |
| probe scrub | VIctory-Hydra | screen probes stop showing stale memory as light | **ported, on** (`VICTORY_AMBIENT_SCRUB=0` turns off) |
| ray activation kept (`CS_ScreenProbes_ActivateRays`) | VIctory-NVIDIA, foxhound | probes stop holding stale values; surfaces lose the magenta cast | **ported, on** (`VICTORY_ACTIVATE_RAYS=0` drops it) |
| `line_for` + `ROOM_REAL` | foxhound | +290 MB to textures; takes out a class of device hangs at 99–100 % | **ported, on** (`VICTORY_ROOM_REAL`) |
| `DIRECT_CONSTANTS` | kelvaroq (0038) | takes out 15 waits of 170–590 ms a frame | **ported**, switch off |
| wineserver view-tree patch | Vice-Tay | load 145 → 50 s, kernel time down | **done** (part of GE-Proton 11-14 in use) |
| card budget above the DXGI figure | this tree | budget 3133 → 4864 MB; refusals → 0; GPU 72.6 → 37.6 ms; later the 55 % rule | **ours**, `VICTORY_CARD_BUDGET_MB=3379` in profile |
| PR #140 (`1178d2e`) | cool_fox | constant tables as arrays per stream → root SRV + host pool; upstream (RTX 5080/Proton): menu 9.5 → 5.3 GB, "no room" 131 → 5 a run | **ported, flag** (`VICTORY_CODE_TABLE_SRV=1`); VRAM first candidate |
| PR #666 (`VIEW_SHAPES`, FxHash, read-check in `forget`) | VIctory-NVIDIA; Hydra `62789d7` | lock waits −52 % on the descriptor map | **ported, flag** (`VICTORY_VIEW_FX=1`) |
| PR #83 (texture turn-hash rollback to 64 frames) | foxhound | hashing cost falls on unchanged textures | **ported, flag** (`VICTORY_TEXTURE_TURN=1`) |
| `VICTORY_SINGLE_BACKEDGE` | this tree (fix, not a port) | works around the dxil-spirv stack overflow on two-back-edge latches | **ported, flag** (off by default; not yet checked in game) |

---

## ▍ A/B candidates without new code

| PR / commit | from | what it gives (their result) | here |
|---|---|---|---|
| `d7a84ae` (#179): `VICTORY_CARD_BUDGET_MB` = 55 % for ≤10 GB | cool_fox | RTX 5060 8 GB: 260–280 → 94 ms | **adopted** (3379) |
| `ddb4443` + `d488c04` (#166): texture pool, 16 MiB blocks | cool_fox | 111/280 → 93/101 ms | A/B `VICTORY_TEXTURE_POOL=1` (pool off here, BLOCK = 64 MiB) |
| launcher tiers for 6 GB (`7281175`): `TEXTURE_NO_WAIT`, `TEXTURE_STAGE_MS=16`, `STORE_BESIDE`, `HEAP_SYNC_FIRST` | foxhound | their 6 GB defaults | A/B without code; readers exist in this tree |
| PR #3760: `VirtualProtect` out of the guards mutex | VIctory-NVIDIA | guard waits 18.5 → 2.8 ms a frame | A/B `VICTORY_PORT_GUARD=1` first; port #3760 (~700 lines) only if not enough |
| PR #80 (`dd8c48a`): one-pass guard at submission | foxhound | guards 156 → 60 a frame, 20 → 7 ms; refresh 11–15 → 3–5 ms | port (~150 lines) after #140, shared `host.rs` |
| `VICTORY_HOST_FLOAT` (`03ab739`) | foxhound | frames 50.7 → 40.3 ms; light pass 5.0 → 1.2 ms | translator work, planned |
| PR #14: fast path for 0–256 B copies | VIctory-Hydra | 8.4–9.8 GB/s (i5-10600K) | candidate for constant patches if the table pool does not cover |
| `90d1dce`: `VICTORY_OWN_CPUS` | cool_fox | thread pinning by range | port, then A/B `0-3` |
| `UAV_POOL` (scratch UAV reuse by fence) | VIctory-Hydra | +14 % claimed on RTX 3060 12 GB | adapt (128 MiB cap), then `VICTORY_UAV_POOL` |
| `fetchmem` / `memguard` | VIctory-Hydra | fetch buffer 16 MiB → 64 KiB with pause and retry instead of death | adapt as an OOM guard |
| `VICTORY_STALL_STACKS`, `BIG_COPIES` diagnostics | VIctory-Neo | cheap diagnostics | port |
| small-copy SSE2, `writes_since`, `part_runs`, `GetWriteWatch` refusal cache | VIctory-Neo | +50/+35/+50/+130 lines | port (small) |
| PR #3809: `TABLE_SAME` + `SUBMIT_SPLIT` + `LAZY_COMPARE` | VIctory-NVIDIA | 30.9 → 36.4 fps; frames >50 ms 29.2 → 1.8 per 1,000 | `TABLE_SAME` already on; the rest planned |
| #1853: `VICTORY_GUARD_PARTS` | VIctory-NVIDIA | 399,360 slots checked → ~57,000 changed; 24.3 → 25.2 fps | vs our "145 MB of descriptors a frame" finding |
| `1660515`: 393,216 dynamic slots | foxhound | 1,900 dropped draws per 5 s → 0 | our floor 262,144, mirror 737,856 — tune |
| descriptor records (hook the title's own stores) | Hydra, Vice-Tay | ~600,000 slots a frame → the marked ones; 15–16 ms of heap sync | planned |
| dirty ranges instead of clearing the queue | kelvaroq | a full queue lost 131,072 notifications | planned |
| batched residency probes | kelvaroq | 104.3 → 6.57 µs per 256 blocks (16×) | planned |
| tile reclaim for dropped mips | Vice-Tay | tiles return instead of waiting for the copy to die | planned |
| frame generation (framegen.rs + provider enumeration + HLE `fidelityfx`) | Vice-Tay, VIctory-NVIDIA, DexNom | 2× shown fps; FSR FG is designed for 30–60 fps input | deferred until the frame is under ~33 ms |

---

## ▍ Not taken, and why

| mechanism | from | why not |
|---|---|---|
| heap hooks (4,000+ lines) | VIctory-NVIDIA | needs an in-place heap; file-backed sections are not importable under vkd3d |
| BAR windows (`WINDOWS_BAR_MB`) | several forks | needs Resizable BAR; this card has 256 MiB |
| GPU detile | — | ~20 % of 5–19 ms, and only for staging that starts at level 0 |
| DLSS / FSR 3 frame generation | VIctory-Neo, others | needs ~2 GB VRAM and an RTX 40 for DLSS; does not raise rendered fps; 6 GB card |
| FSR 3/4 pipelines (`play --fsr`, ~2,000 lines) | VIctory-Neo | 1.5–2 GB VRAM, +1 frame latency; not now |
| working-set return (`K32EmptyWorkingSet`) | VIctory-Neo | Win32/WDDM — skip under Linux |
| target aliasing off | VIctory-Neo | block artifacts |
| Reflex | VIctory-Hydra | NVAPI is not available under Proton |
| HID pads, keep-awake | foxhound | Windows scheduler / raw HID — dead weight under Proton |
| `TEARING` | VIctory-Hydra | latency, not fps; the vkd3d feature may be absent |
| `CARD_AWAKE=1`, `THIN=1`, their `TEXTURE_POOL` | foxhound launchers | measured worse here / crashes (`0xc0000005`) / picture |
| `VICTORY_TEXTURE_MIP_DROP` in fork profiles | various | dead setting in this tree — no reader; the real switches are `HELD_LEVELS`, `LEVELS_ON_DEMAND`, `TEXTURE_BUDGET_MB` |
| tables measured by register (Marvisak #3870) | Marvisak | no error on our side: `n = max(named index, selected) + 1` (`draw.rs:5494`) |
| parallel copy-back (Marvisak #3878) | Marvisak | already here: `wide_back()`, `WIDE_JOB = 1 MiB` |
| clamp grouping (#2472 / #3197) | Marvisak | batching already exists; under `PORT_CONSTANTS=1` the A/B of port 1 covers it |
| remap queue #3877/#3838/#2174/#2881 | VIctory-NVIDIA | batched table release gave nothing in game |
| helper-thread kernel ask, lock-free stamps | Neo/Hydra | −1.2 … +0.5 ms in their tests, all reverted |
| LOD/cull knobs (`LOD_SCALE`, `SMALL_CULL`, …) | Hydra et al. | they cut detail, not objects: draws 2,585 vs 2,699, frame 150.4 vs 112.7 ms — worse |

---

## ▍ Two findings worth repeating

- The title is told the display is 3840×2160 (`dxgi.rs` default), so it builds
  4K render targets and the VRAM they need comes out of textures.
  `VICTORY_DISPLAY_MODE=1920x1080` in the profile tells it the truth; an
  earlier run used `1280x720` for the same reason.
- Three runs that "proved textures do not matter" ran a switch that did
  nothing (`TEXTURE_MIP_DROP` has no reader in some trees). Every A/B must
  verify that the switch it names actually exists and is read.

---

## ▍ What nobody had (searched across 13 forks, 29–30 Nov)

- a cached "is this a bake draw" flag on `HostPipeline` — every fork pays the
  predicate per draw (10.5 µs/draw here); our cache took it to 0.1;
- table deduplication by content `(0, n, hash)` — only in Hydra, off by
  default, no numbers;
- sharing descriptor tables between lists of one frame — only in
  VIctory-NVIDIA, off by default: 516 M slots re-asked of 656 M made, none
  shared;
- a cheap way to stop asking the kernel every submission — attempts measured
  −1.2 … +0.5 ms and were reverted.

Two numbers from the forks that changed the plan here: `CopyDescriptors` is
not the cost (victory-rtx3060 measured per-slot copies at ~2 ms a frame,
batching "within noise"); ~7,000 fresh tables a frame cost 80–90 ms on their
machine (~12 µs each) — the same 12.5 µs measured here. The cost is the number
of fresh tables and the per-entry work, not the copy call.

---

## ▍ 3 December 2026

Upstream `cool_fox@821654f` is ported area by area, not merged. Three
branches under `/home/reobscura/victory-build/`, tests deferred while the
480-second waves ran:

| branch | upstream commits ported | files / size | status | risk |
|---|---|---|---|---|
| `wt-port-guard` | `4e0871c`, `2a1d681` — `VICTORY_GUARD_LATER=1` + `VICTORY_PORT_GUARD=1`: written blocks made read-only by a thread beside the askings | `crates/victory-gpu/src/watch.rs`, +872/−19 | tests deferred | largest single-file change of the three; no in-game wave yet |
| `wt-port-cpu` | `4bf0ab9` — descriptor slot already holding the resource; `821654f` — `VICTORY_SHARED_PRESSURE` (off by default) | `crates/victory-gpu/src/descriptor/host.rs`, `crates/victory-gpu/src/residency.rs`, +105/−19 | tests deferred | 0.2 of a core and the pressure path unmeasured in this tree |
| `wt-port-hle` | `2263ef8` — raw keyboard input; `f7b2e1c` — `VICTORY_REPORT_CORES` | `crates/victory-hle/src/modules/gameinput.rs`, `cpus.rs`, `mod.rs`, +370/−11 | tests deferred | raw path replaces 30,000 `GetAsyncKeyState` calls a second (0.4 of a core); unmeasured in game |

Why not a full merge: it has 29 conflicted files against this tree, which
keeps its own `MESH_LAUNCH` (the 2x path), `PREP_THREADS` and the mesh-batch
work — so each area is ported on its own.

Cross-fork levers measured by other forks (their numbers, from
`runs-2026-12-03.md`):

| fork | change | measured |
|---|---|---|
| VIctory-Turing | title `settings.xml` low preset (lodScale 0.5, grassLod 0.2, smallCull 2, ssro 1) | 106 → 96 ms a frame |
| VIctory-Turing | `CARD_BUFFERS_MB=1400` + batch caps | CPU 84 → 62 % |
| VIctory-Turing | 4-dword shader loads, guarded legacy multiply | GPU 78.4 → 74.8 → 71.0 ms |
| VIctory-Didgori | write fault without the guards' lock, placed reads | ~18 ms and 9–14 ms of the submitting thread |
| Vice-Tay #119 | `LAND_THREADS=3`, buffer caps | 136.9 → 104.6 ms (7.3 → 10.0 fps) |
| RAZDA4A, 8 GB safe mode | texture room 65 %, 2 GB targets, 768 MB buffers | 3.67 → 12.7 fps |
| RAZDA4A, 16 GB host | Series S stream budget + page pool committed at start | 4.2 GiB committed from the first frame; commit 30+ → ~19 GB |
| Hydra v2.1 | Levels 1–3 memory split | WDDM Shared −5 GB, ~0 ms of frame |
| VIctory-LITE | non-RT skip | −40 ms a frame, but it cuts the scene — not taken |

## ▍ 4 December 2026

Darner (`tyr0nsur/Darner`, 776★) is the most active fork this week; each PR is
read against this tree before porting, and nothing lands on by default.

| upstream | change | their number | here |
|---|---|---|---|
| #94 / `ad070f0` | `DARNER_AMBIENT_ALPHA`: bounds the light of transparent surfaces and particles (`CS_SpatialFilterAlpha`, R11G11B10 volume) | A/B on a 4070 SUPER | **branch-only, no net** (`d165a62`; the flag lives in a branch, not in main); wave 464 after a 1,500 warm: 8.9 / 112 ms (445: 10.8 / 92.4), extra volume pass — no net on the route, kept for indoor scenes |
| #151 / `5fcd4e6` | `DARNER_POOL_SMALL=auto`: small textures at 4 KiB steps | 5070 Ti at its VRAM limit: −1.5 GB, same fps, p99 371 → 280 ms | **ported, inert, parked** (`35d96d8`, `wt-pool`): the profile runs `TEXTURE_POOL=0`, so `pool::texture` returns before the switch; the pool itself was −8 % fps and +250 MiB here. Unset keeps the tree's 4 KiB request; `0` adds the 64 KiB A/B, but only with the pool on |
| #163 / `bc1e3fd` | descriptor records crossing a watch-page boundary are mirrored | missed 2/2, now mirrored 2/2 | **ported, merged** (`eb74175`, main `ce523a2`): `written_pages` now builds runs of whole records, one crossing record per `SyncPage`; tests cover the second-page-only case. The GLM review found no blocking defect and confirmed the base loses the record even when both pages are written. Live shakedown 472 |
| #188 / `34b0ba7` | old pipeline library from another build is skipped | preload 80 min with a foreign library, 10 s from scratch | **check** — our warm is 102–225 s with 710–1,500 new pipelines; a foreign key is already rejected (`0 bad`) |
| #177 / `4f346b1` | DLSS probe reads an RGBA8 back buffer | FG validation on a 4070 Ti SUPER | **FG only**, not honest |

Other forks, this pass: **Ochin** (`19e956c`, `c05a2b0`) — per-frame gather
reuse, placed fill, thin backing-list commit leak, 6 GB monitor; **Port
Gellhorn** (`cb18adf`) — constants read once for a whole group, 36.6 vs
38.8 ms (−2.2 ms); **ReVIctory** — anti-flicker culling, texture upload race
guard; **Scorpion** (`6415b6e08`) — a 6 GB RTX 2060 comparator at ~11 fps.
Ports are decided from diffs and our own A/B, not from their fps.

Raw results and the run summary: `docs/lab/runs-2026-12-04.md`; per-wave table:
`docs/lab/wave-table.csv` (written by another worker).

---

<div align="center">

*wine-city · measured, not promised*

</div>
