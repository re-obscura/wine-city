<div align="center">

# wine-city

### Linux / Proton-first fork of [cool_fox](https://github.com/DoubleGhosty/cool_fox) (VIctory) for 6 GB NVIDIA cards

*Open numbers. Open lab notebook. No hype.*

<br>

[**Status**](#-status-at-a-glance) &ensp;·&ensp;
[**What this is**](#-what-this-is) &ensp;·&ensp;
[**Quick start**](#-quick-start) &ensp;·&ensp;
[**Docs**](#-documentation) &ensp;·&ensp;
[**Help**](#-how-to-help) &ensp;·&ensp;
[**License**](#-license)

</div>

<br>

> [!IMPORTANT]
> **Legal notice.** This repository contains no game code, keys, assets, saves, or executables, and does not link to any. Use it only with software you are legally entitled to run.
> The original code here is **GPL-3.0-or-later**; upstream attribution is in [CREDITS.md](CREDITS.md).

---

## ▍ Test rig

Everything in this README was measured on **one machine**:

| Component | Value |
|:--|:--|
| **CPU** | Ryzen 7 5700G |
| **GPU** | RTX 2060 · 6 GB |
| **RAM** | 30 GB |
| **OS** | Fedora |
| **Runtime** | GE-Proton 11-14 |
| **Output** | 1280×720 at render scale 0.75 (960×540 internal) |
| **Profile** | Series S |

---

## ▍ Status at a glance

| Area | State |
|:--|:--|
| **Honest render** | **10.8 fps / 92.4 ms** (wave 445, 3,367 draws) |
| **Heavy scenes** | 10.3 fps / 97 ms at 3,458 draws (445 heavy) |
| **Light scenes** | up to **~22 fps peak** — 21.7 at 1,426 draws (wave 423), 20.9 at 1,443 (wave 432); a peak, not a 480-s median |
| **Frame split** | prep **47.7** ms + GPU **13.9** ms + copy-back **12.5** ms (wave 445) |
| **Watch arena** (opt-in) | wave 496: **10.8 / 93.0 ms** at 3,494 draws, heavy **10.7 / 93** at 3,640; `ask_once` 12.5 → 8.0 ms, `GetWriteWatch` 842 → 690 calls; `VICTORY_WATCH_ARENA=1 VICTORY_WATCH_CHUNK_MB=0` |
| **Target** | **24 fps honest** (41.7 ms) — a plan, not a measured result; gated on the GPU-hang root cause and a cheaper descriptor/constant ABI ([roadmap](docs/roadmap.md)) |
| **Frame generation** | *experimental bonus* — FSR 3.1.6, x2 with `FG_DEFER`: wave 471 reads 10.3 / 96.8 honest and presents **12.8–14.0/s (×1.6–1.7)**; a bonus on top of honest work, not a replacement |
| **Platform** | Linux/Proton measured; the Windows path is inherited and not measured here |
| **Release** | none yet — build from source |

### Road to 24 fps (plan, not a measurement)

```text
now     10.8 fps  ██████████--------------
target  24   fps  ████████████████████████
```

> [!NOTE]
> **How to read the numbers.** Every number is a **480-second run on the same save**, read from the layer's own frame line. Raw results: [docs/lab/wave-table.csv](docs/lab/wave-table.csv) · method: [docs/lab/measurements.md](docs/lab/measurements.md).
> A change below **~5 %** of the frame is *not* a result: the scene drifts **±10–15 %** between runs. The components are medians of their own and need not add up to the frame.
> A finished 480-second wave is not automatically a valid number: 472c ended without a hang, but its figures were invalid because the route was still warming; the cold 473/473b runs are not a verdict either.

---

## ▍ What this is

### ◆ A Linux/Proton profile that works

`scripts/wine-city-proton.sh` sets every variable, with the measurement that chose it. Part of the path: GE-Proton 11-14 with the wineserver view-tree, vkd3d-proton, ICD selection through Wine's Unix environment, and the water retry.

### ◆ A 6 GB budget, not a big-card profile

The card is planned at **55 %** (3,379 MB), textures at **2,400 MB**. Refusals go to zero and the frozen scene gains **+27 %** over the 83 % budget (waves 70/71). Against the upstream release in the same scene the tree is about **2.7×** (waves 80/81).

### ◆ An open lab notebook

Every lever has a number, a source and a status:

- [levers.md](docs/lab/levers.md) — closes what was already tried
- [runs-2026-12-04.md](docs/lab/runs-2026-12-04.md) — the latest runs
- [wave-table.csv](docs/lab/wave-table.csv) — every wave

### ◆ An iGPU frame-generation experiment

The **2060 renders**, the **Vega 8 generates and presents**. The x2 queue, scene-depth selection by motion and HUD-less composition exist; the CPU blend and the missing motion pairs still keep it out of normal play. Status and logs: [docs/lab/runs-2026-12-04.md](docs/lab/runs-2026-12-04.md).

<br>

> [!WARNING]
> **What is *not* here:** no 24 fps claim, no "25 fps on a 5090" claim, no private build.
> The public 6 GB class renders 10–14 fps; this tree is in that class, on Linux, with the numbers open.

---

## ▍ Quick start

### Requirements

| | |
|:--|:--|
| **OS** | Fedora, or another Linux with the proprietary NVIDIA driver |
| **Runtime** | GE-Proton 11-14 (view-tree build when available) |
| **CPU** | AVX2 / BMI / FMA |
| **GPU** | 6 GB NVIDIA card |
| **RAM** | at least **16 GB free** at world entry (the process peaks around **21 GB**) |
| **Game files** | your own complete dump of the title, outside this checkout |

### 1 · Build from source

*No release is published yet.*

```sh
sudo dnf install clang llvm
cargo install --locked cargo-xwin
cargo xwin build --release --locked -p victory --target x86_64-pc-windows-msvc
```

That leaves `target/x86_64-pc-windows-msvc/release/victory.exe`.

<details>
<summary><b>Diagnostics build</b> — log lines, F3 panel, frame recording</summary>

<br>

```sh
cargo xwin build --profile diag --features diagnostics --locked -p victory --target x86_64-pc-windows-msvc
```

</details>

### 2 · Run

```sh
WINE_CITY_GAME_DIR=~/Games/MyDump scripts/wine-city-proton.sh
```

> [!NOTE]
> The launcher looks for `title.exe` inside `Game/`. If your executable has
> another name, set `VICTORY_GAME_EXE` to it (the same variable works in the
> Windows launchers).

> [!CAUTION]
> The first start translates and compiles every shader for minutes and is the one that can run out of memory. Start it the way the measurements do — as a user service the kernel can sacrifice first:
>
> ```sh
> WINE_CITY_GAME_DIR=~/Games/MyDump scripts/dev/wave-launch.sh 1
> ```

### 3 · Tune

Any `VICTORY_*` variable you set **wins** over the profile's default.

| Where | What |
|:--|:--|
| [docs/flags.md](docs/flags.md) | the full list of switches |
| [docs/linux.md](docs/linux.md) | the Linux path, its gotchas and the measured settings |

---

## ▍ Documentation

Start with [**docs/README.md**](docs/README.md) — the map of everything. The short version:

| Read | For |
|:--|:--|
| [docs/status.md](docs/status.md) | where the tree stands now, what is open, the next gates |
| [docs/benchmarks.md](docs/benchmarks.md) | the measured runs, scene by scene, with conditions |
| [docs/performance.md](docs/performance.md) | where a frame goes and what each part costs |
| [docs/roadmap.md](docs/roadmap.md) | the ordered plan to 24 honest fps |
| [docs/lab/levers.md](docs/lab/levers.md) | what was tried, rejected, or is still open — **read before proposing a lever** |
| [docs/lab/runs-2026-12-04.md](docs/lab/runs-2026-12-04.md) | the latest runs, including the iGPU FG work |
| [docs/known-issues.md](docs/known-issues.md) | the defects that remain |
| [docs/flags.md](docs/flags.md) | every profile switch and its default |

---

## ▍ How to help

> **The project needs testers more than opinions.**

| Track | What to do |
|:--|:--|
| **Linux testers** | Run other NVIDIA cards (6–12 GB) and distributions. A run is one wave; the log is enough to compare. |
| **Ports & measurements** | Open items live in [docs/roadmap.md](docs/roadmap.md) and [docs/lab/levers.md](docs/lab/levers.md). Do not re-propose a `rejected` lever without new evidence. |
| **iGPU frame generation** | Works as a bonus: wave 471 presents **12.8–14.0/s** at 10.3 honest (`FG_DEFER`); the pacer and the picture are still being tuned. Code: `ffx-framegen` · state: [docs/lab/runs-2026-12-04.md](docs/lab/runs-2026-12-04.md). |

Before a pull request, read [CONTRIBUTING.md](CONTRIBUTING.md).

> [!TIP]
> **The one rule:** every performance change carries before/after numbers from one scene, or a test that fails without it.

---

## ▍ Maintainer and contributors

**Maintainer and contributor:** [re-obscura](https://github.com/re-obscura)

This is a fork. The upstream projects and the people whose code, ports and measurements made it possible are credited in [CREDITS.md](CREDITS.md). They are upstream attribution, **not** the contributor list of this fork. The GPL requires their notices to stay in the source and in the credits; they do.

---

## ▍ License

**GPL-3.0-or-later** — see [LICENSE](LICENSE) and [docs/asset-policy.md](docs/asset-policy.md).

Upstream: [cool_fox](https://github.com/DoubleGhosty/cool_fox) (DoubleGhosty) and the VIctory lineage (Marvisak and contributors); the full list is in [CREDITS.md](CREDITS.md).

<br>

<div align="center">

*wine-city · measured, not promised*

</div>
