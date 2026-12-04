---
name: Performance report
about: Frame time or memory on a small NVIDIA card under Proton/vkd3d
labels: performance
---

wine-city's numbers are measured on one machine (Ryzen 7 5700G, RTX 2060
6 GB, 30 GB RAM, Fedora, GE-Proton 11-14, 1280x720 at render scale 0.75,
Series S profile). A report without these conditions is hard to compare.

**Hardware**: CPU, GPU and VRAM, RAM, driver version
**Layer**: Proton/vkd3d (which GE-Proton) or Windows
**Scene**: which scene, how long the run, how many draws a frame
**Resolution**: output mode and render scale

## Log lines to attach

- The frame line, once every few seconds of the run:

  `N fps, X ms/frame (A preparing: ...; B on the GPU; C copying back ...), D draws/frame, E dropped without ...`

  The README's numbers are medians over 5-second rows of these lines.
- Telemetry lines around them: the game's and the card's memory, "no room"
  lines, landing/merge timings, texture queue state.
- For a pipeline change: the `shader translated` / `shader does not translate`
  lines and `refused-pipelines.txt` from the cache folder.

## A/B in one run

A run is launched with `scripts/dev/wave-launch.sh <waveN>`; the frame lines
land in `runs/wave<N>.log`. `scripts/dev/absum.py <waveN> <skip>` prints the
medians of one window, split by draw range.

`VICTORY_AB=<seconds_per_phase>,<FLAG_A>,<FLAG_B>` measures both sides in the
same scene: the title alternates the flags and prints

  `A/B phase N bits M on [...]: F frames, mean ..., median ..., p90 ..., D draws a frame`

per phase. Summarize with `scripts/dev/abphases.py <waveN> <skip> <FLAG_A>,<FLAG_B>`;
a whole run is summarized with `scripts/dev/absum.py <waveN>`.

**Before** (median ms/frame, fps, GPU ms, draws):
**After**:
