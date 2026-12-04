#!/usr/bin/env bash
# build-env.sh — cross-build environment for the x86_64-pc-windows-msvc target:
# clang-cl, llvm-lib and lld-link from a local LLVM, the Windows SDK/CRT from an
# xwin tree. Sources: set WINE_CITY_LLVM (the LLVM bin directory) and
# WINE_CITY_XWIN (the xwin root) to move them.
# Alternative that needs neither tree: cargo-xwin (cargo install --locked cargo-xwin).
LLVM_BIN="${WINE_CITY_LLVM:-$HOME/toolchain/LLVM-23.1.6-Linux-X64/bin}"
X="${WINE_CITY_XWIN:-$HOME/.xwin}"
if [ ! -x "$LLVM_BIN/clang-cl" ] || [ ! -d "$X/crt/lib/x86_64" ] || [ ! -d "$X/sdk/lib/um/x86_64" ]; then
  echo "build-env: clang-cl or the xwin SDK/CRT not found (set WINE_CITY_LLVM, WINE_CITY_XWIN); or use cargo-xwin: cargo install --locked cargo-xwin" >&2
  return 1 2>/dev/null || exit 1
fi
export PATH="$LLVM_BIN:$HOME/.cargo/bin:$PATH"
export X
export CC_x86_64_pc_windows_msvc=clang-cl CXX_x86_64_pc_windows_msvc=clang-cl AR_x86_64_pc_windows_msvc=llvm-lib
export CFLAGS_x86_64_pc_windows_msvc="--target=x86_64-pc-windows-msvc -Wno-unused-command-line-argument /imsvc$X/crt/include /imsvc$X/sdk/include/ucrt /imsvc$X/sdk/include/um /imsvc$X/sdk/include/shared"
export CXXFLAGS_x86_64_pc_windows_msvc="$CFLAGS_x86_64_pc_windows_msvc"
export CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER=lld-link
export CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS="-Lnative=$X/crt/lib/x86_64 -Lnative=$X/sdk/lib/um/x86_64 -Lnative=$X/sdk/lib/ucrt/x86_64"
