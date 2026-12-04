<div align="center">

# Contributing

### How to send a change that is measured, not guessed at

*Open numbers. Open lab notebook. No hype.*

<br>

[**The one rule**](#-the-one-rule) &ensp;·&ensp;
[**One area per PR**](#-one-area-per-pull-request) &ensp;·&ensp;
[**Levers**](#-before-proposing-a-lever) &ensp;·&ensp;
[**Measure**](#-how-to-measure) &ensp;·&ensp;
[**Tests & CI**](#-tests-and-ci) &ensp;·&ensp;
[**Issues**](#-issues) &ensp;·&ensp;
[**Commits**](#-commits-and-review)

</div>

<br>

> [!IMPORTANT]
> **Maintainer and contributor: [re-obscura](https://github.com/re-obscura).** This is a fork of cool_fox/VIctory; the upstream attribution is in [CREDITS.md](CREDITS.md), not a contributor list.

---

## ▍ The one rule

The project is measured, not guessed at. A change that "feels faster" has been wrong here more than once — twice the picture broke while the numbers improved.

> [!TIP]
> **Every performance change carries before/after numbers from one scene, on one machine.** Or a test that fails without it.

A change without numbers is a proposal, not a patch. Numbers from two different scenes are not a result: the scene drifts more than the effect.

---

## ▍ One area per pull request

Send a few pull requests, each covering one area — descriptors, the submit path, texture formats, the profiler — not one pull request per small change. State the expected gain and the risk. Keep unrelated formatting out of a functional change.

---

## ▍ Before proposing a lever

Read [docs/lab/levers.md](docs/lab/levers.md). It records what was tried and what it cost: `rejected` (root constants, `PORT_CBV`, removing descriptor tables), `partial` (`TABLE_CBV_SRV`), `no gain` (`CARD_AWAKE`, `FILL_TITLE`, `GROUP_PACK`), and the measured ones (`MESH_LAUNCH`, `PREP_THREADS`, `WC_NO_BACK`).

> [!WARNING]
> Do not re-propose a closed lever without a new measurement or changed code; for a `partial`, name what exactly failed.

---

## ▍ How to measure

Reference machine: Ryzen 7 5700G, RTX 2060 6 GB, 30 GB RAM, Fedora, GE-Proton 11-14, output 1280×720 at render scale 0.75 (960×540 internal), Series S. Other hardware is welcome — say what it is.

1. **One scene.** A wave is 480 seconds on the same save; the last five minutes are the summary. The scene is 2,800–4,600 draws; compare by draw count, not by wall clock.
2. **One change.** Run the control and the change on the same scene. The noise of a single run is ±10–15 %; a change below ~5 % is not a result.
3. **In-run A/B when the effect is small.** `VICTORY_AB=<seconds>,<flag>,<flag>…` cycles combinations inside one run; each phase prints its own median, p90 and draw count. Fit a model over the phases.
4. **Keep the log.** The driver's `queue-results` line and the wave log are the evidence: fps, frame = prep + GPU + back, draws, VRAM, power, crash/Xid. Put the wave number in the commit message.
5. **Picture check.** A picture change needs the shader names from the log and a check by eye; an A/B fit with R² 0.956 once described a broken picture.

The full protocol and the earlier runs are in [docs/lab/measurements.md](docs/lab/measurements.md) and [docs/benchmarks.md](docs/benchmarks.md).

---

## ▍ New behaviour behind a flag

New behaviour sits behind an environment flag and is **off by default**. Without the flag the bytes and the behaviour stay as they were; the tests for the old path must still pass. The profile `scripts/wine-city-proton.sh` changes only with a measurement next to the change.

---

## ▍ Tests and CI

Run before sending:

```sh
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --locked
cargo xtask
```

The Windows executable is built with `cargo xwin build --release --locked -p victory --target x86_64-pc-windows-msvc` (see [docs/linux.md](docs/linux.md)).

> [!NOTE]
> A test that needs the title or the GPU belongs in the lab notebook, not in the unit suite.

---

## ▍ Issues

- **Performance:** the wave number, the control, the change, the log line and the hardware. Without a
  control the report cannot be scored.
- **Picture:** the scene, the shader names from the log, and what changed in the frame; no screenshots
  of the game in the repository.
- **Crash:** the last log lines, the exception/Xid, the save and the flags.

---

## ▍ What not to include

> [!WARNING]
> No game files, saves, keys, executables from the title, or screenshots of the game.

The repository is GPL-3.0-or-later; code from another project needs its name and licence in the commit and in [CREDITS.md](CREDITS.md).

---

## ▍ Good first issues

- **Linux testers:** another NVIDIA card (6–12 GB), another distribution, one wave with the log.
- **Mesh batches:** merge and measure `dc4a97f` (`VICTORY_MESH_BATCH=1`) with the read-back test.
- **Residency:** A/B `VICTORY_MEMORY_CARD_MB` 0 / 1024 / 2048 / 4096 on one scene.
- **Frame generation:** the CPU blend and the missing motion pairs; the state is in [docs/lab/runs-2026-12-03.md](docs/lab/runs-2026-12-03.md).
- **Ports:** review the three prepared branches (`port-guard`, `port-cpu`, `port-hle`) against [docs/lab/levers.md](docs/lab/levers.md).

---

## ▍ Commits and review

Commits in English, one logical change, the wave/measurement in the body. The maintainer reviews; a performance change without numbers is sent back, not merged.

<br>

<div align="center">

*wine-city · measured, not promised*

</div>
