#!/usr/bin/env bash
# The wine-city run profile: the title under Proton (GE-Proton, vkd3d-proton).
#
# The profile follows upstream scripts/play-proton.sh (pareto-residency); the
# environment is wine-city's: one Wine prefix with native d3d12/dxgi/
# d3dcompiler_47, GE-Proton 11-14, Z: paths. Every default below carries the
# measurement that chose it — that is the point of this file.
#
#   scripts/wine-city-proton.sh [run|warm|shaders ...]
#
# run (the default) starts the game; warm, shaders and the rest are passed to
# victory.exe itself. Any VICTORY variable already set wins over the defaults.
# Machine-specific paths come from WINE_CITY_* variables:
#   WINE_CITY_GAME_DIR   your own dump of the title (holds Game/<your executable>;
#                        set VICTORY_GAME_EXE if it is not title.exe)
#   WINE_CITY_PREFIX     the Wine prefix (default ~/.local/share/victory/prefix)
#   WINE_CITY_PROTON     the proton executable (default: GE-Proton11-14, the
#                        wineserver view-tree build when it is installed)
#   WINE_CITY_EXE        victory.exe (default target/x86_64-pc-windows-msvc/release/
#                        victory.exe in the repository root)
#   WINE_CITY_HOME       state kept outside the checkout (default ~/.local/share/victory)
#   WINE_CITY_CACHE_DIR, WINE_CITY_DATA_DIR, WINE_CITY_VKD3D_CACHE — the caches,
#                        as Windows paths inside the prefix
set -u

ROOT="${WINE_CITY_ROOT:-$(cd "$(dirname "$0")/.." && pwd)}"
: "${WINE_CITY_ROOT:=$ROOT}"
export WINE_CITY_ROOT

# Your own dump of the title. VICTORY_GAME_ROOT is the old name of the same switch.
GAME_ROOT="${VICTORY_GAME_ROOT:-${WINE_CITY_GAME_DIR:-}}"
GAME_EXE="${VICTORY_GAME_EXE:-title.exe}"

VICTORY_HOME="${WINE_CITY_HOME:-$HOME/.local/share/victory}"
PREFIX="${WINE_CITY_PREFIX:-$VICTORY_HOME/prefix}"
# WINE_CITY_EXE (or VICTORY_EXE): another victory.exe — for example the
# diagnostics build: cargo xwin build --profile diag --features diagnostics,
# which ends in target/x86_64-pc-windows-msvc/diag/victory.exe.
EXE="${WINE_CITY_EXE:-${VICTORY_EXE:-$ROOT/target/x86_64-pc-windows-msvc/release/victory.exe}}"

# A wineserver with a view tree (patch from TaynanGT/Vice-Tay): removes the walk
# of the view list on every map/unmap. VICTORY_VIEWTREE=0 returns to stock GE-Proton.
if [ -n "${WINE_CITY_PROTON:-}" ]; then
  PROTON="$WINE_CITY_PROTON"
elif [ "${VICTORY_VIEWTREE:-1}" = "1" ] && [ -x "$HOME/.steam/steam/compatibilitytools.d/GE-Proton11-14-viewtree/proton" ]; then
  PROTON="$HOME/.steam/steam/compatibilitytools.d/GE-Proton11-14-viewtree/proton"
else
  PROTON="$HOME/.steam/steam/compatibilitytools.d/GE-Proton11-14-x86_64/proton"
fi

export STEAM_COMPAT_DATA_PATH="$PREFIX"
export STEAM_COMPAT_CLIENT_INSTALL_PATH="$HOME/.steam/steam"
export PROTON_USE_XALIA=0
export WINEDEBUG="${WINEDEBUG:--all}"
# d3d12, d3d12core and dxgi are Proton's own (vkd3d-proton, DXVK) in the prefix's system32.
# d3dcompiler_47: Microsoft's when the prefix has it (winetricks d3dcompiler_47), otherwise
# Wine's, which `D3DCompile` here is written for (vkd3d-shader's compiler embeds no
# [RootSignature]; see crates/victory-gpu/src/rootsig.rs). A fresh Proton prefix holds only
# Wine's copy in system32: with `=n` alone victory.exe does not even load there (its import of
# d3dcompiler_47.dll fails and the process ends with code 53).
export WINEDLLOVERRIDES="d3d12=n;d3d12core=n;dxgi=n;d3dcompiler_47=n,b"
export VKD3D_FEATURE_LEVEL="${VKD3D_FEATURE_LEVEL:-12_2}"
export __GL_SHADER_DISK_CACHE_SIZE=12884901888
export __GL_SHADER_DISK_CACHE_SKIP_CLEANUP=1
export VKD3D_SHADER_CACHE_PATH="${VKD3D_SHADER_CACHE_PATH:-${WINE_CITY_VKD3D_CACHE:-C:\users\steamuser\AppData\Local\vkd3d}}"

