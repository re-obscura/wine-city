<div align="center">

# wine-city lab notebook

### The public form of the working journal kept while building wine-city

*Open numbers. Open lab notebook. No hype.*

<br>

[**Files**](#-files) &ensp;·&ensp;
[**How to read**](#-how-to-read) &ensp;·&ensp;
[**How to extend**](#-how-to-extend)

</div>

<br>

What this is: the public form of the working journal kept while building
wine-city, a Linux/Proton-first fork of [cool_fox](https://github.com/DoubleGhosty/cool_fox)
(VIctory) for small NVIDIA cards. The source notes were written in Russian
during runs on 29–30 November 2026; these files are the translation, edited
for publication. The numbers are unchanged.

---

## ▍ Files

| file | contents |
|---|---|
| `journal.md` | the chronology: what was measured, what was seen, what was decided |
| `frame-budget.md` | the model of a frame: where the time goes, what is innate, what is our choice |
| `measurements.md` | the measurement protocol and the table of runs |
| `abi-constants.md` | the ABI of per-draw constants and the root-SRV promotion |
| `ports.md` | what was taken from other forks, with the numbers they came with |
| `why-wine-city.md` | why this tree exists and not one of the existing forks |
| `levers.md` | **the register:** what was tried, rejected, partial, or is still open — read before proposing a lever |
| `runs-2026-12-03.md` | the latest runs: prep threads, mesh, iGPU frame generation, upstream |
| `cpu-2026-12-05.md` | the CPU offloading round: send thread, flush beside, result ring, copy locks; the env-lookup regression; the two experiments that stalled |
| `wave-table.csv` | every wave's fps, frame split, draws, VRAM, power, crash/Xid |
| `wave-table.md` | the same table with the top/bottom and the caveats |
| `wave-results-2026-11-30_2026-12-03.txt` | the driver's raw results for all waves |

---

## ▍ How to read

- Every number carries its conditions: machine, scene, draw count, resolution,
  layer. Unless stated otherwise everything was measured on one machine:
  Ryzen 7 5700G, RTX 2060 6 GB, 30 GB RAM, Fedora, GE-Proton 11-14
  (vkd3d-proton `vkd3d-1.1-5769-gcae8353ed`), output 1280×720 at render scale
  0.75 (960×540 internal), Series S profile.
- A change below ~5 % of the frame is not a result: a single run's noise is
  ±10–15 %. Smaller effects go through the in-run A/B (`VICTORY_AB=<s>,<switch>`).
- In run tables, `frame` is the median frame time in milliseconds and the value
  in parentheses is the fps at that frame time.
- Shader and switch names (`CS_…`, `VICTORY_…`) are exactly as they appear in
  the code.

---

## ▍ How to extend

Every run is one entry with numbers and conditions: what was changed, the
before/after measurement, and the decision (kept, rejected, or still open).

---

<div align="center">

*wine-city · measured, not promised*

</div>
