<div align="center">

# Running on Linux (Fedora) with Proton

### What it took to run it under Proton on Fedora, in the order it was found

*Open numbers. Open lab notebook. No hype.*

<br>

</div>

<br>

> [!NOTE]
> Upstream document — kept in its original wording.

VIctory is a Windows program, and on Linux it runs under Proton, whose
vkd3d-proton turns Direct3D 12 into Vulkan. Where it stands (2026-11-26,
GE-Proton11-14, RTX 5060 8 GB, Xeon W-1390P, 62 GB, Series S at 1080p): menus
at 30 fps, the opening scene at about 200 ms a frame with the card 93-100 % busy,
the world loaded in 21 s. Rooms are too dark (no ray tracing, as on Windows).

What it took, in the order it was found (each in its own code comment):

- **The log.** Proton passes no stderr through: `VICTORY_LOG_FILE` (the script
  sets `~/.local/state/victory/victory.log`); crash reports and panics go there too.
- **The pipeline cache.** vkd3d-proton refused an empty pipeline library
  (`E_INVALIDARG` for a non-null pointer of length 0), so no pipeline was ever
  kept and every start compiled some 1,300 again.
- **A pipeline that ends its thread.** One compute shader (`fdd56d97a806bcca`)
  overflows a worker's 256 MiB stack in vkd3d-proton's DXIL-to-SPIR-V, and
  Wine ends the thread without a word; every frame then waited 500 ms for it.
  Dead workers are now noticed and replaced, and the pipeline is made once more
  on a thread with a 4 GiB stack (reserved, not committed;
  `VICTORY_PIPELINE_RESCUE=0`: not). Only if that thread ends too is the pipeline
  listed in `refused-pipelines.txt` in the cache folder (`VICTORY_REFUSED_RETRY=1`)
  and left out: its dispatch is then dropped, which #39 saw right before the
  title's write to 0 at `+0x23cf683`.
- **A pipeline first asked for on the title's thread.** A cold cache (any new
  translation switch re-translates every shader, so the early list's pipelines
  are still being translated while the world asks for them) has the
  dispatch that needs `CS_Prop_BatchNoCull` ask for it on the title's own
  thread, whose stack such a compile overflows at once: the thread ended with
  no word, and the frame never ended (runs 83 and 87). `VICTORY_PIPELINE_HANDOFF=1`
  makes a pipeline first asked for on a thread that is not one of ours on a
  thread with a 4 GiB stack of its own, whose end the workers notice.