# --- quality profile: no RT, full shadow atlas, 1280x720 at 0.75, no LOD ------
# --- the pareto-residency profile (as in upstream play-proton.sh) ------------
# Console profile the title is told it runs on: Series S plans for less memory.
export VICTORY_CONSOLE=series-s
# Multiple on the sky's light indoors too (with VICTORY_AMBIENT); 0 is the title's own.
export VICTORY_AMBIENT_AIR="${VICTORY_AMBIENT_AIR:-3}"
# Texture refreshes go on without waiting for title memory to hold still.
export VICTORY_TEXTURE_NO_WAIT="${VICTORY_TEXTURE_NO_WAIT:-0}"
# Frames in flight on the relay: 2 keeps the GPU covered by the previous frame.
export VICTORY_RELAY="${VICTORY_RELAY:-2}"
# Landing copies run wide across ranges (shadow.rs wide_back).
export VICTORY_WIDE_BACK="${VICTORY_WIDE_BACK:-1}"
# The GPU's rehash ranges are joined into one pass instead of many.
export VICTORY_CARD_REHASH_RUNS="${VICTORY_CARD_REHASH_RUNS:-1}"
# A copy next to a step in the same list becomes one step with it.
export VICTORY_JOIN_COPIES="${VICTORY_JOIN_COPIES:-1}"
# The readback buffer pool: without it 157 resource creations per frame
# (~7.4 ms on a preparing thread), reused=0 in the log.
export VICTORY_READBACK_POOL="${VICTORY_READBACK_POOL:-1}"
# Cap of the readback buffer pool in MB (the pool itself is above).
export VICTORY_READBACK_POOL_MB="${VICTORY_READBACK_POOL_MB:-256}"
# Indirect arguments in the title's buffer are clamped a window at a time.
export VICTORY_INDIRECT_WINDOW="${VICTORY_INDIRECT_WINDOW:-1}"
# The relay's copies go on the GPU's copy queue, not the recording queue.
export VICTORY_RELAY_COPY="${VICTORY_RELAY_COPY:-1}"
# Landing of shader records: by default threads = CPU/4 (4 of 16 here).
# 17 MB in 33 ms is merge logic, not bandwidth; more threads are cheaper.
export VICTORY_LAND_THREADS="${VICTORY_LAND_THREADS:-8}"
# Preparation threads: the code defaults to one; the 392/393 A/B measured four
# (prep 54.8 -> 46.8 ms, 9.55 -> 10.20 fps). The packaged profile had left this
# unset, so the runs since prepared on one thread.
export VICTORY_PREP_THREADS="${VICTORY_PREP_THREADS:-4}"
# GetWriteWatch in batches on 6 threads instead of one: 6.9 -> ~2 ms.
export VICTORY_ASK_SPREAD="${VICTORY_ASK_SPREAD:-1}"
# Helpers do not sleep between preparation passes. 1 us is foxhound's advice;
# 2000 on loaded cores made it worse (28 -> 119 us per pass).
export VICTORY_PASSES_HOT="${VICTORY_PASSES_HOT:-1}"
# Descriptor heap records are read in place (2.6-3.1 ms instead of 7.4+5.3).
export VICTORY_SYNC_IN_PLACE="${VICTORY_SYNC_IN_PLACE:-1}"
# Merging ResourceBarrier calls: the donor had 2490 -> fewer; 2.4 ms of a frame.
export VICTORY_JOIN_BARRIERS="${VICTORY_JOIN_BARRIERS:-1}"
# Empty refreshes are not queued and are merged: 25.8 -> 8.3 ms in the
# preparation breakdown (4980 not queued, 35516 merged).
export VICTORY_REFRESH_SKIP_EMPTY="${VICTORY_REFRESH_SKIP_EMPTY:-1}"
# Stale descriptor table records are told apart by content (91 % skipped) and
# ready tables are shared between the frame's lists. Measured by draw ranges:
# 3000-4000 188 -> 107 ms, 4000-6000 223 -> 132 ms.
export VICTORY_TABLE_SAME="${VICTORY_TABLE_SAME:-1}"
# Ready descriptor tables are shared between the frame's lists.
export VICTORY_SHARED_TABLES="${VICTORY_SHARED_TABLES:-1}"
# A list parks its tables for the next list of the same frame to reuse.
export VICTORY_PARK_TABLES="${VICTORY_PARK_TABLES:-1}"
# Batching of copies/burials and the allocator's slab. A bug was found and
# fixed: slab_handed lost the tail of a wave (its slots never returned to the
# ring). The byte check of descriptors (VICTORY_TABLE_VERIFY=1): 100,005
# copies, 0 mismatches; "on the GPU" went back from 40-65 ms to 8-11.
# In-run A/B: -3.9 and -6.5 ms.
export VICTORY_TABLE_BATCH="${VICTORY_TABLE_BATCH:-1}"
# The allocator's two-ended slab for dynamic descriptor slots.
export VICTORY_DYNAMIC_SLAB="${VICTORY_DYNAMIC_SLAB:-1}"
# Heap sync hands out pages and records in small pieces per thread.
export VICTORY_SYNC_FINE="${VICTORY_SYNC_FINE:-1}"
# View slots are checked against placed spans before the slow path.
export VICTORY_SPANS_QUICK="${VICTORY_SPANS_QUICK:-1}"
# p95/p99/1 % low every 10 s: without it a 5 ms gain cannot be told from noise.
export VICTORY_PACING="${VICTORY_PACING:-10}"
# Refresh in 4 KiB pieces instead of 64: of 130 MB of covered ranges, 71 are
# copied. 2 — range ends only (assumes nothing about zeros); 1 — also the first
# takes of a page (risk: a write that neither watch nor wrote sees).
export VICTORY_REFRESH_PARTS="${VICTORY_REFRESH_PARTS:-2}"
# Wide preparation threads: by default a quarter of the CPU (4 here); the donor
# measured 6 better than 4 in cutscenes (frames >=40 ms: 13 s against 28).
export VICTORY_WIDE_THREADS="${VICTORY_WIDE_THREADS:-6}"
# 2: constant buffers and other GPU steps are staged after a wait for them.
export VICTORY_CARD_STEPS="${VICTORY_CARD_STEPS:-2}"
# 2: a compute dispatch does not end the indirect batch before it.
export VICTORY_INDIRECT_BATCH="${VICTORY_INDIRECT_BATCH:-2}"
# Threads that map title pages side by side; auto sizes them to the work.
export VICTORY_MAP_THREADS="${VICTORY_MAP_THREADS:-auto}"
# A descriptor slot is shown only after its texture's upload has finished.
export VICTORY_SHOW_AFTER="${VICTORY_SHOW_AFTER:-1}"
# Strength of the ambient estimate that replaces ray-traced indirect light.
export VICTORY_AMBIENT="${VICTORY_AMBIENT:-1.5}"
# Crease strength and radius in metres of that estimate.
export VICTORY_AMBIENT_SHADE="${VICTORY_AMBIENT_SHADE:-0.5,0.6}"
# How many screen probes the ambient estimate reads at most.
export VICTORY_AMBIENT_MOST="${VICTORY_AMBIENT_MOST:-6}"

