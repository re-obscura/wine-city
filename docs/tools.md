<div align="center">

# Tools

### Each tool in the tree, and the question it answers with a number

*Open numbers. Open lab notebook. No hype.*

<br>

</div>

<br>

> [!NOTE]
> Upstream document — kept in its original wording.

Everything here runs without the game unless it says so, and was built to answer
one question with a number. Sources and commands are in the tree; run numbers
refer to `docs/lab/`.

## Offline, native, no device

### `examples/corpus` — what the shaders name and read

```sh
cargo run --release -p victory-shader --example corpus -- \
    <cache>/pipelines/known-shaders.bin [hashes.txt] [known-pipelines.bin]
```

Translates the programs of the shader book (all, or those whose hash is in the
list) and counts: table entries named by kind (SRV, sampler, CBV, UAV), slots
the host copies up to the farthest register of each table, descriptor loads at
a fixed address, descriptor sites at a computed address, the programs' own
constant tables. With a pipeline book it also lists the pipelines that hold a
program with a constant table. `<cache>` is `VICTORY_CACHE_DIR` of a run.

It reads no device and writes no cache: 3 161 programs in 12 s, the whole book
of 19 137 in 167 s. What it showed on 30 November: 311 194 slots copied for
47 722 named entries and 49 703 fixed-address loads — the host copies about six
slots per descriptor a shader reads.

### `examples/dump` — the containers as the host compiles them

```sh
DUMP_WAVE=32 VICTORY_SINGLE_BACKEDGE=1 cargo run --release -p victory-shader --example dump -- \
    <cache>/pipelines/known-shaders.bin <hashes.txt> <out-dir>
```

Writes `<hash>.dxil` for each program, through the same entry as the game
(`emit::with_shader` + `emit::translate`) and with the wave size of the GPU:
`DUMP_WAVE=32` is the default, the value for an NVIDIA host. Without it the
translator assumes 64-lane waves and every "does not translate" of the log
translates. Every `VICTORY_*` switch is read as a run reads it. The output goes
to `tools/vkd3d-stand` and `backedges.py`.

## With the GPU, no game

### `victory warm` — pipelines ahead of a run, and the VRAM ladder

```sh
victory warm --used --jobs 4 --limit N      # N pipelines earlier runs drew with
victory warm --these <n>,<n>,...            # given pipelines of the book
```

`--limit N` in steps (100, 300, 600, 1000, 1500) with `nvidia-smi --query-gpu=memory.used`
sampled twice a second is the ladder: how much card memory the made pipelines
hold. `scripts/dev/warm-launch.sh N` runs `warm-one.sh` as a user service and
samples the GPU's memory use; `warm-these.sh` does the same for `--these`. Findings of
30 November: ordinary pipelines take about 250 MiB however many there are; the
300 heaviest (constant tables of up to 1 432 KiB) add 1.96 GB in one step and
14.7 GB of RSS on 126 pipelines.

### `tools/membench` — memory and descriptor latencies

A D3D12 compute bench without a window: dependent reads from VRAM and from
CPU memory, streaming reads, CPU↔GPU visibility without copies, descriptor
creation and copy costs, a bindless texture by index. Build with
`clang-cl`/`lld-link` (`scripts/dev/build-env.sh`), run under Proton. Results and
conclusions are in [tools/membench/README.md](../tools/membench/README.md).

### `tools/vkd3d-stand` — the host's compiler with symbols

vkd3d-proton's shader compiler built from source with `-g`, and a program that
hands it a dumped container. For pipeline threads that "overflowed their stack":
[tools/vkd3d-stand/README.md](../tools/vkd3d-stand/README.md).

## A measured run

```sh
scripts/dev/wave-launch.sh 82 VICTORY_SINGLE_BACKEDGE=1   # the game as a user service, log in $WINE_CITY_TMP
scripts/dev/abwatch.sh 82 780                            # screenshots, memory and GPU samples, stops the run
python3 scripts/dev/absum.py wave82 300                   # medians of the frame lines after 300 s
python3 scripts/dev/abphases.py wave82 3 VICTORY_PORT_GUARD   # the phases of an in-run A/B
```

- `wave-launch.sh` refuses to start under 16 GB available: the process peaks at
  21 GB at world entry.
- `abwatch.sh` reads the port's line `N fps, X ms/frame (A preparing…; B on the GPU;
  C copying back…)` every 5 s and writes `waveN-mem.log` (RSS, swap, available,
  card memory) and `waveN-gpu.log` (utilisation, clocks, power, temperature).
- `absum.py` prints medians for a window, split by draw count (the scene
  alternates between about 3 300 and 4 500 draws a frame).
- `abphases.py` reads the lines `A/B phase … bits … on […]: … frames, mean … ms,
  median …` of `VICTORY_AB=<seconds>,<switch>,<switch>`: both sides of a switch
  in one scene, which is the only comparison that holds within ±5 %.
- `shotloop.sh N <seconds>` takes a screenshot of the game window every so
  often; `keys.sh` sends real key presses to a build without `VICTORY_KEYS`.

Diagnostics build (`cargo build --profile diag --features diagnostics`): 
`VICTORY_GPU_STAMPS=1` stamps every submission on the GPU, `VICTORY_CARD_SPANS=1`
says how much of the frame nothing of ours was queued, and `VICTORY_GPU_TIMING=1`
with `VICTORY_D3D12_DRED=1` times every command and sums it by pipeline
(`the card's time by command`). The timing build makes frames about three times
longer; the shares are what it is for.

## Tests under Proton

```sh
scripts/dev/wtest.sh <tree> victory-shader "" release
scripts/dev/wtest.sh <tree> victory-gpu descriptor release
```

Builds a package's library tests for `x86_64-pc-windows-msvc` and runs them
under Proton without the game. Known failures on the reference machine: two in
`victory-shader` (the driver accepts a zero DXIL digest; an old `permlane`
modifier) and four in `victory-gpu` (one in `descriptor::host`, three in `watch`),
all present before the ports of 30 November.

## One target directory per tree

Cargo takes a path dependency for fresh when the previous build's file list
still exists — in another worktree sharing `CARGO_TARGET_DIR` it does — and
links the other tree's rlib. Give each worktree its own target directory on
disk, and after working in a worktree run `cargo clean -p <workspace crates>`
for every profile before building the main tree again.


---

<div align="center">

*wine-city · measured, not promised*

</div>
