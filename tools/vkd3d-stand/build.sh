#!/bin/bash
STAND="${STAND:-$(cd "$(dirname "$0")" && pwd)}"
# Native build of vkd3d-proton libvkd3d-shader (+dxil-spirv) at cae8353ed, debugoptimized,
# without meson IDL/widl deps (not needed for the shader compiler library).
set -e
SRC=$STAND/src
OUT=$STAND/obj
mkdir -p "$OUT"
cd "$SRC"

CFLAGS="-O2 -g -fno-omit-frame-pointer -D_GNU_SOURCE -DPACKAGE_VERSION=\"3.2.0\" -fPIC -DAMD_EXTENSIONS -DHAVE_LLVMBC -Wno-missing-field-initializers -Wno-empty-body -Wno-unused-parameter"
INC="-Iinclude -Iinclude/private -Ikhronos/Vulkan-Headers/include -Ikhronos/SPIRV-Headers/include -Ilibs/vkd3d-shader"
CXXINC="$INC -Isubprojects/dxil-spirv -Isubprojects/dxil-spirv/bc -Isubprojects/dxil-spirv/debug -Isubprojects/dxil-spirv/util -Isubprojects/dxil-spirv/third_party/bc-decoder -Isubprojects/dxil-spirv/third_party/glslang-spirv -Ikhronos/SPIRV-Headers/include"

CSRC="libs/vkd3d-common/debug.c libs/vkd3d-common/memory.c libs/vkd3d-common/utf8.c libs/vkd3d-common/profiling.c libs/vkd3d-common/string.c libs/vkd3d-common/file_utils.c libs/vkd3d-common/platform.c libs/vkd3d-shader/checksum.c libs/vkd3d-shader/dxbc.c libs/vkd3d-shader/dxil.c libs/vkd3d-shader/vkd3d_shader_main.c libs/vkd3d-shader/3rdparty/md5/md5.c"

CXXSRC="subprojects/dxil-spirv/dxil_spirv_c.cpp subprojects/dxil-spirv/third_party/bc-decoder/llvm_decoder.cpp subprojects/dxil-spirv/third_party/glslang-spirv/SpvBuilder.cpp subprojects/dxil-spirv/bc/value.cpp subprojects/dxil-spirv/bc/instruction.cpp subprojects/dxil-spirv/bc/function.cpp subprojects/dxil-spirv/bc/context.cpp subprojects/dxil-spirv/bc/type.cpp subprojects/dxil-spirv/bc/module.cpp subprojects/dxil-spirv/bc/metadata.cpp subprojects/dxil-spirv/bc/disassembler.cpp subprojects/dxil-spirv/spirv_module.cpp subprojects/dxil-spirv/descriptor_qa.cpp subprojects/dxil-spirv/spirv_module_instrumentation.cpp subprojects/dxil-spirv/memory_stream.cpp subprojects/dxil-spirv/llvm_bitcode_parser.cpp subprojects/dxil-spirv/dxil_converter.cpp subprojects/dxil-spirv/cfg_structurizer.cpp subprojects/dxil-spirv/cfg_structurizer_new.cpp subprojects/dxil-spirv/node_pool.cpp subprojects/dxil-spirv/node.cpp subprojects/dxil-spirv/dxil_parser.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_ags.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_nvapi.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_common.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_resources.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_compute.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_arithmetic.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_pixel_ops.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_geometry.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_tessellation.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_waveops.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_sampling.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_buffer.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_ray_tracing.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_mesh.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_workgraph.cpp subprojects/dxil-spirv/opcodes/opcodes_llvm_builtins.cpp subprojects/dxil-spirv/opcodes/opcodes_dxil_builtins.cpp subprojects/dxil-spirv/util/thread_local_allocator.cpp subprojects/dxil-spirv/debug/logging.cpp"

objs=()
pids=()
for f in $CSRC; do
  o="$OUT/$(echo "$f" | tr '/' '_').o"
  objs+=("$o")
  cc $CFLAGS $INC -c "$f" -o "$o" &
  while [ "$(jobs -rp | wc -l)" -ge 6 ]; do wait -n; done
done
for f in $CXXSRC; do
  o="$OUT/$(echo "$f" | tr '/' '_').o"
  objs+=("$o")
  c++ $CFLAGS -std=c++14 -DNOMINMAX $CXXINC -c "$f" -o "$o" &
  while [ "$(jobs -rp | wc -l)" -ge 6 ]; do wait -n; done
done
wait
ar rcs "$OUT/libvkd3d-shader.a" "${objs[@]}"
echo BUILD_OK "$OUT/libvkd3d-shader.a"
