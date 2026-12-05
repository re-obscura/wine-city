<div align="center">

# Known issues

### The defects that remain — symptom, cause, and what would prove or fix each one

*Open numbers. Open lab notebook. No hype.*

<br>

[**Speed**](#-speed) &ensp;·&ensp;
[**Picture**](#-picture) &ensp;·&ensp;
[**Dead flags**](#-flags-that-do-nothing) &ensp;·&ensp;
[**Crashes**](#-crashes) &ensp;·&ensp;
[**Memory**](#-memory) &ensp;·&ensp;
[**Not a bug**](#-what-is-not-a-bug)

</div>

<br>

Each item names the symptom, what causes it, and what would prove or fix it. Everything here was
seen on the screen first and confirmed in the log or the code afterwards.

---

## ▍ Speed

- **10.8 fps / 92.4 ms in the reference scene on the RTX 2060** (wave 445, 3,367 draws; heavy
  10.3 / 97 at 3,458). The 24 fps target is a plan, not a measured result: 24 fps is 41.6 ms, and
  even preparation at zero leaves GPU 13.9 + back 12.5 + rest 18.3 = 44.7 ms. The lever is the
  **flat tax** (`ask_once`, copies, textures, heap sync, landing, record) plus the GPU loop
  marker, not another descriptor-table flag. Upstream reports about 20 fps for the same reference
  scene on a 7900 XTX, so the gap to a fast card is real.
- **A cold start is not a measurement.** 472c held 480 s without a hang, but its 8.95 / 112 are
  invalid (`making 232`); 473/473b were cold (2,626 translations, `making 458`) and stopped at
  263 s at 10 W. Read the last-five-minute line only after `making` is zero.
- **The 300-second wall at 1080/720.** A 480 s run of the base tree stops presenting: no frame for
  123 s after 340 s at 2,077 draws, and another at 5,443 draws after 316 s. There is no crash line
  and no new Xid, and it happens with every CPU offloading switch off and with the 8 GiB rescue
  build. The 300 s runs are stable; the hang class is still open. Until it is found, measure at
  300 s and read the heavy median, as in [lab/cpu-2026-12-05.md](lab/cpu-2026-12-05.md).
- **The GPU is "busy" while doing little.** 999 ms of every second, at `utilization.gpu` 97 %,
  `utilization.memory` 6 % and 47 W of 160. The time is latency inside passes, not throughput. Where
  it goes is in [performance.md](performance.md).
- **About 300 draws a frame are dropped in interiors.** The cause is likely dispatches of
  pipelines that were refused (`CS_Prop_BatchNoCull`, `CS_PreSimWithDisturb`);
  `VICTORY_SINGLE_BACKEDGE` is meant to remove them and is not yet proven in the game. Dropped draws
  also appear after loading, 190–300 a frame, while paired-form pipelines compile past their wait
  budget.
- **`VICTORY_SINGLE_BACKEDGE` has one run, and its snapshot is unchecked.** wave82 created both
  refused pipelines (`fdd56d97a806bcca` `CS_Prop_BatchNoCull`, `ef154ebc9e03d1b1`
  `CS_PreSimWithDisturb`) with no stack overflows, then the game died at world entry before a frame
  was drawn (see the crash table). Whether the picture is right with the flag is unknown.

---

## ▍ Picture

- **Environment reflections need ray tracing.** Glass and wet floors reflect the sun only, not the
  surroundings. Ray tracing is gated by `VICTORY_BVH_BUILDER`, off by default, and under vkd3d it is
  not ready: +40 ms a frame and holes in the dynamic structures. `VICTORY_SKIP_RT` does not exist in
  this tree. Setting `rt*=true` in the title's settings only makes it ask for shadows the layer then
  drops.
- **`VICTORY_AMBIENT=0` is not "off".** With no rays, the title's screen probes keep whatever their
  memory held and the picture shows it in blocks. The estimate (`1.5`, with `AMBIENT_AIR=3`,
  `AMBIENT_SHADE=0.5,0.6`, `AMBIENT_MOST=6`) is the only indirect light there is.
- **The boat and the character sink into the water.** There is no interaction: no wake, no ripples.
  Three candidates, in order: `CS_PreSimWithDisturb` (water pre-simulation) is refused, so wave
  heights are never written; `VICTORY_TEXTURE_BACK` is narrowed to two views, and the boat's physics
  reads height and offset through readers that the dropped formats would have served; the physics
  path itself has readers for the two ocean formats and not for the others. Check in that order, and
  A/B `VICTORY_TEXTURE_BACK=1` afterwards.
- **Geometry is under-loaded in places.** `CS_Prop_BatchNoCull` (prop batching) translates, but the
  host compiler overflows its stack on it and the pipeline is refused for good, so the batching never
  runs. `VICTORY_PORT_CONSTANTS=1` also takes out palms and trees in the boat cutscene for runs of
  frames; A/B it with `0` to confirm on your scene.
- **Black patches on clothes and props.** Meshlet texture slots (upstream #166/#178) and the texture
  budget. At 3 379 MB the large black patches are gone; small ones remain on a sweater.
- **Blocky shadows were a wave-width bug, not a resolution one.** 18 `CS_ShadowRenderTiled*` programs
  assume a 64-lane wave; a 32-lane host computed tile sums over half a tile. The folded form fixes it
  and is on by default. Raising the shadow atlas does nothing for this.
- **`CS_ShadowTileBalanceRTCost` does not translate.** It reads the first lane, which neither the
  folded nor the paired form covers. The candidate is `VICTORY_FIRSTLANE_OWN=1`.

---

## ▍ Flags that do nothing

> [!WARNING]
> These names appear in upstream and fork profiles and have no reader in this tree. Setting them
> changes nothing, which has already produced at least one false conclusion ("textures do not matter"
> was three identical runs of a dead switch).

- `VICTORY_TEXTURE_MIP_DROP` — the real name upstream is `VICTORY_TEXTURE_DROP_MIPS` (#153), which
  also has no reader here yet.
- `VICTORY_TEXTURE_BLOCK_MB` — the texture pool takes its block size from the code (64 MiB).
- `VICTORY_LEAVE_OUT` — a fork switch with no equivalent here.
- `VICTORY_WC_NO_BACK` is **not** dead: it is read in
  `crates/victory-gpu/src/shadow/wc.rs` (off by default) and measured in
  `levers.md` (back 17.1 → 9.6 ms, no net fps). An earlier version of this
  line said it had no reader; the flag census of 4 December corrected it.

---

## ▍ Crashes

| Setting | Result |
|---|---|
| `VICTORY_OUTPUT=1920x1080` | `0x80000003` at `+0x2219650`, about 30 s in |
| `VICTORY_OUTPUT=960x540` | the same crash: the engine's mode list is 1920x1080, 2560x1440, 1280x720, 1664x936, 3840x2160 |
| `directionalScreenSpaceShadowQuality=1` and/or `shadowLongShadows=true` | `0x80000003` at `+0x2473e88`, while pipelines are being made |
| `VICTORY_SHADER_LOOP_LIMIT=1024` (diagnostics build) | `0xc0000005`, write to 0, `+0x23cf683`, on entering the world |
| `VICTORY_SHADER_LOOP_LIMIT=65536` (diagnostics build) | the same crash at the same address: an honest compute loop is longer than 64 thousand iterations |
| Upstream release without `VICTORY_POKE` | the same `+0x23cf683` write to 0; the poke is upstream's watchdog fix for entering the world |
| Cold start on HEAD with `VICTORY_POKE` (the profile's value) | unchecked: wave82 spent 34 s compiling 1 300+ pipelines under a new cache key, with 3.6 GB of memory free and the game in swap, and the title's own watchdog then ended the process at `0xc0000005` `+0x23cf683`, a write to 0 |

> [!NOTE]
> The `+0x23cf683` family is the title reacting to data it never received — a dropped dispatch, not a
> memory error in the layer. A crash there after a refused pipeline is expected; a crash there with no
> refusals in the log is a bug worth reporting.

---

## ▍ Memory

- **Peak process RSS is 20.9 GB while the world loads**, with as little as 2.7 GB of RAM free. A run
  and a build at the same time will be killed.
- **An OOM kill takes the game and the shell with it** if the game was started from the shell's
  cgroup. Start runs as their own user service, and keep large build directories off tmpfs: a tmpfs
  is RAM.
- The card budget is a plan, not a limit: above 55 % of a 6 GB card the port starts refusing, and
  refusals show up as black textures rather than as an error.

---

## ▍ What is not a bug

- A first start translates shaders and stutters; the cache makes later starts smoother. A flag that
  changes the shader form adds itself to the cache key, so the first run with it pays again.
- `VICTORY_PIPELINE_WAIT_MS=1500` drops draws while pipelines compile. Waiting longer keeps the
  geometry and costs the frame; the trade is deliberate.
- Rooms are dark without ray tracing, on Windows and under Proton alike.

<br>

<div align="center">

*wine-city · measured, not promised*

</div>