# --- engine patches (ported from VIctory-Hydra; bytes checked against our 1.0.2.1) ---
# Fewer draws at the engine level itself, not culling in our runtime.
export VICTORY_SMALL_CULL="${VICTORY_SMALL_CULL:-0}"        # small-geometry cull threshold (stock 1.0)
export VICTORY_LOD_SCALE="${VICTORY_LOD_SCALE:-0}"         # LOD distance (stock 0.50 on Series S)
# LOD bias for vehicles (-2..4; stock 0, the profile uses 0.5).
export VICTORY_VEHICLE_LOD_BIAS="${VICTORY_VEHICLE_LOD_BIAS:-0.5}"
export VICTORY_LOW_SHADOWS="${VICTORY_LOW_SHADOWS:-0}"        # shadow atlas 4096 -> 1280
export VICTORY_LOW_VOLUMETRIC="${VICTORY_LOW_VOLUMETRIC:-0}"  # volumetrics 256 -> 128
# Asynchronous submission: our thread builds and submits the lists, not the
# game's (fxceless's measurement: 202 of 292 ms of a frame the render thread
# sat in queue::execute). Off here: it needs JOIN_PARTS, and the pair measured
# worse under Proton (copies +30 ms, stalls to 1.2 s; docs/performance.md).
export VICTORY_ASYNC_SUBMIT="${VICTORY_ASYNC_SUBMIT:-0}"
# Parts of the frame's lists joined into one host submission (needs ASYNC_SUBMIT).
export VICTORY_JOIN_PARTS="${VICTORY_JOIN_PARTS:-0}"
# Upper bound of the lists that switch may join.
export VICTORY_JOIN_LISTS="${VICTORY_JOIN_LISTS:-96}"
# One more Present in the queue: the Present wait 33 -> 0 ms (rtx3060).
export VICTORY_SUBMIT_FRAMES="${VICTORY_SUBMIT_FRAMES:-1}"
# The write guard: without it unchanged textures in system memory are hashed
# whole on every check (measured 29.11: textures 45 ms / 190 MB against 5 ms /
# 24 MB with the guard). VICTORY_TEXTURE_GUARD=0 brings that back.
export VICTORY_TEXTURE_GUARD="${VICTORY_TEXTURE_GUARD:-1}"
# Constants are NOT read in place: with =1 the GPU read the header memory over
# the bus and "on the GPU" showed 112 ms at 40 W. With =0 — 33-52 ms.
# Measured 29.11: a frame went 162 -> 114 ms from this and the two neighbours
# alone. Keep-clocks loop: Neo measured 39.4 fps without it against 34.5 with
# it, p95 31 ms against 44. =1 brings the loop back.
export VICTORY_CARD_AWAKE="${VICTORY_CARD_AWAKE:-0}"
# Constants: port #1 (heap regions in place) plus the on-GPU steps read the
# source from header memory. On rtx3060 this took preparation 56 -> 26-31 ms.
export VICTORY_PORT_CONSTANTS="${VICTORY_PORT_CONSTANTS:-1}"
# The order the indirect arguments read in place are clamped in: after every
# shader write before them (1, the old default) hung the GPU at ~325 s on the
# first draw of a new character mesh pipeline, twice in a row (waves 441/442:
# 100% GPU, 0% memory, 34 W, no Xid). Clamped in batches and windows (0) the
# same scene runs 480 s (waves 444/445: 10.8 fps / 92.4 ms, heavy 10.3 / 97,
# the picture whole).
export VICTORY_PORT_CONSTANTS_ORDER="${VICTORY_PORT_CONSTANTS_ORDER:-0}"
# Constant buffers are read from title memory in place, not copied first.
export VICTORY_INPLACE_CONSTANTS="${VICTORY_INPLACE_CONSTANTS:-1}"
# Renderer port 5: constant buffers read by the GPU as root CBVs.
export VICTORY_PORT_CBV="${VICTORY_PORT_CBV:-0}"
# Mesh launch and the read-only skip: off in the code by default.
export VICTORY_MESH_LAUNCH="${VICTORY_MESH_LAUNCH:-1}"
# Title memory the GPU only reads is not guarded for writes.
export VICTORY_GPU_RO_SKIP="${VICTORY_GPU_RO_SKIP:-1}"
# Keep-clocks loop: Neo measured 39.4 fps without it against 34.5 with it.
export VICTORY_UPLOAD_AHEAD="${VICTORY_UPLOAD_AHEAD:-1}"

