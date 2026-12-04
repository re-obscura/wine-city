#!/usr/bin/env bash
# run.sh <out.txt> <timeout-seconds> [args...] — runs membench in a Wine prefix
# under Proton, without the game. Args (any number, see membench.cpp):
#   placement:VRAM|UPLOAD|WC|WB|EXIST  where the buffers live
#   chase      dependent reads (latency)      gpuwrite  card -> CPU visibility
#   chain      record -> catalogue -> data    desc      descriptors
#   bindless   a texture by index
# Build first (see README.md). Paths come from the same variables as the profile:
# WINE_CITY_PREFIX, WINE_CITY_PROTON, WINE_CITY_HOME.
set -u
out="$(realpath -m "$1")"; t="$2"; shift 2
HERE="$(cd "$(dirname "$0")" && pwd)"
export WINE_CITY_ROOT="${WINE_CITY_ROOT:-$(cd "$HERE/../.." && pwd)}"
. "$WINE_CITY_ROOT/scripts/wine-city-proton.sh" env
VICTORY_HOME="${WINE_CITY_HOME:-$HOME/.local/share/victory}"
PREFIX="${WINE_CITY_PREFIX:-$VICTORY_HOME/prefix}"
PROTON="${WINE_CITY_PROTON:-}"
[ -n "$PROTON" ] || PROTON="$(ls -d "$HOME"/.steam/steam/compatibilitytools.d/GE-Proton11-14*/proton 2>/dev/null | head -1)"
EXE="$HERE/membench.exe"
[ -f "$EXE" ] || { echo "run.sh: no $EXE (build it first)"; exit 2; }
cwd="$VICTORY_HOME/membench-cwd"; mkdir -p "$cwd"; cd "$cwd" || exit 2
STEAM_COMPAT_DATA_PATH="$PREFIX" STEAM_COMPAT_CLIENT_INSTALL_PATH="$HOME/.steam/steam" PROTON_USE_XALIA=0 WINEDEBUG=-all \
WINEDLLOVERRIDES="d3d12=n;d3d12core=n;dxgi=n;d3dcompiler_47=n" VKD3D_FEATURE_LEVEL=12_2 \
VKD3D_SHADER_CACHE_PATH="${WINE_CITY_VKD3D_CACHE:-C:\\users\\steamuser\\AppData\\Local\\vkd3d}" \
  timeout "$t" "$PROTON" runinprefix "Z:$(echo "$EXE" | sed 's|/|\\|g')" "$@" > "$out" 2>&1
echo "exit=$? ($*)" >> "$out"
grep -v -E "ProtonFixes|ntsync|VR Path|^\s*$" "$out"
