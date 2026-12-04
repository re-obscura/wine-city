#!/bin/bash
# Sweep host-configuration knobs looking for a stack overflow on the two refused shaders.
out=$1; shift
: > "$out"
for rcw in 8 64 256; do
for rd in 0 1; do
for heap in 0 1; do
for nsdi in 0 1; do
for prec in 0 1; do
for al in 1 16; do
  line="rcw=$rcw rd=$rd heap=$heap nsdi=$nsdi prec=$prec align=$al"
  for f in "$@"; do
    OFW_RCW=$rcw OFW_ROOTDESC=$rd OFW_HEAP=$heap OFW_NSDI=$nsdi OFW_PRECISE=$prec OFW_ALIGN=$al \
      timeout 25 ./compile "$f" > /dev/null 2>&1
    r=$?
    line="$line $(basename $f .dxil)=$r"
  done
  echo "$line" >> "$out"
done; done; done; done; done; done