# Smallest card buffer kept for title memory (after fxceless c36971b2).
export VICTORY_CARD_BUFFERS_MIN_KB="${VICTORY_CARD_BUFFERS_MIN_KB:-64}"
# Committed size of title memory comes from VirtualQuery, not a guess.
export VICTORY_COMMITTED_QUERY="${VICTORY_COMMITTED_QUERY:-1}"
# Hair-strand programs run; 0 leaves them out.
export VICTORY_HAIR="${VICTORY_HAIR:-1}"
# The title's own hang timer ends the process after 30 s without a frame at
# world entry. The flag at title+0x71b6330 is written twice a second; it is
# only for the title build b99f876b74d4a77f. Port of upstream #80/#161.
export VICTORY_POKE="${VICTORY_POKE-b99f876b74d4a77f@71b6330:1}"
# Microseconds a guard waits for its block before taking it.
export VICTORY_GUARD_REST="${VICTORY_GUARD_REST:-50000}"
# Which upscaler the resolution picker returns (6: the title's own).
export VICTORY_UPSCALER="${VICTORY_UPSCALER:-6}"

# --- our settings for 6 GB cards (measured on a 1660 6 GB) -------------------
# Their plateau on a 1660 6 GB: BUFFERS=640 + WINDOWS=256 + drop 3 lands at
# exactly 56-57 ms, against 59-64 and growing at BUFFERS=1024/drop 2.
# Card budget: DXGI under Wine reports 4157 MB under load; Vulkan gives 5193 of
# 6144. Without an explicit value the layer takes DXGI minus 1 GB = 3133 and
# refuses buffer copies. 4864 is Vulkan minus a reserve for the desktop.
# 3379 = 55 % of the card (the upstream rule for NVIDIA <=10 GB, PR #179).
# Measured 30.11, wave70 -> wave71: at 5081 (83 %) the port saw "the card has
# no room" 394 times per run (VRAM held 5700 of 6144 MiB; the rest is
# pipeline scratch, targets, driver, desktop) and textures never became
# resident: black patches, underuse. At 3379: 6.00 -> 7.60 fps and GPU time
# 91 -> 74 ms; "no room" 0; frames under 3,900 draws went 46.5 -> 22.8 ms and
# 7.8 -> 10.2 fps (an early draw filter, not the static window); the picture
# lost its black patches (wave71 shots).
export VICTORY_CARD_BUDGET_MB="${VICTORY_CARD_BUDGET_MB:-3379}"
# Dropped resources are buried aside instead of freed inside the frame.
export VICTORY_BURY_ASIDE="${VICTORY_BURY_ASIDE:-1}"
# ROOM_REAL: "no room" announced 256 MB before the budget. At 4864 it fired at
# 4608, before the system (5081), textures waited and the price of a draw grew.
# Measured in wave 3: "the card has no room for new ones" every frame.
export VICTORY_ROOM_REAL="${VICTORY_ROOM_REAL:-0}"
# The texture pool: didgori on 6 GB got -700 MB of card memory and -1 GB shared.
export VICTORY_TEXTURE_POOL="${VICTORY_TEXTURE_POOL:-0}"
# Landing fetch batching: 19 fetches a frame -> about 6-7 at 3. The collection
# window is 2 ms. Fetch batching was tried (3): no batch forms, 1.0 landing per
# fetch and a worse frame (184 against 163). The previous behaviour.
export VICTORY_FETCH_BATCH="${VICTORY_FETCH_BATCH:-1}"
# (The landing fetch batch's collection window, VICTORY_FETCH_BATCH_MS, is
# dead while FETCH_BATCH=1: its branches run only above 1.)
# Card memory kept for buffers (640: the 1660 6 GB plateau).
export VICTORY_CARD_BUFFERS_MB="${VICTORY_CARD_BUFFERS_MB:-640}"
# Card memory kept for title windows.
export VICTORY_CARD_WINDOWS_MB="${VICTORY_CARD_WINDOWS_MB:-256}"