- **The pipeline book across a translation switch.** `pipelines/known-pipelines.bin`
  (every pipeline the title created), `early-pipelines.txt` (those a run drew
  with, 3,583 keys) and `slow-pipelines.txt` hold the title's own code, not the
  translator's, and stay valid across a change of it: the early list is not what
  a new switch empties (run 87 read all of its keys and started 2,996 of the
  pipelines early within a minute), the translations are (4.6 GB in
  `cache-gtx/shaders`, kept under the translator's key and never read again),
  and the host pipeline library only where a pipeline's DXIL changed (a name in
  it holds the translated DXIL: run 87 loaded 2,973 of run 86's 3,001).
  `VICTORY_KEEP_PIPELINE_BOOK=1` names the translator that made the shaders in
  `translator.txt`, deletes only its translations when another translator starts
  or preloads (never the book, never `images/`, never the host pipeline
  library), and says before a start how many were deleted, that the book is
  kept, and that `victory warm --used` re-makes what the change invalidated. Off
  by default; `VICTORY_KEEP_OLD_SHADERS=1` deletes nothing at all.
- **The wineserver's views.** The title shows its physical pages in some
  30,000 views. The wineserver keeps a process's views in a list and walks
  all of them at every map and unmap, while the client holds Wine's one lock
  for all memory: 1-2 ms each, and every fault, protection change and write
  watch of every thread waited behind them (the title's own frame took a
  second). `patches/wineserver-view-tree.patch` (against GE-Proton11-14's wine) keeps them in
  a tree as well; built against GE-Proton11-14 and installed as the compat
  tool `GE-Proton11-14-victory`, which `scripts/play-proton.sh` uses when it
  is there. The title's own frame: about 18 ms.
- **Wine's memory lock otherwise.** `QueryWorkingSetEx` holds it while it reads
  `/proc/self/pagemap` (`VICTORY_COMMITTED_QUERY=1`, set by the script); write
  watches are asked in pieces of 8 MiB (`VICTORY_WATCH_CHUNK_MB`).
- **The card's memory.** Linux moves nothing that does not fit to the PC's
  memory: what the desktop asks for next is refused (the shell aborted).
  Freed texture and staging memory is used again once the card is done with
  it (`VICTORY_POOL_FENCED`), small cards keep fewer empty blocks, and under
  Wine the budget planned with is the system's less 1 GiB
  (`VICTORY_CARD_BUDGET_MB`).
- **Thread priorities.** Wine sets the niceness a thread's priority asks for
  only if it may raise priority (a hard `RLIMIT_NICE` above 20); otherwise all
  run alike and the title's threads wait for cores behind our pipeline
  workers and streaming. In the `gamemode` group (allowed -10 on Fedora): about
  105 ms a frame against 120, p90 114 against 140. The script says so when off.
- **Do not change `VICTORY_OUTPUT` on Series S**: any size but 1920x1080 made
  the title divide by zero at +0x28f03e8 while loading (its FidelityFX jitter).

## 1. What the PC needs

- **The NVIDIA driver from RPM Fusion** (`akmod-nvidia`), not nouveau.
  vkd3d-proton needs shader model 6.6 and mesh shaders, which it gets from the
  proprietary driver's Vulkan.
- **umu-launcher**, to run Windows programs under Proton outside Steam. It is not
  in Fedora's own repositories: take it from its GitHub releases. With
  `PROTONPATH=GE-Proton` (the script's default) it downloads GE-Proton itself.
  For Steam's Proton instead, see step 4.
- **Your own complete dump of the title**, outside this checkout.

## 2. Build victory.exe on Fedora

```sh
sudo dnf install clang llvm                       # clang-cl and llvm-lib for C parts of dependencies
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain none
. ~/.cargo/env
cargo install --locked cargo-xwin                 # Windows SDK and MSVC CRT, fetched on first use
cd cool_fox
cargo xwin build --release --locked -p victory --target x86_64-pc-windows-msvc
```

`rust-toolchain.toml` makes rustup install the pinned toolchain. The build ends in
`target/x86_64-pc-windows-msvc/release/victory.exe`. On first use, cargo-xwin downloads
the Windows SDK and CRT files, which come under Microsoft's license.

For the diagnostics build (log lines, F3 panel, frame recording):
`cargo xwin build --locked --profile diag -p victory --features diagnostics --target x86_64-pc-windows-msvc`,
then point `VICTORY_EXE` at `target/x86_64-pc-windows-msvc/diag/victory.exe`.

## 3. Start it

```sh
VICTORY_GAME_DIR=~/Games/MyDump scripts/play-proton.sh
```

[`scripts/play-proton.sh`](../scripts/play-proton.sh) sets what `Play-VIctory.cmd
pareto-residency` sets: the Series S profile and the residency settings.
`VICTORY_GAME_EXE` names the executable inside the dump (default `title.exe`). It turns
Linux paths into Wine's `Z:` paths, and keeps the shader cache in
`~/.cache/victory/cache-pareto` and saves in `~/.local/share/victory/data`, so a new
Wine prefix loses neither. The first start translates shaders and stutters; the
cache makes later ones smoother.

Settings you set yourself win, for example
`VICTORY_LOG=info VICTORY_PANEL=1 VICTORY_GAME_DIR=... scripts/play-proton.sh`.
`PROTON_LOG=1` makes Proton write its own log file into your home folder.

## 4. Or through Steam

Add `victory.exe` as a non-Steam game, force a Proton version in its properties
(Proton Experimental or GE-Proton), and set its launch options, with your own paths
written as Wine sees them:

```
VICTORY_GAME_DIR='Z:\home\you\Games\MyDump' VICTORY_CACHE_DIR='Z:\home\you\.cache\victory\cache-pareto' %command% run 'Z:\home\you\Games\MyDump\title.exe' --console series-s --execute
```

The settings in `scripts/play-proton.sh` go in front of `%command%` the same way.

## Switches added in December 2026 (all off by default)

Each port of that month is behind an environment variable and leaves the run as
it was without it. They were measured one at a time in a heavy outdoor scene
(about 3 700 draws a frame) on a Ryzen 7 5700G and an RTX 2060 6 GB: eight
minutes a run, the frame rate of the last five minutes compared with a run
without the switch. The run-to-run spread of that number is about 4 %.

| Switch | What it does | In that scene |
|---|---|---|
| `VICTORY_INDIRECT_MULTI=1` | the indirect draws that follow one another in a batch go to the card as one run | within the spread |
| `VICTORY_POOL_REUSE=1` | past the card's line a texture is still made in a free place of a partly filled pool block (needs `VICTORY_TEXTURE_POOL=1`) | within the spread; the pool alone was 8 % slower and took 250 MiB more |
| `VICTORY_KEEP_PIPELINE_BOOK=1` | on a translator change the pipeline book stays and only the translations are deleted | not measured (it changes loading after a translator change, not the frame) |
| `VICTORY_WC_NO_BACK=1` | a large copy that lies whole in write-combined memory is declared written and left on the card | within the spread: the copying back halves, but it is another thread's time; on a static screen the title then drew a third fewer draws, which is what stale shader results look like. Not recommended |
| `VICTORY_UAV_FOLD=1`, `VICTORY_QUIET_WAITS=1` | fewer barriers of one call; a wait is left out after nothing that writes | within the spread |
| `VICTORY_SHADER_OPT` bits 1024 (LICM) and 2048 (barriers) | optimizer passes of the shader translator | inconclusive: a new bit is a new cache key, and in eight minutes the translator is still filling it |
| `VICTORY_RANGE_MEMO=1`, `VICTORY_MERGE_STRIPES=1`, `VICTORY_ADDRESS_UAV_BARRIERS=1` | copies keep a memo of ranges taken whole; merging in 64 stripes; our passes' barriers name their buffers | the memo stopped the title (below); the other two within the spread |
| `VICTORY_FOLDED_MASK_JOINS=1` with `VICTORY_WAVE_FOLDED_SKIP=lightAtlas` | folded programs read the joins of lane masks; the light atlas stays out of the folded form | within the spread; without the second switch the card hangs (#3871), with it, it does not |
| `VICTORY_DSTORAGE_PRIORITY=below` | the DirectStorage workers run below normal | 4 % more in one run: to be repeated |
| `VICTORY_RENDER_SCALE=0.5` | the frame is rendered at half resolution | 8 % more, for a visibly softer picture |

Switches of the earlier profile that were measured the same way and stayed
within the spread: `VICTORY_COMMITTED_QUERY=0`, `VICTORY_REFRESH_FRONT=1`,
`VICTORY_ASK_TRIM=1`, `VICTORY_GUARD_HOT=1`, `VICTORY_SKIP_PIPELINES` (the
defragmentation and the heat haze), `VKD3D_CONFIG=no_upload_hvv`,
`VICTORY_TEXTURE_NO_WAIT=1`, `VICTORY_WIDE_MERGE=1`,
`VICTORY_CARD_ROOM_FOR_TARGETS_MB=768`, `VICTORY_THIN=1`,
`VICTORY_TITLE_PRIORITIES=0`, `VICTORY_CARD_AWAKE=1`, `VICTORY_LAND_SKIP=1`,
`VICTORY_TEXTURE_STAGE_MS=24`. `VICTORY_PORT_CONSTANTS=0` was 23 % slower.

**Stopped runs.** Ten switches made the title stop presenting frames:
`VICTORY_FILL_TITLE=1`, `VICTORY_ASK_ALONE_FAST=1`, `VICTORY_ASK_SKIP=1`,
`VICTORY_RANGE_MEMO=1`, `VICTORY_HEAP_SYNC_FIRST=1`, `VICTORY_LEVELS_ON_DEMAND=1`,
`VICTORY_PORT_GUARD=1`, `VICTORY_TEXTURE_MAX_DIM=1024` with `_AUX=512`,
`VICTORY_SUBMIT_FRAMES=2`, and the paired wave form for one compute program;
`VICTORY_DSTORAGE_WORKERS=6` crashed. One run without any switch stopped the
same way. The stops look alike: nothing more is logged, and one thread of the
title is busy waiting for a value. The cause found in the code is a lost
shader write: when the title's page cannot be read at the moment a landing is
merged (`card_merge_relay`), the bytes are written into the copy before that is
noticed, so no later comparison sees them again. Any switch that moves the
moments of landings makes it likelier. Leave these switches off until that is
fixed.

## What may break first

- **D3D12 features through vkd3d-proton**: mesh shaders, pipeline libraries,
  ray tracing (off by default here). Look in the log for pipelines that could not be made.
- **Our own small HLSL passes**, compiled at run time with `D3DCompile`. Proton
  ships its own `d3dcompiler_47`, which may refuse one of them.
- **Speed of noticing the title's writes**: Windows' write watch is done by Wine
  with page protection and signals, which can cost more than on Windows.
- **A missing function**: `--unimplemented trap` (the default) stops at an
  unimplemented console import and names it. A missing Wine export shows in
  Proton's log.

Logs to keep when something fails: the terminal output, `PROTON_LOG=1`'s file, and
with the diagnostics build a run with `VICTORY_LOG=info`.


---

<div align="center">

*wine-city · measured, not promised*

</div>
