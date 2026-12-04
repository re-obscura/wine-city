<div align="center">

# Benchmarks

### Every measured run, scene by scene, with the conditions it was taken under

*Open numbers. Open lab notebook. No hype.*

<br>

[**The machine**](#-the-machine) &ensp;·&ensp;
[**The scene**](#-the-scene) &ensp;·&ensp;
[**How a number is taken**](#-how-a-number-is-taken) &ensp;·&ensp;
[**The runs**](#-the-runs) &ensp;·&ensp;
[**Upstream**](#-against-the-upstream-release-in-one-scene) &ensp;·&ensp;
[**Other forks**](#-what-other-forks-report-and-why-the-numbers-are-not-comparable) &ensp;·&ensp;
[**Caveats**](#-caveats-in-one-place) &ensp;·&ensp;
[**3 December**](#-3-december-this-tree) &ensp;·&ensp;
[**4 December**](#-4-december-this-tree-today)

</div>

<br>

Everything in this file was measured on one machine. Where a number comes from someone else, the row
says so.

---

## ▍ The machine

| | |
|---|---|
| CPU | Ryzen 7 5700G, 8C/16T |
| GPU | NVIDIA RTX 2060 6 GB, PCIe 3.0 x16, BAR1 256 MiB |
| RAM | 30 GB, plus swap |
| OS | Fedora, kernel as shipped |
| Layer | GE-Proton 11-14 with the wineserver view tree, vkd3d-proton `vkd3d-1.1-5769-gcae8353ed` |
| Output | 1280x720 at `VICTORY_RENDER_SCALE=0.75`, that is 960x540 internal |
| Profile | Series S (`VICTORY_CONSOLE=series-s`), the profile in `scripts/wine-city-proton.sh` |

---

## ▍ The scene

The reference scene. A scripted run presses Enter every 8 s up to 86 s: the cutscenes play, the mission
fails, and the game stays on the failure screen with the frozen scene rendered under it. That frozen
scene is the load: 3 500–4 600 draws a frame, and it holds still.

Two windows are used:

- **the boat** — the static scene under the failure screen, about 3 800–4 000 draws: 7.60 fps
  (132 ms) with preparing 36.2 ms, GPU 74.4 ms and 14.1 ms returning shader bytes (wave71; each
  column is its own median, so they need not add up exactly);
- **the camera** — the opening scene, where the camera is in a cell and the interior costs
  4 500–5 300 draws: 10.7 fps (8.9–11.3) = preparing 48.2, GPU 8.1 and 37.6 ms returning shader
  bytes, the medians of 15 lines.

The window for every row below is the same: the 5-second log lines after +330 s from the start,
frames of about 3 800–3 970 draws, medians of each column. The two camera rows (waves 80 and 81)
take the lines of 4 500–5 300 draws instead, 15 in each run.

A run is 9–14 minutes, of which about 6 are world loading. Shorter runs never reach the static window.

---

## ▍ How a number is taken

- The port prints `N fps, X ms/frame (A preparing…; B on the GPU; C copying back…)` once every 5
  seconds. A run's result is the **median of those lines** inside the static window.
- Comparisons are **by draw range**, never by wall clock: 3 800–4 200 draws in both runs.
- A single run has ±10–15 % noise; a change below 5 % is not a result.
- Screenshots are saved every 2 s and looked at, because a number can improve while the picture
  breaks — that has happened here.
- `nvidia-smi` is sampled every 2 s: clocks, watts, utilization.gpu, utilization.memory, VRAM.
- `VICTORY_GPU_STAMPS=1` gives per-submission stamps, `VICTORY_CARD_SPANS=1` the gaps between them.
- `VICTORY_AB=<seconds>,<switch>…` cycles switch combinations inside one run and logs a median, p90
  and draw count per phase. This is the only way to resolve effects below about 30 %, because the
  scene drifts more than the effect between runs.

---

## ▍ The runs

| Run | What changed | Draw | fps | Preparing | GPU | Returning | Notes |
|---|---|---|---|---|---|---|---|
| wave70 | baseline, card budget 5 081 MB (83 %) | 3 800–4 000 | 6.00 | 39.4 | 91.1 | 20.6 | VRAM 5 594–5 736 MiB, "no room" 394 a run |
| wave71 | budget 3 379 MB (55 %) | 3 800–4 000 | 7.60 (+27 %) | 36.2 | 74.4 | 14.1 | VRAM ~5 100 MiB, "no room" 0 |
| wave72 | + paired wave64 (water) | 3 974 | 7.30 (−4 %) | 37.8 | 76.8 | 16.2 | dropped 190 |
| wave73 | in-run A/B: `BARRIER_SKIP`, `PORT_GUARD` | 3 810–3 834 | 7.80 | 39.3 | 70.3 | 15.2 | phases: both off 144.6 / 132.2 ms; `BARRIER_SKIP` 139.9 (−0.3 %); `PORT_GUARD` 130.2 (≈ −6.5 % of the frame, ±5 % noise); both 128.5 |
| wave74 | diagnostics build, `GPU_TIMING` | — | 3.3 | — | 182.0 ms by command (inflated ~3x) | — | indirect 86.8 ms / 3 577 commands |
| wave80 | upstream release v2026.11.29.02, same profile, with `VICTORY_POKE` | 4 562–5 247 | 4.00 | 85.8 | 60.4 | 95.2 | VRAM 93 %, "no room" 99; dropped 285 a frame; all lines after +330 s: 4.30 fps |
| wave81 | this build, same camera | 4 576–5 176 | 10.70 | 48.2 | 8.1 | 37.6 | dropped 293 a frame; all lines after +330 s: 9.80 fps |
| wave82 | `VICTORY_SINGLE_BACKEDGE=1`, one run | — | — | — | — | — | both refused pipelines created; crash at world entry (see the notes) |

### ◆ Notes that belong to the rows

- **wave71** removed the refusals, not the work. At 83 % of the card the port left no room for
  pipeline scratch, render targets and the driver; the driver refused, textures never became
  resident, and the picture showed black patches. In frames under 3,900 draws (an early error in
  the draw filter, not the static window) the GPU went 46.5 → 22.8 ms and 7.8 → 10.2 fps; those
  frames are not the result above.
- **wave72** costs 4 % of the frame against wave71 (7.60 → 7.30 fps): water is drawn again, and the
  paired forms compile to DXIL up to 705 KB, so 280 pipelines finish after their wait budget
  (`VICTORY_PIPELINE_WAIT_MS=1500`) and the first frames after loading drop 190–300 draws.
- **wave73** `BARRIER_SKIP` is −0.3 %: an empty global UAV barrier is not where the GPU time goes.
  `PORT_GUARD` is ≈ −6.5 % (138 → 129 ms) at ±5 % noise — plausible, not yet promoted to the profile.
- **wave74** is a diagnostics build with a timestamp before every command, which stops the GPU from
  overlapping independent work: 3.3 fps, 182.0 ms of GPU time by command. The shares are the point:
  indirect 86.8 ms on 3 577 commands, compute dispatches 80.4 ms on 1 278, mesh 7.4 ms on 258, plain
  draws 2.1 ms on 227. The top compute programs are `CS_CloudMultiScatteringCache` at 27.1 ms a
  frame (three launches of 9–11 ms), `CS_SkyRadianceCache` 8.8, `CS_SkyRadianceCache_Camera_Gather`
  6.5, and the `CS_Gather_Classified_*` family at 1.8–5.6 each.
- **wave77 and wave78** tried to test whether those compute loops run to the loop limit, with
  `VICTORY_SHADER_LOOP_LIMIT=1024` and `65 536`. Both crashed the game on entering the world at the
  same address (`+0x23cf683`, a write to 0): the game has an honest compute loop longer than 65 536
  iterations, so the limit cannot be lowered blindly.
- **wave79** is the upstream release without its `VICTORY_POKE`; it crashed at the same address.
  With the poke (wave80) the world loads, which is what makes the comparison in the next section
  possible.
- **wave82** is one run with `VICTORY_SINGLE_BACKEDGE=1`: no stack overflows, and both refused
  pipelines are created (`fdd56d97a806bcca` `CS_Prop_BatchNoCull`, `ef154ebc9e03d1b1`
  `CS_PreSimWithDisturb`). Then the game crashes at world entry: 34 s without a frame while 1 300+
  pipelines compile under the new cache key, with 3.6 GB of memory available and the game in swap;
  the title's own watchdog then ends the process at `0xc0000005` `+0x23cf683`, a write to 0. A
  snapshot with the flag has not been checked since.

---

## ▍ Against the upstream release, in one scene

Same machine, same profile, same camera, one run each, our build against cool_fox v2026.11.29.02.
The lines after +330 s with 4 500–5 300 draws, 15 in each run; each cell is the median, then the
smallest and the largest line:

| | Upstream release (wave80) | This build (wave81) |
|---|---|---|
| fps | 4.0 (2.5–4.4) | 10.7 (8.9–11.3) |
| frame | 252 ms (226–393) | 93 ms (89–112) |
| preparing | 86 ms (36–233) | 48 ms (39–69) |
| GPU time | 60 ms (17–182) | 8 ms (3–19) |
| returning shader bytes | 95 ms (17–182) | 38 ms (16–53) |
| draws dropped | 285 a frame | 293 a frame |

So 2.7x in these frames, and 2.3x over all the lines after +330 s (4.3 against 9.8 fps). In frames
of 3 900 draws or more, 3.9 against 9.4 fps.

Two things are worth saying plainly. First, the comparison is one run each, and one run is one run.
Second, the upstream release is a snapshot of a different tree with different defaults: its budget
rule (#179) landed after the build, so the release does not read `VICTORY_CARD_BUDGET_MB`; it runs
at 93 % of the card and logs 99 refusals a run. Part of the gap is the profile, not the code.

---

## ▍ What other forks report, and why the numbers are not comparable

| Source | Hardware, layer | Scene, resolution | Number |
|---|---|---|---|
| TaynanGT, `docs/laptop-16gb.md` | RTX 3050 6 GB laptop, i7-13700H, 16 GB, Windows | world, 960x540 (the same internal size as ours) | 548–881 ms a frame (1–2 fps) |
| cool_fox, `docs/linux.md`, 26 Nov | RTX 5060 8 GB, Fedora, the same GE-Proton 11-14 | opening scene, 1080p | ~200 ms a frame, GPU 93–100 % busy |
| cool_fox, `docs/findings.md` | 7900 XTX, 12900K, Windows | the first reference scene, 1440p | 46–53 ms a frame; in a 55 ms frame: prep 48, GPU 41 |
| Hydra README | RTX 3060 12 GB, 5600X, Windows, 1080p DLSS Performance (960x540) | 3.9–5.5k draws | 15.6–21.7 fps; GPU 33.6 ms, prep 19–25 |
| foxhound README | RTX 4070 SUPER, 7800X3D, 1440p DLSS Quality | driving, "the heavy part after the boat" | 33 ms; 16–21 fps at 8k draws |
| Marvisak #3878, #3635 | synthetic bench, RX 6800 | — | not fps |
| "43–68 fps", "25+ fps" | Hydra frame generation 2x, NVIDIA release | presented frames, scene unnamed | not rendering speed |

> [!NOTE]
> The honest reading: **of the published numbers collected in the table, on 6 GB-class cards in a
> heavy scene, none is above our 7.60 fps.** What looks like more elsewhere is frame generation (2x
> presented, not rendered), DLSS, 12–24 GB of VRAM, a top-end CPU, Windows instead of Proton, or a
> different scene.

The one target worth chasing is Hydra on Windows, at roughly 2x. Part of that gap is the Proton
layer, part is their optimisations, and part is a cut-down picture: `LOW_SHADOWS=1024`,
`LOW_VOLUMETRIC=1`, `LOD_SCALE=0.25`, `SMALL_CULL=4.5`, `VEHICLE_LOD_BIAS=1.5` change what is drawn,
and those switches are only acceptable with the user's consent.

TaynanGT's 548–881 ms on a 3050 6 GB is the closest analogue by VRAM and internal resolution, and it
is 4–6 times slower than this tree. That is not a claim of superiority over their code: it is a
different tree, a different profile and a different day.

---

## ▍ Caveats, in one place

- **One run per cell.** The tables above are medians of one run each. A repeat can move a cell by
  5–10 %, and the wave72/71 difference of 4 % is at the edge of what one run can resolve.
- **Diagnostics builds are slower by design.** `VICTORY_GPU_TIMING` inflates the frame about 3x and
  `VICTORY_DRAW_PARTS` about 1.3x. Only the shares are comparable.
- **Cold caches.** A run with a new translator or a new flag in the cache key pays for compilation
  during the measured window: wave66's windows read 8.0, 6.9, 5.4 and 3.8 fps as the cache warmed.
- **Scenes differ between people.** "The reference scene" here means the frozen scene under the failure
  screen. Someone else's "reference scene" may be the cutscene, the drive, or the open world.
- **The layer differs.** Proton and vkd3d-proton are part of every number. Two teams measured two
  cards: 24 fps on an RTX 4070 SUPER on Windows and 3.7 fps on an RX 9070 XT under Proton. That is
  why this repository reports Linux only.
- **Pixels are nearly free here.** 2.25 times the pixels (853x480 → 1280x720) cost 5 % of the frame,
  so a lower resolution is not a lever and the numbers are not resolution-sensitive in the way other
  forks' are.

---

## ▍ 3 December: this tree

The same machine, save and profile as above. Each row is one 480-second wave;
the warm-up and the first two minutes of the world are not in the median.

| build / flags | fps | frame | prep | GPU | back | draws |
|---|---:|---:|---:|---:|---:|---:|
| this tree, control (wave 392) | 9.55 | 104.5 | 54.8 | 9.6 | 17.0 | 3170 |
| this tree, `VICTORY_PREP_THREADS=4` (393) | 10.20 | 97.7 | 46.8 | 13.9 | 15.5 | 3495 |
| FSR FG on the iGPU, inputs captured (401) | 9.65 | 104.0 | 42.5 | 15.4 | 14.8 | 3485 |
| upstream `cool_fox@821654f`, warmed (415) | 4.50 | 224.1 | 43.0 | 165.0 | 15.8 | 3567 |

The last row is not a verdict on upstream: that tree has no
`VICTORY_MESH_LAUNCH`, this fork's 2x path, so the card spends 165 ms a frame
without it. Under FSR frame generation the presented rate was 22–24/s from
27–29 rendered/s in the menu, and 24 slots a second from about ten rendered
frames in the world; the generated interface and the smoothness are still open.
Raw results for all waves are in `lab/wave-results-2026-11-30_2026-12-03.txt`.

---

## ▍ 4 December: this tree, today

The same machine and profile. Each row is one 480-second wave; the warm-up and the first two minutes
of the world are not in the median. This is a different set of builds from 3 December, so the two
tables are kept separate.

| build / flags | fps | frame | prep | GPU | back | draws |
|---|---:|---:|---:|---:|---:|---:|
| control (445) | 10.80 | 92.4 | 47.7 | 13.9 | 12.5 | 3 367 |
| 445, heavy part | 10.30 | 97 | — | — | — | 3 458 |
| FG, `FG_DEFER=1`, 720p (471) | 10.30 | 96.8 | — | — | — | — |
| descriptor fix, `TIMEUP`, 480 s (472c) | 8.95* | 112* | — | — | — | — |
| cold promotion run (473) | 4.45* | 225* | — | — | — | — |

`*` Invalid. 472c held 480 s without a hang, but `making 232` means the route was still warming, so
8.95 / 112 is not a verdict on the descriptor fix. 473 and 473b are cold too (2 626 translations,
`making 458`), with stop at 263; they are not a verdict on promotion. A clean repeat is still owed.

The frame at 445 is 47.7 + 13.9 + 12.5 = 74.1 ms; the other 18.3 ms is the rest of the frame. Heavy
frames read 10.3 / 97 ms at 3 458 draws. With FG at 720p (471) the honest rate is 10.3 / 96.8 ms and
**12.8–14.0 presented frames a second**; at 1080p (470) the presented rate is 12.4–13.0/s. FG is a
bonus on top of honest work, not a replacement for it.

The hang class (441/442) is one bug with four triggers: 100 % GPU, 0 % memory, 34.1–34.6 W; Xid 109
arrives 30 s after the last frame. `VICTORY_INDIRECT_WINDOW=0` is the discriminator.

<br>

<div align="center">

*wine-city · measured, not promised*

</div>
