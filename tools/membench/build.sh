#!/usr/bin/env bash
# Builds membench.exe with clang-cl and lld-link from a local LLVM and the
# Windows SDK/CRT from an xwin tree (scripts/dev/build-env.sh); or with cargo-xwin's.
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"
. "$HERE/../../scripts/dev/build-env.sh"
cd "$HERE" || exit 2
rm -f membench.exe membench.obj
"$LLVM_BIN/clang-cl" /nologo /c /O2 /EHsc /std:c++17 /W0 /MD \
  /imsvc"$X/crt/include" /imsvc"$X/sdk/include/ucrt" /imsvc"$X/sdk/include/um" /imsvc"$X/sdk/include/shared" \
  /Fomembench.obj membench.cpp || exit 1
"$LLVM_BIN/lld-link" /NOLOGO /OUT:membench.exe /MACHINE:X64 /SUBSYSTEM:CONSOLE /INCREMENTAL:NO \
  /LIBPATH:"$X/crt/lib/x86_64" /LIBPATH:"$X/sdk/lib/um/x86_64" /LIBPATH:"$X/sdk/lib/ucrt/x86_64" \
  membench.obj d3d12.lib dxgi.lib || exit 1
ls -la membench.exe
