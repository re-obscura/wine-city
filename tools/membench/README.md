# tools/membench

A D3D12 compute benchmark without the game: what a small NVIDIA card really
costs to read, and where the title's descriptor machinery should live. It was
written to answer two questions the frame log only hints at — how much slower
a read through system memory is than a read from VRAM, and what creating and
copying descriptors costs — and it answers them with GPU timestamp queries,
one experiment at a time.

Everything runs through vkd3d-proton (the same layer the game uses), no window,
one thread unless a step says otherwise.

## What it measures

- **Memory placements of a 128 MB buffer** (`placement:<NAME>`), each with:
  CPU write / CPU read bandwidth; GPU stream read bandwidth; whether the GPU
  sees a CPU write without any flush; dependent (pointer-chase) read latency;
  record -> catalog dependent read; GPU -> CPU visibility with and without a
  copy. Placements: `UPLOAD` (staging), `WC` / `WB` (CUSTOM heaps in system
  memory), `VRAM` (DEFAULT), `L1` (CUSTOM VRAM through the BAR), `EXIST`
  (the game's own memory opened as a heap).
- **chase** — dependent-read latency per heap placement.
- **chain** — the "record -> catalog -> data" model a shader-sized descriptor
  walk costs (1, 2 and 3 dependent loads).
- **desc** — descriptor heaps and per-descriptor costs: creating SRVs/CBVs,
  `CopyDescriptorsSimple` within and across heaps, `CopyDescriptors(64)`, and
  how large a shader-visible heap may be.
- **bindless** — a texel reached by an index from a record buffer through
  `ResourceDescriptorHeap` against a statically bound texture.
- **gpuwrite** — when a GPU write becomes visible to the CPU, per placement.

With no argument all steps run; `membench.exe <step>` runs one
(`membench.exe placement:VRAM`, `membench.exe desc`, ...).

## Build

clang-cl and lld-link from a local LLVM, the Windows SDK/CRT from an xwin tree —
the same setup as `scripts/dev/build-env.sh` (variables `WINE_CITY_LLVM`,
`WINE_CITY_XWIN`; or use cargo-xwin for the game itself):

```sh
. scripts/dev/build-env.sh
clang-cl /O2 --target=x86_64-pc-windows-msvc \
  /imsvc"$X/crt/include" /imsvc"$X/sdk/include/ucrt" \
  /imsvc"$X/sdk/include/um" /imsvc"$X/sdk/include/shared" \
  -c membench.cpp -Fo membench.obj
lld-link -out:membench.exe membench.obj \
  -libpath:"$X/crt/lib/x86_64" -libpath:"$X/sdk/lib/um/x86_64" -libpath:"$X/sdk/lib/ucrt/x86_64" \
  d3d12.lib dxgi.lib
```

`shaders.h` embeds the compiled shaders; `shaders/` holds their HLSL sources
and the prebuilt `.cso` blobs (SM 6.6, built with `dxc -T cs_6_6`). Editing an
HLSL file means translating it and re-embedding the bytes in `shaders.h`.

## Run

Run it in the same Wine prefix as the game (native `d3d12`/`dxgi` overridden,
as `scripts/wine-city-proton.sh` sets them):

```sh
STEAM_COMPAT_DATA_PATH="${WINE_CITY_PREFIX:-$HOME/.local/share/victory/prefix}" \
STEAM_COMPAT_CLIENT_INSTALL_PATH="$HOME/.steam/steam" \
WINEDEBUG=-all WINEDLLOVERRIDES="d3d12=n;d3d12core=n;dxgi=n;d3dcompiler_47=n" \
  "$WINE_CITY_PROTON" runinprefix "Z:\\path\\to\\membench.exe" desc
```

Raw captures of the runs live in `results/` (kept verbatim; they come from a
build whose console strings were still in Russian).

## Results

One machine: Ryzen 7 5700G, RTX 2060 6 GB, Fedora, GE-Proton 11-14
(vkd3d-proton), 2026-11-30. A single machine — treat the numbers as that
card's, not as an NVIDIA constant.

| Measurement | VRAM (DEFAULT) | System memory (UPLOAD/WC/WB) |
|---|---|---|
| Dependent read, one thread (chase) | 151 ns | 768–814 ns |
| GPU stream read bandwidth | 294.5 GB/s | 13.1–13.2 GB/s |
| Staging -> VRAM copy | 10.5–12.9 GB/s | — |
| GPU -> CPU through a 4 KB readback | 114–147 µs | — |
| GPU -> CPU without a copy (the title's memory opened as a heap) | not available | visible after 25–31 µs |

| Descriptor operation | Cost |
|---|---|
| CreateShaderResourceView (texture, shader-visible) | 257–259 ns |
| CreateConstantBufferView (shader-visible) | 24–25 ns |
| CopyDescriptorsSimple(1), staging -> shader-visible | 8–10 ns |
| CopyDescriptorsSimple(1), inside shader-visible | 2 648–2 678 ns |
| CopyDescriptors(64) | 4 ns per descriptor |
| Shader-visible heap size | exactly 1,000,000 descriptors; 2,097,152 refused |
| CUSTOM heap, L1 (VRAM through the BAR) | refused, `E_INVALIDARG` (0x80070057) |

Bindless: a statically bound texture read back at 173–174 ns per texel;
record index -> `ResourceDescriptorHeap` -> texel costs 225 ns per step
(+51 ns over static).

## Conclusions

- The descriptor catalog and the records the shaders walk belong in VRAM:
  a dependent read through system memory costs 4–5x more, and the walk is
  per-draw work.
- "In place" reads pay off only for large chunks: descriptor-level work
  (creating, copying) is cheap against a 150 ns latency, so batching records
  into VRAM beats reading them where they are.
- BAR access (`CUSTOM` heap L1) is not a usable VRAM path on this card: the
  driver refuses it outright.

## Known quirks of the checks

- The placement pass prints `the GPU sees a CPU write (with no flush at all): NO` for every
  heap, VRAM included: its expected sum is computed wrongly. The `chase` step's check
  (`GPU read what the CPU wrote and returned the result: YES`) is the valid one, and says
  the GPU sees CPU writes in system memory without any flush.
- The `bindless` step ends with `the result is zero: the sanity check failed`: its shader
  reads zeros. The two timings are of the loads themselves and agree between runs.
