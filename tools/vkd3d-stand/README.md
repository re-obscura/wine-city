# vkd3d-proton stand: host compiler crashes with debug symbols

A small native (Linux) stand that feeds a dumped DXIL container to the exact
entry point the D3D12 host uses, `vkd3d_shader_compile_dxbc()`, in a build of
vkd3d-proton's shader compiler that has symbols. When a pipeline "ends its
thread with a stack overflow" in the game, this stand shows which function of
dxil-spirv recurses and on what shape of the CFG.

It was written for one crash and keeps its record below; the method is reusable
for any "the host's compiler died on this shader" case.

## Files

| File | What it is |
|---|---|
| `build.sh` | Builds vkd3d-proton's `libvkd3d-shader` and dxil-spirv from `src/` with `-O2 -g` (no meson: no `widl` on the machine) |
| `build-vkd3d.sh` | The same library through the dxil-spirv C API path (`vkd3d_shader_compile_dxbc`'s own sources) |
| `build-spv.sh`, `build-spv-ndebug.sh`, `build-spv-master.sh` | dxil-spirv alone: with asserts, with `-DNDEBUG` (as in a Proton release), and from its master branch |
| `compile.c` | The stand through the dxil-spirv C API, with vkd3d's DXIL configuration knobs (`OFW_*` environment variables) |
| `compile_vkd3d.c` | The stand through the real `vkd3d_shader_compile_dxbc()`: synthesises a typical SM 6.6 bindless root signature. Usage: `compile_vkd3d [--noheap] <shader.dxil>` |
| `dumpir.c` | Dumps the LLVM IR of a DXIL container (`dxil_spv_parsed_blob_dump_llvm_ir`) |
| `backedges.py` | Counts blocks that branch back into two of their own ancestors at once: `backedges.py <shader.dxil> [...]` prints `blocks= back= multi=` |
| `dxbcparse.py` | Lists the parts of a DXBC container |
| `vk_test.c` | Checks that the native Vulkan driver compiles the SPIR-V the stand produced (rules the driver out) |
| `sweep.sh`, `run-all.sh` | Run one shader through every configuration knob; run a whole corpus through the release-like stand |
| `stack-fdd56.txt`, `assert-fdd56.txt` | The two crash records of the case below |

## Build

```sh
sudo dnf install meson spirv-tools-devel            # or your distribution's names
git init src && git -C src remote add origin https://github.com/ValveSoftware/vkd3d-proton.git
git -C src fetch --depth 1 origin cae8353ed7959c448ac976342052de1ec2b81715   # the commit of your Proton
git -C src checkout FETCH_HEAD && git -C src submodule update --init --depth 1
./build-vkd3d.sh && ./build-spv-ndebug.sh
cc -O2 -g -I src/include -I src/include/private -I src/khronos/Vulkan-Headers/include \
   -I src/khronos/SPIRV-Headers/include -I stub compile_vkd3d.c \
   obj-vkd3d/libvkd3d-shader.a -o compile_ndebug
```

`stub/` holds the C headers of vkd3d-proton's IDL files (`vkd3d_d3d12.h`, `vkd3d_d3dcommon.h`,
`vkd3d_dxgibase.h`, `vkd3d_dxgiformat.h`, `vkd3d_d3d12sdklayers.h`, `vkd3d_core_interface.h`) that
meson would generate with `widl`; they are not in this tree (generated, and the largest is 1.2 MB).
The stand was built with those of a mingw-w64 vkd3d 1.14 package; `mingw64-widl -h` on the `.idl`
files of `src/include/` makes the same. `build-vkd3d.sh` needs them, `build-spv-*.sh` does not.

`$STAND` (the directory of the scripts, by default) is where `src/`, `obj-*/` and the binaries live.

Dump the container exactly as the host sees it: with the wave size of your card.

```sh
DUMP_WAVE=32 cargo run --release -p victory-shader --example dump -- \
    <cache>/pipelines/known-shaders.bin <hashes.txt> <out-dir>
./compile_ndebug <out-dir>/<hash>.dxil      # rc=139 is SIGSEGV; run it under gdb for the stack
python3 backedges.py <out-dir>/<hash>.dxil  # multi= must be 0 for dxil-spirv's structurizer
```

## The case it was built for

Two compute programs of the title ended their pipeline thread with a stack overflow, even on a thread
with a 4 GiB stack: `CS_Prop_BatchNoCull` (prop batching) and `CS_PreSimWithDisturb` (water
pre-simulation). Both were refused for good, and with them the props and the waves.

- **Cause.** dxil-spirv's `CFGStructurizer::visit()` keeps one back edge per block. Our wave-32
  translation emits loop latches with two (`br i1 %c, label %H1, label %H2`, both headers, from the
  emulation of wave64 operations). In a release build the assert is gone, the loop graph is left
  inconsistent, and `LoopMergeTracer::trace_from_parent()` recurses on itself without a visited set:
  `CS_Prop_BatchNoCull` has 617 blocks, 57 back edges and 7 blocks with two of them.
- **Reproduction.** The release-like stand (`-DNDEBUG`) dies with SIGSEGV in `LoopMergeTracer::trace_from_parent`
  on `fdd56d97a806bcca`; the assert build stops at `cfg_structurizer.cpp:3489`. `CS_PreSimWithDisturb`
  (`ef154ebc9e03d1b1`) breaks the same invariant statically (one block) but did not crash in any of
  about a hundred stand configurations, and did in the game.
- **Not the driver.** `vk_test` builds a compute pipeline from the stand's SPIR-V on the native driver: `VK_SUCCESS`.
- **Discrimination.** Of 3 161 containers that the game compiled fine, 3 060 pass the release-like
  stand; the other 101 die in `emit_buffer_load_instruction` because the stand's root signature is a
  guess, not the pipeline's. None shows the recursion.
- **Upstream.** On dxil-spirv master the container compiles: `rewrite_multiple_back_edges()` now
  cuts the second edge itself. The release in GE-Proton 11-14 (`34f0ff8`) does not have it.
- **The fix here.** `VICTORY_SINGLE_BACKEDGE=1` (default off): before the module is written, a block with
  two back edges gets a ladder — one empty block per edge, the edge to the outer header through the
  ladder — and the phi nodes are moved with it. With the flag on, 5 of 3 125 containers change, all
  compile on the stand, and in the game both pipelines were made (run of 30 November, 0 stack
  overflows in its log). That run then ended at world entry for an unrelated reason (a cold cache
  under memory pressure, more than 30 s without a frame, the title's hang timer), so the picture with
  the flag on is still unchecked.