# Size: their table says ~37 ms of GPU time + 50 ms per megapixel; 1280x720 at
# half scale gives ~853x480 internal (their plateau 56-57 ms), against ~141 ms
# at 1920x1080. On Series S, VICTORY_OUTPUT may only be one of the engine's
# modes (1280x720 is in the list).
# The title builds its targets for this mode; without it the mode is 3840x2160
# (the layer's default).
export VICTORY_DISPLAY_MODE="${VICTORY_DISPLAY_MODE:-1920x1080}"
# 960x540 is NOT in the engine's mode list (1920x1080, 2560x1440, 1280x720,
# 1664x936, 3840x2160) — OUTPUT with it falls at 0x80000003 on +0x2219650.
# The internal size goes down through RENDER_SCALE, not through the mode.
export VICTORY_OUTPUT="${VICTORY_OUTPUT:-1280x720}"
# Internal render scale under the output mode (0.75 of 1280x720).
export VICTORY_RENDER_SCALE="${VICTORY_RENDER_SCALE:-0.75}"

# Concurrent recording threads for thin lists: 0, the profile's choice.
export VICTORY_THIN="${VICTORY_THIN:-0}"
# Sparse: textures 30-66 ms instead of 6-12 (an UpdateTileMappings per level).
export VICTORY_LEVELS_ON_DEMAND="${VICTORY_LEVELS_ON_DEMAND:-0}"

