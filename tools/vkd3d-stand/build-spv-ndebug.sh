#!/bin/bash
STAND="${STAND:-$(cd "$(dirname "$0")" && pwd)}"
# Build only dxil-spirv (the DXIL->SPIR-V translator) as a static lib, no vkd3d IDL headers needed.
set -e
SRC=$STAND/src
OUT=$STAND/obj-spv-ndebug
mkdir -p "$OUT"
cd "$SRC"

FLAGS="-DNDEBUG -O2 -fno-omit-frame-pointer -fPIC -DAMD_EXTENSIONS -DHAVE_LLVMBC -DNOMINMAX -std=c++14 -Wno-missing-field-initializers -Wno-empty-body -Wno-unused-parameter"
INC="-Isubprojects/dxil-spirv -Isubprojects/dxil-spirv/bc -Isubprojects/dxil-spirv/debug -Isubprojects/dxil-spirv/util -Isubprojects/dxil-spirv/third_party/bc-decoder -Isubprojects/dxil-spirv/third_party/glslang-spirv -Ikhronos/SPIRV-Headers/include -Isubprojects/dxil-spirv/third_party/spirv-headers/include -Isubprojects/dxil-spirv/third_party/spirv-headers/include/spirv/unified1 -Isubprojects/dxil-spirv/third_party/spirv-headers/include"

CXXSRC="subprojects/dxil-spirv/dxil_spirv_c.cpp subprojects/dxil-spirv/third_party/bc-decoder/llvm_decoder.cpp subprojects/dxil-spirv/third_party/glslang-spirv/SpvBuilder.cpp subprojects/dxil-spirv/bc/value.cpp subprojects/dxil-spirv/bc/instruction.cpp subprojects/dxil-spirv/bc/function.cpp subprojects/dxil-spirv/bc/context.cpp subprojects/dxil-spirv/bc/type.cpp subprojects/dxil-spirv/bc/module.cpp subprojects/dxil-spirv/bc/metadata.cpp subprojects/dxil-spirv/bc/disassembler.cpp subprojects/dxil-spirv/spirv_module.cpp subprojects/dxil-spirv/descriptor_qa.cpp subprojects/dxil-spirv/spirv_module_instrumentation.cpp subprojects/dxil-spirv/memory_stream.cpp subprojects/dxil-spirv/llvm_bitcode_parser.cpp subprojects/dxil-spirv/dxil_converter.cpp subprojects/dxil-spirv/cfg_structurizer.cpp subprojects/dxil-spirv/cfg_structurizer_new.cpp subprojects/dxil-spirv/node_pool.cpp subprojects/dxil-spirv/node.cpp subprojects/dxil-spirv/dxil_parser.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_ags.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_nvapi.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_common.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_resources.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_compute.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_arithmetic.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_pixel_ops.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_geometry.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_tessellation.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_waveops.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_sampling.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_buffer.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_ray_tracing.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_mesh.cpp subprojects/dxil-spirv/opcodes/dxil/dxil_workgraph.cpp subprojects/dxil-spirv/opcodes/opcodes_llvm_builtins.cpp subprojects/dxil-spirv/opcodes/opcodes_dxil_builtins.cpp subprojects/dxil-spirv/util/thread_local_allocator.cpp subprojects/dxil-spirv/debug/logging.cpp"

objs=()
for f in $CXXSRC; do
  o="$OUT/$(echo "$f" | tr '/' '_').o"
  objs+=("$o")
  if [ ! -f "$o" ]; then
    c++ $FLAGS $INC -c "$f" -o "$o" &
    while [ "$(jobs -rp | wc -l)" -ge 6 ]; do wait -n; done
  fi
done
wait
ar rcs "$OUT/libdxil-spirv.a" "${objs[@]}"
echo SPV_BUILD_OK "$OUT/libdxil-spirv.a"
