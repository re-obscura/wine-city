<div align="center">

# Documentation map

### The map of the tree — measurements, the tools that produce them, and the notes that explain them

*Open numbers. Open lab notebook. No hype.*

<br>

[**Start here**](#-start-here) &ensp;·&ensp;
[**Performance**](#-performance) &ensp;·&ensp;
[**Lab notebook**](#-the-lab-notebook) &ensp;·&ensp;
[**Engine & tools**](#-engine-and-tools) &ensp;·&ensp;
[**Development**](#-development) &ensp;·&ensp;
[**Reading a number**](#-how-to-read-a-number)

</div>

<br>

Everything in this tree is either a measurement, a tool that produces one, or a note that explains
one. Start with the top-level [README](../README.md), then pick a track. The notebook is current
through **4 December 2026**; runs are filed by date.

> [!NOTE]
> Commit hashes in the lab notes name the development tree. The public repository is a single
> squashed commit, so those hashes do not resolve here; the measurements and files are the record.

---

## ▍ Start here

| File | What it answers |
|:--|:--|
| [status.md](status.md) | Where the tree stands now: numbers, what works, what is open, the next gates |
| [lab/why-wine-city.md](lab/why-wine-city.md) | Why this fork exists and not an existing one |
| [benchmarks.md](benchmarks.md) | The measured runs, scene by scene, with hardware and conditions |
| [../README.md](../README.md) | What it is, how to build it, how to run it |

---

## ▍ Performance

| File | What it covers |
|:--|:--|
| [performance.md](performance.md) | The frame model: fixed cost, price per draw, GPU time, shader-byte return |
| [roadmap.md](roadmap.md) | The ordered plan to 24 honest fps, each item with its expected gain |
| [benchmarks.md](benchmarks.md) | Every measured run and the forks' numbers that are not comparable |
| [flags.md](flags.md) | Every `VICTORY_*` switch in the profile, with its default |

---

## ▍ The lab notebook

| File | What it is |
|:--|:--|
| [lab/README.md](lab/README.md) | How the notebook is organised and how to read a number |
| [lab/levers.md](lab/levers.md) | **Read before proposing a lever:** tried, rejected, partial, open |
| [lab/runs-2026-12-04.md](lab/runs-2026-12-04.md) | The latest runs: constant promotion, deferred FG, descriptor and promotion paths |
| [lab/runs-2026-12-03.md](lab/runs-2026-12-03.md) | Earlier runs: prep threads, mesh, iGPU FG, upstream |
| [lab/wave-table.csv](lab/wave-table.csv) | Every wave's fps, frame split, draws, VRAM, power, crash/Xid |
| [lab/measurements.md](lab/measurements.md) | The measurement protocol and the table of earlier runs |
| [lab/journal.md](lab/journal.md) | The chronology: what was measured, seen and decided |
| [lab/abi-constants.md](lab/abi-constants.md) | The per-draw constant ABI and why root constants were rejected |
| [lab/ports.md](lab/ports.md) | What was taken from other forks, with their numbers |
| [lab/frame-budget.md](lab/frame-budget.md) | What is innate in a frame and what is our choice |

---

## ▍ Engine and tools

| File | What it covers |
|:--|:--|
| [architecture.md](architecture.md) | The layer's structure: loader, HLE, D3D12 host, shader translator |
| [linux.md](linux.md) | Running under Proton: the view-tree, ICDs, priorities, gotchas |
| [profiling.md](profiling.md) | How to look at where the time goes |
| [replay.md](replay.md) | Frame recording and replay |
| [findings.md](findings.md) | Upstream's measurement notes on the shared code |
| [wave64-folded.md](wave64-folded.md) | The folded wave64 form |
| [fork-ray-tracing.md](fork-ray-tracing.md) | The ray-tracing path and its limits |
| [tools.md](tools.md) | `corpus`, `dump`, `membench`, `warm` and the vkd3d stand |
| [README-fxceless.md](README-fxceless.md) | Upstream commands and debugging switches |

---

## ▍ Development

| File | What it covers |
|:--|:--|
| [STYLE.md](STYLE.md) | The house style used by these pages |
| [../CONTRIBUTING.md](../CONTRIBUTING.md) | The one rule, how to measure, flags, tests, review, good first issues |
| [known-issues.md](known-issues.md) | The defects that remain, with the cause where known |
| [bug-journal.md](bug-journal.md) | Older defect notes |
| [buffer-admission-performance.md](buffer-admission-performance.md) | Buffer admission and memory pressure notes |
| [asset-policy.md](asset-policy.md) | What may and may not live in this tree |
| [../CREDITS.md](../CREDITS.md) | Upstream attribution and the people whose work this builds on |

---

## ▍ How to read a number

- Every number carries its machine, scene, draw count and resolution. Unless stated otherwise:
  Ryzen 7 5700G, RTX 2060 6 GB, 30 GB RAM, Fedora, GE-Proton 11-14, 1280×720 output at render scale
  0.75 (960×540 internal), Series S.
- A run is 480 seconds; the last five minutes are the summary. The scene drifts ±10–15 % between runs,
  so a change below ~5 % is not a result.
- The raw driver output is kept in [lab/wave-table.csv](lab/wave-table.csv); the wave numbers in the
  text refer to it.
- If a lever is in [lab/levers.md](lab/levers.md) as `rejected` or `no gain`, do not propose it again
  without new evidence.

---

<div align="center">

*wine-city · measured, not promised*

</div>