# The pipeline book: without it `warm` does not know what to build ahead of time.
export VICTORY_PIPELINE_BOOK="${VICTORY_PIPELINE_BOOK:-1}"
# 120 draws a frame were dropped because the pipeline was still compiling (wait
# budget 500 ms). Waiting longer beats losing geometry.
export VICTORY_PIPELINE_WAIT_MS="${VICTORY_PIPELINE_WAIT_MS:-1500}"

# Autoscript: victory.exe presses Enter at the given seconds (SECONDS:KEY,...).
# This walks the boat mission's cutscenes and fail screen without anyone at the
# keyboard; scripts/dev/keys.sh sends real key presses for builds without it.
export VICTORY_KEYS="${VICTORY_KEYS:-30:Enter,38:Enter,46:Enter,54:Enter,62:Enter,70:Enter,78:Enter,86:Enter}"
# The dump as Wine sees it (drive Z: is the root of the file system).
if [ -n "$GAME_ROOT" ]; then
  export VICTORY_GAME_DIR="Z:$(echo "$GAME_ROOT/Game" | sed 's|/|\\|g')"
fi
# The cache paths can be moved (for example, another build gets its own caches).
export VICTORY_CACHE_DIR="${VICTORY_CACHE_DIR:-${WINE_CITY_CACHE_DIR:-C:\users\steamuser\AppData\Local\victory\cache-gtx}}"
# Where victory.exe keeps its data: the shader book and the caches.
export VICTORY_DATA_DIR="${VICTORY_DATA_DIR:-${WINE_CITY_DATA_DIR:-C:\users\steamuser\AppData\Local\victory\data}}"
# How much of a frame the texture pass by index gets. The default is 250 ms, so
# the pass can eat a whole frame. Foxhound capped it at 8 ms: 39.4 -> 47.0 fps
# (RTX 4090); the rest loads later. In a heavy scene the queue reaches 12,000
# ready textures; at 8 ms a frame it never drains. 32 is a compromise between
# the frame and the picture.
export VICTORY_TEXTURE_STAGE_MS="${VICTORY_TEXTURE_STAGE_MS:-32}"
# 8 uploads per pass instead of batches in the thousands: the queue drains in
# exactly 2-3 s, with no 648 ms frame. 0 — no limit.
# A limit of 8 does not drain the queue (11,000 due, the oldest 803 frames
# behind). 0 — no limit.
export VICTORY_TEXTURE_STAGE_COUNT="${VICTORY_TEXTURE_STAGE_COUNT:-0}"
# Texture readback: two ocean views have documented readers (height and offset
# for boat physics); 64x64f16 and 128x128f36 have no readers in the code. Two
# views instead of four: -2.85 ms a frame. If foam/spray/surf break, put 1 back.
export VICTORY_TEXTURE_BACK="${VICTORY_TEXTURE_BACK:-256x256f41,256x256f16}"
# Water and props: a pipeline whose translation once ended a thread is retried (the water pre-simulation, CS_PreSimWithDisturb, is one; without it the boat and the character walk under water).
export VICTORY_REFUSED_RETRY="${VICTORY_REFUSED_RETRY:-1}"
# The folded form for shadows, hair and water: plain translation calls these
# programs "successful" (wave=32) and never retries them, so they are forced by
# name. The price is twice the ALU on these programs; the GPU here is 25 ms.
export VICTORY_WAVE_FOLDED="${VICTORY_WAVE_FOLDED:-1}"
# Programs forced into the folded wave64 form, by name.
export VICTORY_WAVE_FOLDED_FORCE="${VICTORY_WAVE_FOLDED_FORCE:-CS_GenerateShadowMasks,CS_ShadowRenderTiled,CS_TransmissionVolumetrics}"
# The paired wave64 form (port of Vice-Tay/Hydra): the console's wave of 64
# lines runs as two host waves of 32, each thread drives both halves — the
# exact form. It cures the translator's refusals on 32-line cards (30.11, the
# native reproducer examples/dump with wave 32):
# CS_TransmissionVolumetrics_{Tiled,Tiled_LocalLights,Submerged} (water light)
# and CS_GenerateWaterPatchWritingJobs_WithLODStitching (jobs that write the
# water surface; hash 73ac67482f6b6a5d added to the 29 standard ones). The
# folded form rejects them (v_add_f64).
export VICTORY_WAVE_PAIRS="${VICTORY_WAVE_PAIRS:-1}"
# Program hashes the paired wave64 form is applied to.
export VICTORY_WAVE_PAIRS_ONLY="${VICTORY_WAVE_PAIRS_ONLY:-191ecaed66eea3b1,1d44a723bdebbf27,20b78ee12ecdb57d,240cb516c1af0bc3,31d703207b51549a,466ec41d3f9d24c0,56f3bf2d9388e5a7,65de113e23fa4fdd,804b342cb4b9d1e9,922e1d0ee1e19a85,ab5455fc6abb804f,abd7a22106898c66,b4b0427232707598,be6ce5d849d51127,ce79e9eba7ae0348,d7db57731ada919b,f133e35efed2a48a,fa0bd10a35bfef3c,5dc3b25986622949,6f225b641c5b0708,926c46bab3b86bd6,1aa247ed3653b616,ce2378e5e8711aad,b7953a05b189dfc1,71883e40620a567a,3c196d81eca7ff15,acf14a70f37fb012,f79824724d8e2daf,f0aa2b1e79275592,73ac67482f6b6a5d}"
# Reserve for render targets: the default is 3072 MB, 63 % of our 4864 plan. On
# the same card (2060 Mobile 6 GB), didgori with 1024 MB got card textures
# 1.3 -> 1.9 GB and stopped seeing black walls.
export VICTORY_CARD_ROOM_FOR_TARGETS_MB="${VICTORY_CARD_ROOM_FOR_TARGETS_MB:-1024}"
# Smaller title windows: shared 4.79 -> 4.08 GB, copies 3.1 -> 2.2 GB, and
# exactly 64 KiB stopped the crash in the open world (didgori, 2060 6 GB).
export VICTORY_WINDOW_KB="${VICTORY_WINDOW_KB:-64}"
# Title windows keep a tail beyond the requested range.
export VICTORY_WINDOW_TAILS="${VICTORY_WINDOW_TAILS:-1}"
# How long an idle window waits before it is given back.
export VICTORY_WINDOW_IDLE_MS="${VICTORY_WINDOW_IDLE_MS:-2000}"
# Spare bytes kept in the send buffer, so take() does not grow it.
export VICTORY_SEND_SPARE_MB="${VICTORY_SEND_SPARE_MB:-256}"
# The texture copy limit was 1200 MB from the days when the card budget was
# 3133. At 5059 it produced refusals and black textures. 2400 leaves room for
# buffers (640), targets (1024) and windows.
export VICTORY_TEXTURE_BUDGET_MB="${VICTORY_TEXTURE_BUDGET_MB:-2400}"
# World: BC textures no larger than 512, normals/masks 256; at 88 % of VRAM in
# use the cap halves again. UI/HUD/NPOT/non-BC are not touched.
# Largest BC world texture the host copies from (512).
export VICTORY_TEXTURE_MAX_DIM="${VICTORY_TEXTURE_MAX_DIM:-512}"
# The same cap for normals and masks (256).
export VICTORY_TEXTURE_MAX_DIM_AUX="${VICTORY_TEXTURE_MAX_DIM_AUX:-256}"
# At this share of VRAM the world texture cap halves again (88 %).
export VICTORY_TEXTURE_PRESSURE_CAP="${VICTORY_TEXTURE_PRESSURE_CAP:-88}"
# The "world started" threshold on render targets: 280 MB by default. At 540p
# it may never be reached and the cap does nothing (1 copy per run).
# 0 — the cap from the first frame.
export VICTORY_TEXTURE_WORLD_MB="${VICTORY_TEXTURE_WORLD_MB:-0}"
# Log filter; falls back to RUST_LOG.
export VICTORY_LOG="${VICTORY_LOG:-info}"

