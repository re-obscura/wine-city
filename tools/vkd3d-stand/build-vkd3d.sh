#!/bin/bash
STAND="${STAND:-$(cd "$(dirname "$0")" && pwd)}"
# Build vkd3d-proton's libvkd3d-shader at cae8353ed (debugoptimized, -g) using the
# mingw 1.14 widl-generated IDL headers as a stand-in for the ones meson would make.
set -e
SRC=$STAND/src
OUT=$STAND/obj-vkd3d
mkdir -p "$OUT"
cd "$SRC"

CFLAGS="-O2 -g -fno-omit-frame-pointer -fPIC -D_GNU_SOURCE -DVKD3D_DBG_CHANNEL=VKD3D_DBG_CHANNEL_SHADER  -DPACKAGE_VERSION=\"3.2.0\" -DUUID=GUID"
INC="-I$STAND/stub -Iinclude -Iinclude/private -Ikhronos/Vulkan-Headers/include -Ikhronos/SPIRV-Headers/include -Ilibs/vkd3d-shader -Isubprojects/dxil-spirv"

CSRC="libs/vkd3d-common/debug.c libs/vkd3d-common/memory.c libs/vkd3d-common/utf8.c libs/vkd3d-common/profiling.c libs/vkd3d-common/string.c libs/vkd3d-common/file_utils.c libs/vkd3d-common/platform.c libs/vkd3d-shader/checksum.c libs/vkd3d-shader/dxbc.c libs/vkd3d-shader/dxil.c libs/vkd3d-shader/vkd3d_shader_main.c libs/vkd3d-shader/3rdparty/md5/md5.c"

objs=()
for f in $CSRC; do
  o="$OUT/$(echo "$f" | tr '/' '_').o"
  objs+=("$o")
  cc $CFLAGS $INC -c "$f" -o "$o" &
  while [ "$(jobs -rp | wc -l)" -ge 6 ]; do wait -n; done
done
wait
ar rcs "$OUT/libvkd3d-shader.a" "${objs[@]}"
echo VKD3D_BUILD_OK "$OUT/libvkd3d-shader.a"
