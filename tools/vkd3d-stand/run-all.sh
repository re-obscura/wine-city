#!/bin/bash
# Compile every given DXIL container through the release-like (NDEBUG) stand.
out=$1; shift
: > "$out"
for f in "$@"; do
  timeout 60 ./compile_ndebug "$f" >/dev/null 2>&1
  r=$?
  [ $r -ne 0 ] && echo "$(basename "$f") rc=$r" >> "$out"
done
echo "done $(wc -l < "$out") failures"