# Wine sets a thread's niceness only if it may raise priority: at -10 the
# title's threads are not queued behind our workers (105 ms against 120 in
# their measurement). Allowed here by RLIMIT_NICE.
renice -n -10 -p $$ >/dev/null 2>&1 || true

# A laboratory hook for the processor experiments: the game and every thread of it stay on
# these logical CPUs (VICTORY_CPUS=0-7 keeps an 8-core, 16-thread processor to its first
# hardware thread a core; `lscpu -e` tells which numbers share a core). Nothing is set unless
# the variable is.
[ -n "${VICTORY_CPUS:-}" ] && taskset -a -pc "$VICTORY_CPUS" $$ >/dev/null 2>&1 || true

# The first start on a new machine: Proton makes the prefix, with its d3d12, dxgi and the
# rest in the prefix's system32. `runinprefix` does not, so a missing prefix is made here
# once (three seconds here). Proton needs the folder to exist before it runs.
make_prefix() {
  [ -f "$PREFIX/tracked_files" ] && return 0
  echo "wine-city: no Proton prefix at $PREFIX; making it with $PROTON" >&2
  mkdir -p "$PREFIX" || return 1
  "$PROTON" run cmd /c exit
  [ -f "$PREFIX/tracked_files" ] || { echo "wine-city: Proton did not make a prefix at $PREFIX" >&2; return 1; }
}

