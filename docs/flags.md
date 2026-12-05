<div align="center">

# Flags

### Every switch in the profile, its default, and what it bought

*Open numbers. Open lab notebook. No hype.*

<br>

[**Switches**](#-profile-switches) &ensp;·&ensp;
[**Other environment**](#-other-environment) &ensp;·&ensp;
[**Open A/B**](#-open-ab)

</div>

<br>

The profile is `scripts/wine-city-proton.sh`. The table below covers its main switches, with the
measurement that chose each; an explicit `VICTORY_*` in the environment wins. The code reads about
480 more (diagnostics, one-off experiments, forks' switches), each documented where it is read; a
census of 4 December found 24 with no reader in this tree (see `known-issues.md`).

---

## ▍ Profile switches

### ◆ Defaults and what each does

| Flag | Default | What it does |
|:--|:--|:--|
| `VICTORY_CONSOLE` | `series-s` | Console profile the title is told it runs on; Series S is the cheapest |
| `VICTORY_OUTPUT` | `1280x720` | Output mode; must be one the engine lists (960x540 is not, and crashes) |
| `VICTORY_RENDER_SCALE` | `0.75` | Internal resolution as a fraction of the output: 1280x720 becomes 960x540 |
| `VICTORY_DISPLAY_MODE` | `1920x1080` | Resolution the title is told, so it builds targets for it |
| `VICTORY_CARD_BUDGET_MB` | `3379` | Planned card memory, 55 % of 6 GB; refusals go to zero at this size |
| `VICTORY_TEXTURE_BUDGET_MB` | `2400` | Cap on resident textures: 2400 MB leaves room for buffers, targets and windows |
| `VICTORY_CARD_ROOM_FOR_TARGETS_MB` | `1024` | Card memory kept for render targets and depth |
| `VICTORY_PORT_CONSTANTS` | `1` | Title's constant heap read in place instead of copied every frame |
| `VICTORY_INPLACE_CONSTANTS` | `1` | Constant heap read without a copy; preparing 119–135 → 50–97 ms |
| `VICTORY_TABLE_SAME` | `1` | Reuse descriptor-table contents that did not change (91 % skipped) |
| `VICTORY_SHARED_TABLES` | `1` | Share finished tables between lists of one frame |
| `VICTORY_TABLE_BATCH` | `1` | Batch descriptor copies instead of one call per slot |
| `VICTORY_DYNAMIC_SLAB` | `1` | Slab allocator for dynamic descriptor slots |
| `VICTORY_JOIN_BARRIERS` | `1` | Join adjacent `ResourceBarrier` calls; 2,289 → 2,039 calls |
| `VICTORY_ADDRESS_UAV_BARRIERS` | off | Our compare and card-step passes wait on the buffers they name, not every buffer |
| `VICTORY_TEXTURE_GUARD` | `1` | Write guard on textures; hashing 139 → 25 MB a frame |
| `VICTORY_WAVE_FOLDED` | `1` | Folded wave64 for shadows, hair and water (forced by name) |
| `VICTORY_WAVE_PAIRS` | `1` | Paired wave64 form; the water programs need it on a 32-lane host |
| `VICTORY_MESH_LAUNCH` | `1` | Mesh draws through an amplification stage; the 2x path |
| `VICTORY_MESH_BATCH` | off | Merge a run of mesh records of one pipeline into one launch (branch `mesh-batch-safe`) |
| `VICTORY_PIPELINE_WAIT_MS` | `1500` | How long a draw waits for its pipeline before it is dropped; the code default without the profile is `500` |
| `VICTORY_PREP_THREADS` | `4` | Preparation workers; 392/393: prep 54.8 → 46.8 ms, 9.55 → 10.20 fps |
| `VICTORY_WATCH_ARENA` | off | Sub-allocate write-watched title reservations from a few large arenas; 496: `ask_once` 12.5 → 8.0 ms, calls 842 → 690 |
| `VICTORY_WATCH_CHUNK_MB` | `8` (`0` with the arena) | Ask the kernel in pieces; `0` is the stable setting with the arena, `8` is the Wine default |
| `VICTORY_WATCH_ARENA_MAX` | `64` | Largest reservation the arena takes, MiB; 2 GiB ended in the GPU spin |
| `VICTORY_WATCH_CENSUS` | off | Per-second census of the title's allocations and one submission's asking |
| `VICTORY_INDIRECT_WINDOW` | `1` | The indirect-argument window; `0` is the cheap discriminator for the 441/442 hang class |
| `VICTORY_AMBIENT` | `1.5` | The ambient stand-in's estimate (there are no rays); `0` shows stale memory |
| `VICTORY_AMBIENT_AIR` | `3` | Air-scattering multiplier of the stand-in |
| `VICTORY_AMBIENT_SHADE` | `0.5,0.6` | Shade terms of the stand-in |
| `VICTORY_AMBIENT_MOST` | `6` | How many of the stand-in's volumes are summed |
| `VICTORY_PIPELINE_BOOK` | `1` | Keep the title's pipelines on disk and make them ahead of a run |
| `VICTORY_WIDE_THREADS` | `6` | Threads of the wide (folded/paired) shader work |
| `VICTORY_LAND_THREADS` | `8` | Threads merging shader-byte returns |
| `VICTORY_TEXTURE_BACK` | `256x256f41,256x256f16` | Which textures are read back; two ocean views have readers |
| `VICTORY_TABLE_CBV_SRV` | off | Table CBVs bound as root SRVs instead of descriptor copies |
| `VICTORY_CODE_TABLE_SRV` | off | Shader constant tables from a root SRV, not a per-thread array (VRAM) |
| `VICTORY_SINGLE_BACKEDGE` | off | Workaround for the host compiler's two-back-edge crash |
| `VICTORY_VIEW_FX` | off | Descriptor view tables: FxHash, split lock (upstream #666) |
| `VICTORY_TEXTURE_TURN` | off | Texture turn-hash rollback to 64 frames (foxhound #83) |
| `VICTORY_PORT_GUARD` | off | Write guards shared instead of exclusive; in-run A/B −6.5 % of the frame |
| `VICTORY_POKE` | `b99f876b74d4a77f@71b6330:1` | Keeps the title's own 30 s watchdog from firing at a slow world entry |
| `VICTORY_TITLE_WATCHDOG` | unset | `off`: the title's 30 s watchdog is told to quit, so a long cold start is waited out |
| `VICTORY_AB` | unset | `<seconds>,<flag>,<flag>…`: cycles flag combinations inside one run |
| `VICTORY_GPU_STAMPS` | off | Per-submission card stamps; `VICTORY_CARD_SPANS` adds the gaps |
| `VICTORY_MEMORY_CARD_MB` | `4096` | At most this much title memory by address on the card; 30 GB RAM + 6 GB card is untested A/B |
| `VICTORY_SHARED_PRESSURE` | off | Pressure from DXGI's non-local budget, not free RAM (port `port-cpu`) |
| `VICTORY_RAW_KEYS` | `1` | Raw keyboard input instead of 240 `GetAsyncKeyState` calls every 8 ms; `0` restores |
| `VICTORY_GUARD_LATER` | off | Written blocks are made read-only by a thread beside the askings (port `port-guard`) |

### ◆ CPU offloading (off by default)

These move work off the submitting thread. They are documented in
`docs/lab/cpu-2026-12-05.md`; the three below are the stable set.

| Flag | Default | What it does |
|:--|:--|:--|
| `VICTORY_SEND_THREAD` | unset | A submission sent ahead ends its lists and signal on `victory-send` |
| `VICTORY_FLUSH_BESIDE` | unset | The last host-copy refreshes run beside the lists' preludes |
| `VICTORY_RESULT_RING` | unset | The compare result area is a ring, slices given back as plans land |
| `VICTORY_COPIED_SHARED` | unset | Clean checks take a host copy's page-stamp lock shared |
| `VICTORY_CLEAN_LOCKFREE` | unset | Clean checks read the page-stamp atomic mirror with no lock (with `COPIED_SHARED`) |
| `VICTORY_PENDING_SHARED` | unset | Read-only looks at a copy's pending ranges take its lock shared |

The three copy-lock switches are in this tree but measured neutral-to-worse on
the 5700G; the reference machine measured them slightly positive. They are off
in the profile and should be tried one at a time.

### ◆ Other environment

Other environment: `WINE_CITY_GAME_DIR`, `WINE_CITY_PREFIX`, `WINE_CITY_PROTON`, `WINE_CITY_EXE`,
`WINE_CITY_HOME`, `WINE_CITY_CACHE_DIR`, `WINE_CITY_DATA_DIR`, `WINE_CITY_VKD3D_CACHE` — see the header
of `scripts/wine-city-proton.sh`.

`VICTORY_GAME_EXE` (launchers only) names the executable inside the dump; the default is
`title.exe`. It is not read by the layer itself.

---

## ▍ Open A/B

> [!NOTE]
> `VICTORY_MEMORY_CARD_MB` and `VICTORY_LAND_THREADS=3` are **open A/B** items; the register in
> [lab/levers.md](lab/levers.md) says what was already tried and with what result.

---

<div align="center">

*wine-city · measured, not promised*

</div>
