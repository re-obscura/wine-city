#!/bin/bash
STAND="${STAND:-$(cd "$(dirname "$0")" && pwd)}"
set -e
SRC=$STAND/src
OUT=$STAND/obj-spv-master
mkdir -p "$OUT"; cd "$SRC"
FLAGS="-O2 -g -fno-omit-frame-pointer -fPIC -DAMD_EXTENSIONS -DHAVE_LLVMBC -DNOMINMAX -std=c++14 -Wno-missing-field-initializers -Wno-empty-body -Wno-unused-parameter"
INC="-Isubprojects/dxil-spirv -Isubprojects/dxil-spirv/bc -Isubprojects/dxil-spirv/debug -Isubprojects/dxil-spirv/util -Isubprojects/dxil-spirv/third_party/bc-decoder -Isubprojects/dxil-spirv/third_party/glslang-spirv -Isubprojects/dxil-spirv/third_party/spirv-headers/include -Isubprojects/dxil-spirv/third_party/spirv-headers/include/spirv/unified1"
objs=()
for f in $(cat /tmp/spvsrc-master.txt); do
  o="$OUT/$(echo "$f" | tr '/' '_').o"; objs+=("$o")
  c++ $FLAGS $INC -c "$f" -o "$o" &
  while [ "$(jobs -rp | wc -l)" -ge 6 ]; do wait -n; done
done
wait
ar rcs "$OUT/libdxil-spirv.a" "${objs[@]}"
echo MASTER_OK