MODE="${1:-run}"
if [ "$#" -gt 0 ]; then shift; fi
case "$MODE" in
  env)
    # Environment only: the dev tools in scripts/dev/ source this profile with
    # `env` to run `warm` and tests in the tuned setup, without a game.
    return 0 2>/dev/null || exit 0
    ;;
  run)
    [ -n "$GAME_ROOT" ] || { echo "Set WINE_CITY_GAME_DIR to your own dump folder (it holds Game/$GAME_EXE)." >&2; exit 2; }
    [ -f "$EXE" ] || { echo "No $EXE. Build it: cargo xwin build --release --locked -p victory --target x86_64-pc-windows-msvc" >&2; exit 2; }
    make_prefix || exit 2
    mkdir -p "$VICTORY_HOME/vkd3d-cwd"
    cd "$VICTORY_HOME/vkd3d-cwd" || exit 1
    exec "$PROTON" runinprefix \
      "Z:$(echo "$EXE" | sed 's|/|\\|g')" \
      run "Z:$(echo "$GAME_ROOT/Game/$GAME_EXE" | sed 's|/|\\|g')" \
      --console series-s --execute "$@"
    ;;
  *)
    # warm, shaders, ...: subcommands of victory.exe itself.
    [ -f "$EXE" ] || { echo "No $EXE. Build it: cargo xwin build --release --locked -p victory --target x86_64-pc-windows-msvc" >&2; exit 2; }
    make_prefix || exit 2
    mkdir -p "$VICTORY_HOME/vkd3d-cwd"
    cd "$VICTORY_HOME/vkd3d-cwd" || exit 1
    exec "$PROTON" runinprefix \
      "Z:$(echo "$EXE" | sed 's|/|\\|g')" \
      "$MODE" "$@"
    ;;
esac
